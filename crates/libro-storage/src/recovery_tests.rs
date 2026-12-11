// Assertions in the crash harness should expose the original failure.
#![allow(clippy::unwrap_used)]

use super::LibroRepo;
use chrono::NaiveDate;
use libro_core::{
    BookScope, EconomicEvent, EntryKind, FiscalPeriod, JournalEntry, Money, PostingLine, Side,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use uuid::Uuid;

const CRASH: i32 = 87;

/// Only the isolated child process sets this variable. Exit skips Rust destructors.
pub(super) fn interrupt(phase: &str, book: &str) {
    if std::env::var("LIBRO_TEST_SEAL_PHASE").is_ok_and(|value| value == format!("{phase}/{book}"))
    {
        std::process::exit(CRASH);
    }
}

struct Workspace(PathBuf);

impl Drop for Workspace {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn posting(amount: i128) -> (EconomicEvent, JournalEntry) {
    let date = NaiveDate::from_ymd_opt(2026, 3, 10).unwrap();
    let event = EconomicEvent {
        event_id: Uuid::now_v7(),
        document_date: date,
        accrual_date: date,
        description: amount.to_string(),
        evidence: Vec::new(),
        counterparty_id: None,
        external_ref: None,
        idempotency_key: None,
        created_by: "test".into(),
        metadata: BTreeMap::new(),
    };
    let lines = [("572", Side::Debit), ("410", Side::Credit)]
        .into_iter()
        .map(|(account, side)| {
            let money = Money::new(amount, "EUR", 2);
            PostingLine {
                account_id: account.into(),
                side,
                original_amount: money.clone(),
                functional_amount: money,
                fx_rate: None,
                counterparty_id: None,
                dimensions: BTreeMap::new(),
                tax_code: None,
                tax_detail: None,
                open_item: None,
            }
        })
        .collect();
    let entry = JournalEntry {
        event_id: event.event_id,
        book_scope: BookScope::Common,
        posting_date: date,
        fiscal_period: FiscalPeriod::month(2026, 3).unwrap(),
        entry_kind: EntryKind::Standard,
        description: amount.to_string(),
        reverses: None,
        lines,
    };
    (event, entry)
}

fn assert_book(repo: &LibroRepo, book: &str, expected: &[JournalEntry]) {
    let journal = repo.list_journal(book, None).unwrap();
    let mut identities = BTreeSet::new();
    let mut totals: BTreeMap<String, (i128, i128)> = BTreeMap::new();
    assert_eq!(journal.len(), expected.len());
    for (i, ((seal, entry), expected_entry)) in journal.iter().zip(expected).enumerate() {
        assert_eq!(seal.seq_no, i as u64 + 1);
        assert_eq!(entry, expected_entry);
        assert!(identities.insert(&seal.entry_hash));
        for line in &entry.lines {
            let (debit, credit) = totals.entry(line.account_id.clone()).or_default();
            match line.side {
                Side::Debit => *debit += line.functional_amount.minor_units,
                Side::Credit => *credit += line.functional_amount.minor_units,
            }
        }
    }
    let balance = repo.trial_balance(book, None).unwrap();
    assert_eq!(balance.len(), totals.len());
    for row in balance {
        assert_eq!((row.debit, row.credit), totals[&row.account_id]);
        assert_eq!(row.net, row.debit - row.credit);
    }
    let audit = repo.audit_book(book).unwrap();
    assert!(audit.valid, "{:?}", audit.errors);
}

fn crash_at(path: &Path, phase: &str, book: &str) {
    let child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "recovery_tests::interrupted_approval_recovers_once",
            "--nocapture",
        ])
        .env("LIBRO_TEST_SEAL_WORKSPACE", path)
        .env("LIBRO_TEST_SEAL_PHASE", format!("{phase}/{book}"))
        .output()
        .unwrap();
    assert_eq!(
        child.status.code(),
        Some(CRASH),
        "{phase}/{book}: {child:?}"
    );
}

#[test]
fn interrupted_approval_recovers_once() {
    if let Some(path) = std::env::var_os("LIBRO_TEST_SEAL_WORKSPACE") {
        let repo = LibroRepo::open(Path::new(&path)).unwrap();
        repo.seal_drafts(&repo.list_drafts().unwrap(), None)
            .unwrap();
        return;
    }
    for (phase, book) in [
        ("locked", "a"),
        ("prepared", "a"),
        ("segment", "a"),
        ("head", "a"),
        ("indexed", "a"),
        ("finished", "a"),
        ("segment", "b"),
        ("head", "b"),
        ("finished", "b"),
        ("draft-removed", "all"),
    ] {
        let dir =
            Workspace(std::env::temp_dir().join(format!("libro-recovery-{}", Uuid::now_v7())));
        let repo = LibroRepo::init(
            &dir.0,
            "Test".into(),
            "EUR",
            vec![
                ("a".into(), "ifrs-core".into()),
                ("b".into(), "ifrs-core".into()),
            ],
        )
        .unwrap();
        let initial = posting(500);
        repo.seal_batch(std::slice::from_ref(&initial), None)
            .unwrap();
        let batch = repo
            .save_draft_batch("test", None, vec![posting(200), posting(700)])
            .unwrap();
        let mut expected = vec![initial.1];
        expected.extend(batch.entries.iter().map(|e| e.entry.clone()));
        drop(repo);
        crash_at(&dir.0, phase, book);
        if matches!(phase, "segment" | "head") {
            crash_at(&dir.0, "recovered", book);
        }
        let repo = LibroRepo::open(&dir.0).unwrap();
        let mut missing = 0;
        for target in ["a", "b"] {
            let committed = target < book
                || book == "all"
                || (target == book && matches!(phase, "head" | "indexed" | "finished"));
            assert_book(
                &repo,
                target,
                if committed { &expected } else { &expected[..1] },
            );
            if !committed {
                missing += 2;
            }
        }
        // Retry the same pending selection an approve-all caller gets on reopen.
        let retry = repo
            .seal_drafts(&repo.list_drafts().unwrap(), None)
            .unwrap();
        assert_eq!(retry.len(), missing);
        assert_eq!(repo.list_drafts().unwrap(), []);
        // Also retry a retained copy when the previous successful response was lost.
        assert_eq!(repo.seal_draft(&batch, None).unwrap().len(), 0);
        drop(repo);
        let mut repo = LibroRepo::open(&dir.0).unwrap();
        for target in ["a", "b"] {
            assert_book(&repo, target, &expected);
        }
        assert_eq!(repo.rebuild_index().unwrap(), 6);
        for target in ["a", "b"] {
            assert_book(&repo, target, &expected);
        }
    }
}

#[test]
fn legacy_lock_recovers_before_or_after_first_book_tip() {
    for phase in ["segment", "head"] {
        let dir = Workspace(std::env::temp_dir().join(format!("libro-legacy-{}", Uuid::now_v7())));
        let repo = LibroRepo::init(
            &dir.0,
            "Test".into(),
            "EUR",
            vec![("a".into(), "ifrs-core".into())],
        )
        .unwrap();
        let initial = posting(500);
        let batch = repo
            .save_draft_batch("test", None, vec![initial.clone()])
            .unwrap();
        drop(repo);
        crash_at(&dir.0, phase, "a");
        // These are the old on-disk phases: a lock and optional published tip,
        // with no intent record or committed index update.
        let root = LibroRepo::dot_dir(&dir.0);
        fs::remove_file(root.join("refs/seal.pending")).unwrap();
        fs::write(root.join("refs/books/a.head.lock"), []).unwrap();
        let repo = LibroRepo::open(&dir.0).unwrap();
        let expected = std::slice::from_ref(&initial.1);
        assert_book(&repo, "a", if phase == "head" { expected } else { &[] });
        let seals = repo.seal_draft(&batch, None).unwrap();
        assert_eq!(seals.len(), usize::from(phase == "segment"));
        assert_book(&repo, "a", expected);
        // Clients using the lower-level batch API can also retry after response loss.
        assert_eq!(repo.seal_batch(&[initial], None).unwrap().len(), 0);
        assert_eq!(repo.list_drafts().unwrap(), []);
    }
}

#[test]
fn missing_committed_segment_preserves_recovery_intent() {
    let dir = Workspace(std::env::temp_dir().join(format!("libro-missing-{}", Uuid::now_v7())));
    let repo = LibroRepo::init(
        &dir.0,
        "Test".into(),
        "EUR",
        vec![("a".into(), "ifrs-core".into())],
    )
    .unwrap();
    repo.save_draft_batch("test", None, vec![posting(500)])
        .unwrap();
    drop(repo);
    crash_at(&dir.0, "head", "a");
    let root = LibroRepo::dot_dir(&dir.0);
    let path = fs::read_dir(root.join("objects/batches"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let bytes = fs::read(&path).unwrap();
    fs::remove_file(&path).unwrap();
    assert!(LibroRepo::open(&dir.0).is_err());
    assert!(root.join("refs/seal.pending").exists());
    fs::write(&path, bytes).unwrap();
    let repo = LibroRepo::open(&dir.0).unwrap();
    assert_eq!(
        repo.seal_drafts(&repo.list_drafts().unwrap(), None)
            .unwrap()
            .len(),
        0
    );
    assert_eq!(repo.audit_book("a").unwrap().total_entries, 1);
}
