use anyhow::Result;
use libro::{EntryPayload, LibroRepo};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{self, BufRead, Write};
use std::path::Path;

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
                                        "currency":{"type":"string"}, "dimensions":{"type":"object","additionalProperties":{"type":"string"}},
                                        "fx_rate":{"oneOf":[{"type":"string"},{"type":"object","required":["numerator","denominator"]}]}, "functional_amount":{"type":"string"},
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
                    "name":"reverse_entry", "description":"Reverse one numbered posting in a book and fiscal year.",
                    "inputSchema":{"type":"object","required":["fiscal_year","seq_no"],"properties":{
                        "book":{"type":"string"},"fiscal_year":{"type":"integer"},"seq_no":{"type":"integer"},"reason":{"type":"string"}
                    }}
                },
                {
                    "name": "approve_entries",
                    "description": "Approve and cryptographically seal all valid pending drafts into the official General Ledger.",
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "book":{"type":"string"}, "batch_id":{"type":"string"},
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
                .unwrap_or(&repo.config().default_book);
            let pack = repo.pack(book_id)?;
            let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
            let matches: Vec<_> = pack.search_accounts(query);
            Ok(json!({
                "book": book_id,
                "pack": pack.spec.id,
                "accounts": matches
            }))
        }
        "propose_entry" => {
            let input = serde_json::from_value(args.clone())?;
            let report = libro::propose(&repo, "mcp-agent", EntryPayload::Single(input), None)?;
            Ok(
                json!({"batch_id":report.batch_id,"draft_id":report.batch_id,"valid":report.valid,"validations":report.entries[0].validations}),
            )
        }
        "propose_batch" => {
            #[derive(Deserialize)]
            struct Batch {
                label: Option<String>,
                entries: Vec<libro::EntryInput>,
            }
            let batch: Batch = serde_json::from_value(args.clone())?;
            Ok(serde_json::to_value(libro::propose(
                &repo,
                "mcp-agent",
                EntryPayload::Array(batch.entries),
                batch.label,
            )?)?)
        }
        "check_pending" => Ok(json!({"pending":libro::check(&repo)?})),
        "reverse_entry" => {
            #[derive(Deserialize)]
            struct Reverse {
                book: Option<String>,
                fiscal_year: u16,
                seq_no: u64,
                reason: Option<String>,
            }
            let request: Reverse = serde_json::from_value(args.clone())?;
            Ok(
                json!({"reversed":libro::reverse(&repo,request.book.as_deref(),request.fiscal_year,request.seq_no,None,request.reason)?}),
            )
        }
        "get_balance" => {
            let book_id = args
                .get("book")
                .and_then(|v| v.as_str())
                .unwrap_or(&repo.config().default_book);
            let period = args.get("period").and_then(|v| v.as_str());
            let rows = repo.trial_balance(book_id, period)?;
            Ok(json!({
                "book": book_id,
                "currency": repo.config().functional_currency,
                "rows": rows
            }))
        }
        "approve_entries" => {
            #[derive(Deserialize)]
            struct Approval {
                #[serde(alias = "draft_id")]
                batch_id: Option<String>,
                book: Option<String>,
            }
            let request: Approval = serde_json::from_value(args.clone())?;
            Ok(
                json!({"approved":libro::approve(&repo,request.batch_id.as_deref(),request.book.as_deref())?}),
            )
        }
        other => anyhow::bail!("unknown MCP tool '{other}'"),
    }
}
