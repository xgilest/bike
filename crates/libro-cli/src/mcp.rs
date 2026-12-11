use anyhow::Result;
use chrono::NaiveDate;
use libro_core::{
    BookScope, Currency, EconomicEvent, EvidenceRef, FixedRate, JournalEntry, Money, PostingLine,
    Side,
};
use libro_rules::JurisdictionPack;
use libro_storage::LibroRepo;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{self, BufRead, Write};
use std::path::Path;
use uuid::Uuid;

#[derive(Deserialize)]
struct JsonRpcReq {
    #[allow(dead_code)]
    jsonrpc: String,
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Value,
}

#[derive(Serialize)]
struct JsonRpcRes {
    jsonrpc: &'static str,
    id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<Value>,
}

/// Minimal, zero-dependency MCP JSON-RPC 2.0 server over stdio.
pub(crate) fn serve_stdio(workspace: &Path) -> Result<()> {
    let stdin = io::stdin();
    let mut stdout = io::stdout();

    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let req: JsonRpcReq = match serde_json::from_str(&line) {
            Ok(r) => r,
            Err(e) => {
                let err = JsonRpcRes {
                    jsonrpc: "2.0",
                    id: Value::Null,
                    result: None,
                    error: Some(json!({"code": -32700, "message": format!("Parse error: {e}")})),
                };
                writeln!(stdout, "{}", serde_json::to_string(&err)?)?;
                stdout.flush()?;
                continue;
            }
        };

        let Some(id) = req.id else {
            // Notification (e.g. notifications/initialized): no response required
            continue;
        };

        let response = match handle_method(workspace, &req.method, &req.params) {
            Ok(val) => JsonRpcRes {
                jsonrpc: "2.0",
                id,
                result: Some(val),
                error: None,
            },
            Err(e) => JsonRpcRes {
                jsonrpc: "2.0",
                id,
                result: None,
                error: Some(json!({"code": -32000, "message": e.to_string()})),
            },
        };

        writeln!(stdout, "{}", serde_json::to_string(&response)?)?;
        stdout.flush()?;
    }

    Ok(())
}

fn handle_method(workspace: &Path, method: &str, params: &Value) -> Result<Value> {
    match method {
        "initialize" => Ok(json!({
            "protocolVersion": "2024-11-05",
            "capabilities": { "tools": {} },
            "serverInfo": {
                "name": "libro-book-keeping-engine",
                "version": env!("CARGO_PKG_VERSION")
            }
        })),
        "tools/list" => Ok(json!({
            "tools": [
                {
                    "name": "search_accounts",
                    "description": "Search valid accounts in the active accounting standard (Chart of Accounts) to avoid hallucinating account codes.",
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "book": { "type": "string", "description": "Book ID (defaults to repo default book)" },
                            "query": { "type": "string", "description": "Code prefix or text search (e.g. '472', 'IVA', '629')" }
                        }
                    }
                },
                {
                    "name": "propose_entry",
                    "description": "Propose a double-entry accounting record as a pending draft and validate it immediately against the statutory rule pack.",
                    "inputSchema": {
                        "type": "object",
                        "required": ["date", "description", "lines"],
                        "properties": {
                            "date": { "type": "string", "description": "YYYY-MM-DD" },
                            "description": { "type": "string" },
                            "book": { "type": "string", "description": "Optional specific book_id; omit for Common (all books)" },
                            "counterparty_id": { "type": "string" },
                            "evidence_hash": { "type": "string" },
                            "lines": {
                                "type": "array",
                                "items": {
                                    "type": "object",
                                    "required": ["account", "side"],
                                    "properties": {
                                        "account": { "type": "string" },
                                        "side": { "type": "string", "enum": ["debit", "credit"] },
                                        "amount": { "type": "string", "description": "Exact decimal string (e.g. '100.50')" },
                                        "amount_minor": { "type": "integer", "description": "Amount in minor units (cents), alternative to 'amount'" },
                                        "tax_code": { "type": "string" }
                                    }
                                }
                            }
                        }
                    }
                },
                {
                    "name": "propose_batch",
                    "description": "Propose a batch of journal entries (e.g. monthly payroll or bulk invoices) into a single mutable draft batch and validate all entries immediately.",
                    "inputSchema": {
                        "type": "object",
                        "required": ["entries"],
                        "properties": {
                            "label": { "type": "string", "description": "Optional batch label (e.g. 'March 2026 Payroll')" },
                            "entries": {
                                "type": "array",
                                "items": { "type": "object" }
                            }
                        }
                    }
                },
                {
                    "name": "check_pending",
                    "description": "Validate all pending draft entries against the active Jurisdiction Packs.",
                    "inputSchema": { "type": "object", "properties": {} }
                },
                {
                    "name": "get_balance",
                    "description": "Get the Trial Balance for a book.",
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "book": { "type": "string" },
                            "period": { "type": "string", "description": "Optional YYYY-MM cutoff" }
                        }
                    }
                },
                {
                    "name": "approve_entries",
                    "description": "Approve and cryptographically seal all valid pending drafts into the official General Ledger.",
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "draft_id": { "type": "string", "description": "Optional draft ID prefix; omit to approve all valid drafts" }
                        }
                    }
                }
            ]
        })),
        "tools/call" => {
            let name = params
                .get("name")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow::anyhow!("missing tool name"))?;
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let tool_result = dispatch_tool(workspace, name, &args)?;
            Ok(json!({
                "content": [
                    {
                        "type": "text",
                        "text": serde_json::to_string_pretty(&tool_result)?
                    }
                ]
            }))
        }
        other => anyhow::bail!("unsupported MCP method: {other}"),
    }
}

fn dispatch_tool(workspace: &Path, name: &str, args: &Value) -> Result<Value> {
    let repo = LibroRepo::open(workspace)?;
    match name {
        "search_accounts" => {
            let book_id = args
                .get("book")
                .and_then(|v| v.as_str())
                .unwrap_or(&repo.config.default_book);
            let book_cfg = repo
                .config
                .books
                .get(book_id)
                .ok_or_else(|| anyhow::anyhow!("unknown book '{book_id}'"))?;
            let pack = JurisdictionPack::load(&book_cfg.pack_id)?;
            let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
            let matches: Vec<_> = pack.search_accounts(query);
            Ok(json!({
                "book": book_id,
                "pack": pack.spec.id,
                "accounts": matches
            }))
        }
        "propose_entry" => {
            let date_str = args
                .get("date")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow::anyhow!("missing 'date'"))?;
            let date = NaiveDate::parse_from_str(date_str, "%Y-%m-%d")?;
            let description = args
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let book_scope = match args.get("book").and_then(|v| v.as_str()) {
                Some(b) if !b.is_empty() => BookScope::Specific(b.to_string()),
                _ => BookScope::Common,
            };
            let counterparty_id = args
                .get("counterparty_id")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let mut evidence = Vec::new();
            if let Some(h) = args.get("evidence_hash").and_then(|v| v.as_str()) {
                evidence.push(EvidenceRef {
                    hash: h.to_string(),
                    uri: None,
                    kind: Some("document".into()),
                });
            }

            let raw_lines = args
                .get("lines")
                .and_then(|v| v.as_array())
                .ok_or_else(|| anyhow::anyhow!("missing 'lines' array"))?;
            let mut lines = Vec::new();
            for l in raw_lines {
                let acct = l
                    .get("account")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| anyhow::anyhow!("line missing 'account'"))?;
                let side = match l.get("side").and_then(|v| v.as_str()) {
                    Some("debit") => Side::Debit,
                    Some("credit") => Side::Credit,
                    _ => anyhow::bail!("line 'side' must be 'debit' or 'credit'"),
                };
                let money = match (
                    l.get("amount").and_then(Value::as_str),
                    l.get("amount_minor").and_then(Value::as_i64),
                ) {
                    (Some(dec), None) => {
                        Money::from_decimal(dec, &repo.config.functional_currency)?
                    }
                    (None, Some(minor)) => {
                        Money::from_minor(i128::from(minor), &repo.config.functional_currency)
                    }
                    (Some(_), Some(_)) => {
                        anyhow::bail!("line cannot set both 'amount' and 'amount_minor'")
                    }
                    (None, None) => {
                        anyhow::bail!("line must specify either 'amount' or 'amount_minor'")
                    }
                };
                lines.push(PostingLine {
                    account_id: acct.to_string(),
                    side,
                    original_amount: money.clone(),
                    functional_amount: money,
                    fx_rate: None,
                    dimensions: BTreeMap::new(),
                    tax_code: l
                        .get("tax_code")
                        .and_then(|v| v.as_str())
                        .map(str::to_string),
                });
            }

            let event = EconomicEvent {
                event_id: Uuid::now_v7(),
                occurred_at: date,
                description: description.clone(),
                evidence,
                counterparty_id,
                metadata: BTreeMap::new(),
            };
            let entry = JournalEntry {
                event_id: event.event_id,
                book_scope,
                posting_date: date,
                fiscal_period: date.format("%Y-%m").to_string(),
                description,
                reverses: None,
                lines,
            };

            let batch = repo.save_draft("mcp-agent", event, entry)?;
            let item = &batch.entries[0];
            let mut reports = Vec::new();
            for (book_id, cfg) in &repo.config.books {
                if item.entry.book_scope.applies_to(book_id) {
                    let pack = JurisdictionPack::load(&cfg.pack_id)?;
                    let rep = pack.validate_entry(
                        &repo,
                        book_id,
                        &item.event,
                        &item.entry,
                        Some(&format!("draft:{}", item.entry_id)),
                    )?;
                    reports.push(rep);
                }
            }
            Ok(json!({
                "batch_id": batch.batch_id,
                "draft_id": batch.batch_id,
                "valid": reports.iter().all(|r| r.valid),
                "validations": reports
            }))
        }
        "propose_batch" => {
            let label = args
                .get("label")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let raw_entries = args
                .get("entries")
                .and_then(|v| v.as_array())
                .ok_or_else(|| anyhow::anyhow!("missing 'entries' array"))?;
            let mut pairs = Vec::with_capacity(raw_entries.len());
            for item_val in raw_entries {
                pairs.push(parse_mcp_entry(item_val, &repo.config.functional_currency)?);
            }
            let batch = repo.save_draft_batch("mcp-agent", label, pairs)?;
            let mut packs = Vec::new();
            for (book_id, cfg) in &repo.config.books {
                packs.push((book_id.clone(), JurisdictionPack::load(&cfg.pack_id)?));
            }
            let mut all_valid = true;
            let mut entry_results = Vec::with_capacity(batch.entries.len());
            for item in &batch.entries {
                let mut reports = Vec::new();
                for (book_id, pack) in &packs {
                    if item.entry.book_scope.applies_to(book_id) {
                        let rep = pack.validate_entry(
                            &repo,
                            book_id,
                            &item.event,
                            &item.entry,
                            Some(&format!("draft:{}", item.entry_id)),
                        )?;
                        if !rep.valid {
                            all_valid = false;
                        }
                        reports.push(rep);
                    }
                }
                entry_results.push(json!({
                    "entry_id": item.entry_id,
                    "description": item.entry.description,
                    "valid": reports.iter().all(|r| r.valid),
                    "validations": reports
                }));
            }
            Ok(json!({
                "batch_id": batch.batch_id,
                "label": batch.label,
                "count": batch.entries.len(),
                "valid": all_valid,
                "entries": entry_results
            }))
        }
        "check_pending" => {
            let batches = repo.list_drafts()?;
            let mut packs = Vec::new();
            for (book_id, cfg) in &repo.config.books {
                packs.push((book_id.clone(), JurisdictionPack::load(&cfg.pack_id)?));
            }
            let mut results = Vec::new();
            for b in batches {
                let mut entry_results = Vec::new();
                for item in &b.entries {
                    let mut reports = Vec::new();
                    for (book_id, pack) in &packs {
                        if item.entry.book_scope.applies_to(book_id) {
                            reports.push(pack.validate_entry(
                                &repo,
                                book_id,
                                &item.event,
                                &item.entry,
                                Some(&format!("draft:{}", item.entry_id)),
                            )?);
                        }
                    }
                    entry_results.push(json!({
                        "entry_id": item.entry_id,
                        "description": item.entry.description,
                        "valid": reports.iter().all(|r| r.valid),
                        "validations": reports
                    }));
                }
                results.push(json!({
                    "batch_id": b.batch_id,
                    "label": b.label,
                    "count": b.entries.len(),
                    "entries": entry_results
                }));
            }
            Ok(json!({ "pending": results }))
        }
        "get_balance" => {
            let book_id = args
                .get("book")
                .and_then(|v| v.as_str())
                .unwrap_or(&repo.config.default_book);
            let period = args.get("period").and_then(|v| v.as_str());
            let rows = repo.trial_balance(book_id, period)?;
            Ok(json!({
                "book": book_id,
                "currency": repo.config.functional_currency,
                "rows": rows
            }))
        }
        "approve_entries" => {
            let batches = match args
                .get("batch_id")
                .or_else(|| args.get("draft_id"))
                .and_then(|v| v.as_str())
            {
                Some(prefix) => vec![repo.get_draft(prefix)?],
                None => repo.list_drafts()?,
            };
            let mut packs = Vec::new();
            for (book_id, cfg) in &repo.config.books {
                packs.push((book_id.clone(), JurisdictionPack::load(&cfg.pack_id)?));
            }
            for b in &batches {
                for item in &b.entries {
                    for (book_id, pack) in &packs {
                        if item.entry.book_scope.applies_to(book_id) {
                            let rep = pack.validate_entry(
                                &repo,
                                book_id,
                                &item.event,
                                &item.entry,
                                Some(&format!("draft:{}", item.entry_id)),
                            )?;
                            if !rep.valid {
                                anyhow::bail!(
                                    "batch {} entry '{}' failed validation for book {}: {:?}",
                                    b.batch_id,
                                    item.entry.description,
                                    book_id,
                                    rep.diagnostics
                                );
                            }
                        }
                    }
                }
            }
            let sealed_all = repo.seal_drafts(&batches, None)?;
            Ok(json!({ "approved": sealed_all }))
        }
        other => anyhow::bail!("unknown MCP tool '{other}'"),
    }
}

fn parse_mcp_entry(
    args: &Value,
    functional_currency: &Currency,
) -> Result<(EconomicEvent, JournalEntry)> {
    let date_str = args
        .get("date")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("missing 'date'"))?;
    let date = NaiveDate::parse_from_str(date_str, "%Y-%m-%d")?;
    let description = args
        .get("description")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let book_scope = match args.get("book").and_then(|v| v.as_str()) {
        Some(b) if !b.is_empty() => BookScope::Specific(b.to_string()),
        _ => BookScope::Common,
    };
    let counterparty_id = args
        .get("counterparty_id")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let mut evidence = Vec::new();
    if let Some(h) = args.get("evidence_hash").and_then(|v| v.as_str()) {
        evidence.push(EvidenceRef {
            hash: h.to_string(),
            uri: None,
            kind: Some("document".into()),
        });
    }
    let raw_lines = args
        .get("lines")
        .and_then(|v| v.as_array())
        .ok_or_else(|| anyhow::anyhow!("missing 'lines' array"))?;
    let mut lines = Vec::with_capacity(raw_lines.len());
    for l in raw_lines {
        let acct = l
            .get("account")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("line missing 'account'"))?;
        let side = match l.get("side").and_then(|v| v.as_str()) {
            Some("debit") => Side::Debit,
            Some("credit") => Side::Credit,
            _ => anyhow::bail!("line 'side' must be 'debit' or 'credit'"),
        };
        let line_currency = match l.get("currency").and_then(Value::as_str) {
            Some(c) => Currency::resolve(c)?,
            None => functional_currency.clone(),
        };
        let orig = match (
            l.get("amount").and_then(Value::as_str),
            l.get("amount_minor").and_then(Value::as_i64),
        ) {
            (Some(dec), None) => Money::from_decimal(dec, &line_currency)?,
            (None, Some(minor)) => Money::from_minor(i128::from(minor), &line_currency),
            (Some(_), Some(_)) => {
                anyhow::bail!("line cannot set both 'amount' and 'amount_minor'")
            }
            (None, None) => {
                anyhow::bail!("line must specify either 'amount' or 'amount_minor'")
            }
        };
        let fx_rate = match l.get("fx_rate").and_then(Value::as_str) {
            Some(r) => Some(FixedRate::parse_decimal(r, None)?),
            None => None,
        };
        let func = if line_currency.code == functional_currency.code {
            Money::from_minor(orig.minor_units, functional_currency)
        } else if let Some(rate) = &fx_rate {
            orig.convert_to(functional_currency, rate)?
        } else {
            Money::from_minor(orig.minor_units, functional_currency)
        };
        lines.push(PostingLine {
            account_id: acct.to_string(),
            side,
            original_amount: orig,
            functional_amount: func,
            fx_rate,
            dimensions: BTreeMap::new(),
            tax_code: l
                .get("tax_code")
                .and_then(|v| v.as_str())
                .map(str::to_string),
        });
    }
    let event = EconomicEvent {
        event_id: Uuid::now_v7(),
        occurred_at: date,
        description: description.clone(),
        evidence,
        counterparty_id,
        metadata: BTreeMap::new(),
    };
    let entry = JournalEntry {
        event_id: event.event_id,
        book_scope,
        posting_date: date,
        fiscal_period: date.format("%Y-%m").to_string(),
        description,
        reverses: None,
        lines,
    };
    Ok((event, entry))
}
