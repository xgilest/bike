// Test failures should report the failed command and captured output.
#![allow(clippy::unwrap_used)]

use serde_json::{Value, json};
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use uuid::Uuid;

struct Workspace(PathBuf);

impl Workspace {
    fn new(extra: &[&str]) -> Self {
        let path = std::env::temp_dir().join(format!("libro-regression-{}", Uuid::now_v7()));
        fs::create_dir(&path).unwrap();
        let repo = Self(path);
        let mut args = vec!["init"];
        args.extend_from_slice(extra);
        repo.ok(&args);
        repo
    }

    fn call(&self, args: &[&str], input: Option<&Value>) -> Output {
        let mut child = Command::new(env!("CARGO_BIN_EXE_libro"))
            .arg("-C")
            .arg(&self.0)
            .arg("--json")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        if let Some(value) = input {
            child
                .stdin
                .take()
                .unwrap()
                .write_all(value.to_string().as_bytes())
                .unwrap();
        }
        child.wait_with_output().unwrap()
    }

    fn ok(&self, args: &[&str]) -> Output {
        let output = self.call(args, None);
        assert!(output.status.success(), "{args:?} {output:?}");
        output
    }

    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_slice(&self.ok(args).stdout).unwrap()
    }

    fn add(&self, entry: &Value) {
        let output = self.call(&["entry", "add"], Some(entry));
        assert!(output.status.success(), "{output:?}");
    }

    fn approve(&self) -> Value {
        self.json(&["approve", "--all"])
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn entry(year: u16, debit: &str, credit: &str, amount: &str) -> Value {
    json!({"date": format!("{year}-03-01"),"description":"Regression fixture",
        "lines":[{"account":debit,"side":"debit","amount":amount},
                 {"account":credit,"side":"credit","amount":amount}]})
}

#[test]
fn repeated_compaction_preserves_archives_and_new_segments() {
    let repo = Workspace::new(&[]);
    let posting = entry(2026, "572", "100", "100");
    repo.add(&posting);
    repo.approve();
    let compact = ["advanced", "compact", "march"];
    repo.ok(&compact);
    let pack = repo.0.join(".libro/objects/packs/march.pack");
    let original = fs::read(&pack).unwrap();
    assert_ne!(original.len(), 0);
    repo.ok(&compact);
    assert_eq!(fs::read(&pack).unwrap(), original);
    repo.add(&posting);
    repo.approve();
    assert!(!repo.call(&compact, None).status.success());
    assert_eq!(fs::read(&pack).unwrap(), original);
    repo.ok(&["advanced", "rebuild-index"]);
    assert_eq!(repo.json(&["audit"])[0]["total_entries"], 2);
    assert_eq!(repo.json(&["journal"]).as_array().unwrap().len(), 2);
}

#[test]
fn audit_detects_lost_pack_even_with_healthy_index() {
    let repo = Workspace::new(&[]);
    repo.add(&entry(2026, "572", "100", "100"));
    repo.approve();
    repo.ok(&["advanced", "compact", "march"]);
    fs::write(repo.0.join(".libro/objects/packs/march.pack"), []).unwrap();
    let audit = repo.call(&["audit"], None);
    assert!(!audit.status.success());
    let report: Value = serde_json::from_slice(&audit.stdout).unwrap();
    assert_eq!(report[0]["valid"], false);
    assert!(
        !repo
            .call(&["advanced", "rebuild-index"], None)
            .status
            .success()
    );
    assert_eq!(repo.json(&["journal"]).as_array().unwrap().len(), 1);
}

#[test]
fn reopened_year_continues_its_sequence_across_batches_and_within_a_batch() {
    let repo = Workspace::new(&[]);
    repo.add(&entry(2025, "572", "100", "100"));
    repo.approve();
    repo.add(&entry(2026, "572", "100", "100"));
    repo.approve();
    repo.add(&json!([
        entry(2025, "572", "100", "100"),
        entry(2026, "572", "100", "100")
    ]));
    let seals = repo.approve();
    assert_eq!(
        (seals[0]["seq_no"].as_u64(), seals[1]["seq_no"].as_u64()),
        (Some(2), Some(2))
    );
    repo.ok(&["advanced", "rebuild-index"]);
    assert_eq!(repo.json(&["audit"])[0]["total_entries"], 4);
    assert_eq!(repo.json(&["journal"]).as_array().unwrap().len(), 4);
    assert_eq!(repo.json(&["balance"])[1]["debit"], 40000);
}

#[test]
fn validation_uses_prior_payments_and_evidence_in_the_same_approval() {
    let repo = Workspace::new(&[]);
    repo.add(&entry(2026, "570", "100", "100"));
    repo.approve();
    let mut payment = entry(2026, "572", "570", "80");
    payment["evidence_hash"] = json!("shared-receipt");
    repo.add(&json!([payment, payment]));
    let check = repo.call(&["check"], None);
    assert!(!check.status.success());
    let diagnostics = String::from_utf8(check.stdout).unwrap();
    for rule in ["PGC-004", "PGC-005"] {
        assert!(diagnostics.contains(rule), "{diagnostics}");
    }
    assert!(!repo.call(&["approve", "--all"], None).status.success());
    assert_eq!(repo.json(&["journal"]).as_array().unwrap().len(), 1);
    assert_eq!(repo.json(&["pending"]).as_array().unwrap().len(), 1);
}

#[test]
fn earlier_receipt_can_fund_a_later_draft_in_the_same_approval() {
    let repo = Workspace::new(&[]);
    repo.add(&entry(2026, "570", "100", "100"));
    // The individual payment may have diagnostics until both drafts are checked together.
    repo.call(&["entry", "add"], Some(&entry(2026, "572", "570", "80")));
    repo.ok(&["check"]);
    assert_eq!(repo.approve().as_array().unwrap().len(), 2);
}

#[test]
fn unknown_destination_is_rejected_and_partial_approval_preserves_other_books() {
    let repo = Workspace::new(&["--book", "ifrs:ifrs-core"]);
    let cp = repo.json(&[
        "counterparty",
        "add",
        "Test Supplier SL",
        "--tax-id",
        "B12345678",
        "--role",
        "supplier",
    ]);
    let cp_id = cp["counterparty_id"].as_str().unwrap();
    let mut posting = entry(2026, "572", "410", "100");
    posting["counterparty_id"] = json!(cp_id);
    posting["book"] = json!("misspelled");
    assert!(
        !repo
            .call(&["entry", "add"], Some(&posting))
            .status
            .success()
    );
    assert_eq!(repo.json(&["pending"]), json!([]));
    let mut common = entry(2026, "572", "410", "100");
    common["counterparty_id"] = json!(cp_id);
    posting["book"] = json!("ifrs");
    repo.add(&json!([common, posting]));
    let primary = ["approve", "--all", "--book", "pgc-es"];
    assert_eq!(repo.json(&primary).as_array().unwrap().len(), 1);
    assert_eq!(repo.json(&primary), json!([]));
    assert_eq!(repo.json(&["pending"]).as_array().unwrap().len(), 1);
    assert_eq!(repo.approve().as_array().unwrap().len(), 2);
    assert_eq!(repo.json(&["pending"]), json!([]));
    for (book, count) in [("pgc-es", 1), ("ifrs", 2)] {
        assert_eq!(
            repo.json(&["audit", "--book", book])[0]["total_entries"],
            count
        );
    }
}

#[test]
fn legacy_draft_with_unknown_book_survives_failed_approval() {
    let repo = Workspace::new(&[]);
    repo.add(&entry(2026, "572", "100", "100"));
    let drafts = repo.0.join(".libro/refs/drafts");
    let path = fs::read_dir(drafts)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let mut batch: libro_core::DraftBatch =
        libro_core::from_cbor(&fs::read(&path).unwrap()).unwrap();
    let item = &mut batch.entries[0];
    item.entry.book_scope = libro_core::BookScope::Specific("unknown".into());
    item.entry_hash = item.entry.canonical_hash().unwrap();
    fs::write(&path, libro_core::to_canonical_cbor(&batch).unwrap()).unwrap();
    assert!(!repo.call(&["check"], None).status.success());
    assert!(!repo.call(&["approve", "--all"], None).status.success());
    assert!(path.exists());
    assert_eq!(repo.json(&["journal"]), json!([]));
}

#[test]
fn mcp_approval_uses_the_same_batch_rules_as_cli() {
    let repo = Workspace::new(&[]);
    repo.add(&entry(2026, "570", "100", "100"));
    repo.approve();
    let payment = entry(2026, "572", "570", "80");
    let propose = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
        "name":"propose_batch","arguments":{"entries":[payment,payment]}}});
    let proposed = repo.call(&["mcp"], Some(&propose));
    assert!(
        String::from_utf8(proposed.stdout)
            .unwrap()
            .contains("PGC-004")
    );
    let approve = json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{
        "name":"approve_entries","arguments":{}}});
    let response = repo.call(&["mcp"], Some(&approve));
    assert!(
        String::from_utf8(response.stdout)
            .unwrap()
            .contains("PGC-004")
    );
    assert_eq!(repo.json(&["journal"]).as_array().unwrap().len(), 1);
    assert_eq!(repo.json(&["pending"]).as_array().unwrap().len(), 1);
}

fn tool(repo: &Workspace, name: &str, args: &Value) -> Value {
    let output=repo.call(&["mcp"],Some(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}})));
    let envelope: Value = serde_json::from_slice(&output.stdout).unwrap();
    if let Some(error) = envelope.get("error") {
        return error.clone();
    }
    serde_json::from_str(envelope["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
}

#[test]
fn cli_and_mcp_reverse_by_year_and_apply_the_same_cash_rule() {
    let repo = Workspace::new(&[]);
    repo.add(&entry(2000, "570", "100", "100"));
    repo.add(&entry(2001, "572", "100", "25"));
    repo.add(&entry(2001, "572", "570", "80"));
    repo.approve();
    assert!(!repo.call(&["reverse", "1"], None).status.success());
    assert!(
        tool(&repo, "reverse_entry", &json!({"seq_no":1}))
            .get("message")
            .is_some()
    );
    let refused = repo.call(&["reverse", "1", "--fiscal-year", "2000"], None);
    assert!(!refused.status.success());
    assert!(
        String::from_utf8(refused.stderr)
            .unwrap()
            .contains("PGC-004")
    );
    assert!(
        tool(
            &repo,
            "reverse_entry",
            &json!({"seq_no":1,"fiscal_year":2000})
        )
        .to_string()
        .contains("PGC-004")
    );
    assert_eq!(repo.json(&["journal"]).as_array().unwrap().len(), 3);
    assert_eq!(repo.json(&["pending"]), json!([]));
    let before = repo.json(&["journal"]);
    let original = &before[1][0]["entry_hash"];
    assert_eq!(before[1][0]["fiscal_year"], 2001);
    let response = tool(
        &repo,
        "reverse_entry",
        &json!({"seq_no":1,"fiscal_year":2001}),
    );
    assert_eq!(response["reversed"].as_array().unwrap().len(), 1);
    let journal = repo.json(&["journal"]);
    assert_eq!(&journal[3][1]["reverses"], original);
}

#[test]
fn proposal_inputs_have_identical_money_dimensions_and_diagnostics_across_clients() {
    let payload = json!({"date":"2001-03-01","description":"Foreign currency",
        "lines":[{"side":"debit","account":"572","currency":"USD","amount":"100","functional_amount":"90.00",
                  "fx_rate":{"numerator":9,"denominator":10},"dimensions":{"department":"sales"}},
                 {"side":"credit","account":"100","amount_minor":9000}]});
    let cli = Workspace::new(&[]);
    cli.add(&payload);
    let expected = cli.json(&["pending"])[0]["entries"][0]["entry"]["lines"].clone();
    assert_eq!(expected[0]["dimensions"]["department"], "sales");
    assert_eq!(expected[0]["original_amount"]["currency"], "USD");
    for name in ["propose_entry", "propose_batch"] {
        let repo = Workspace::new(&[]);
        let args = if name == "propose_entry" {
            payload.clone()
        } else {
            json!({"entries":[payload]})
        };
        let response = tool(&repo, name, &args);
        assert_eq!(response["valid"], true, "{response}");
        assert_eq!(
            repo.json(&["pending"])[0]["entries"][0]["entry"]["lines"],
            expected
        );
        assert_eq!(
            tool(&repo, "approve_entries", &json!({}))["approved"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }
}

#[test]
fn cli_reverses_only_the_selected_projection_of_a_common_posting() {
    let repo = Workspace::new(&["--book", "ifrs:ifrs-core"]);
    let cp = repo.json(&[
        "counterparty",
        "add",
        "Test Supplier SL",
        "--role",
        "supplier",
    ]);
    let mut posting = entry(2001, "572", "410", "25");
    posting["counterparty_id"] = cp["counterparty_id"].clone();
    repo.add(&posting);
    repo.approve();
    let reversed = repo.json(&["reverse", "1", "--book", "ifrs", "--fiscal-year", "2001"]);
    assert_eq!(reversed.as_array().unwrap().len(), 1);
    assert_eq!(reversed[0]["book_id"], "ifrs");
    let journal = repo.json(&["journal", "--book", "ifrs"]);
    assert_eq!(journal[1][1]["reverses"], journal[0][0]["entry_hash"]);
    assert_eq!(
        repo.json(&["journal", "--book", "pgc-es"])
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(repo.approve(), json!([]));
}
