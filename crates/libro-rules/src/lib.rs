mod batch;
pub use batch::BatchValidation;
use cel_interpreter::{Context, Program, Value};
use libro_core::{Diagnostic, EconomicEvent, JournalEntry, Severity, Side, validate_kernel_entry};
/// Read-only accounting facts used by pack validation, including during an approval transaction.
pub trait LedgerFacts {
    /// Verify that the source event and lines match a previously sealed posting in this book.
    fn exact_reversal(
        &self,
        book: &str,
        hash: &str,
        event: &EconomicEvent,
        entry: &JournalEntry,
    ) -> Result<bool, RuleError>;
    fn currency_code(&self) -> &str;
    fn period_closed(&self, book: &str, period: &str) -> bool;
    fn evidence_posted(&self, book: &str, hash: &str) -> Result<bool, RuleError>;
    fn balance_through(
        &self,
        book: &str,
        prefix: &str,
        period: &str,
    ) -> Result<(i128, i128), RuleError>;
}

use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;
use thiserror::Error;
use wasmi::{Config, Engine, Linker, Module, Store};

const BUILTIN_PGC_ES: &str = include_str!("../../../packs/es-pgc-2026/pack.toml");
const BUILTIN_IFRS_CORE: &str = include_str!("../../../packs/ifrs-core/pack.toml");

#[derive(Debug, Error)]
pub enum RuleError {
    #[error("jurisdiction pack '{0}' not found")]
    PackNotFound(String),
    #[error("failed to parse pack TOML: {0}")]
    TomlParse(#[from] toml::de::Error),
    #[error("failed to compile CEL rule '{rule_id}': {reason}")]
    CelCompile { rule_id: String, reason: String },
    #[error("failed to execute CEL rule '{rule_id}': {reason}")]
    CelExec { rule_id: String, reason: String },
    #[error("WASM plugin error: {0}")]
    Wasm(String),
    #[error("storage error: {0}")]
    Facts(String),
    #[error("arithmetic overflow in rule evaluation")]
    ArithmeticOverflow,
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountDef {
    pub code: String,
    pub name: String,
    pub kind: String,
    pub normal_side: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuleDef {
    pub id: String,
    pub severity: Severity,
    pub description: String,
    pub when: String,
    pub assert: String,
    pub hint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackSpec {
    pub id: String,
    pub name: String,
    pub version: String,
    pub jurisdiction: String,
    pub default_currency: String,
    #[serde(default)]
    pub accounts: Vec<AccountDef>,
    #[serde(default)]
    pub rules: Vec<RuleDef>,
}

pub struct CompiledRule {
    pub def: RuleDef,
    when_prog: Program,
    assert_prog: Program,
}

pub struct JurisdictionPack {
    pub spec: PackSpec,
    compiled_rules: Vec<CompiledRule>,
    wasm_plugins: Vec<(String, Vec<u8>)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidationReport {
    pub valid: bool,
    pub pack: String,
    pub book: String,
    pub duration_us: u128,
    pub diagnostics: Vec<Diagnostic>,
}

impl JurisdictionPack {
    /// Load a built-in pack by ID ("es-pgc-2026", "ifrs-core") or from a custom TOML file/directory.
    pub fn load(pack_id_or_path: &str) -> Result<Self, RuleError> {
        let (toml_str, plugins_dir) = match pack_id_or_path {
            "es-pgc-2026" => (BUILTIN_PGC_ES.to_string(), None),
            "ifrs-core" => (BUILTIN_IFRS_CORE.to_string(), None),
            other => {
                let p = Path::new(other);
                if p.is_dir() {
                    let pack_file = p.join("pack.toml");
                    let content = std::fs::read_to_string(&pack_file)?;
                    let pdir = p.join("plugins");
                    (content, pdir.exists().then_some(pdir))
                } else if p.is_file() {
                    (std::fs::read_to_string(p)?, None)
                } else {
                    return Err(RuleError::PackNotFound(other.to_string()));
                }
            }
        };

        let spec: PackSpec = toml::from_str(&toml_str)?;
        let mut compiled_rules = Vec::with_capacity(spec.rules.len());
        for rule in &spec.rules {
            let when_prog = Program::compile(&rule.when).map_err(|e| RuleError::CelCompile {
                rule_id: rule.id.clone(),
                reason: format!("when: {e}"),
            })?;
            let assert_prog =
                Program::compile(&rule.assert).map_err(|e| RuleError::CelCompile {
                    rule_id: rule.id.clone(),
                    reason: format!("assert: {e}"),
                })?;
            compiled_rules.push(CompiledRule {
                def: rule.clone(),
                when_prog,
                assert_prog,
            });
        }

        let mut wasm_plugins = Vec::new();
        if let Some(dir) = plugins_dir {
            for entry in std::fs::read_dir(dir)? {
                let path = entry?.path();
                if path.extension().and_then(|s| s.to_str()) == Some("wasm") {
                    let name = path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("plugin")
                        .to_string();
                    wasm_plugins.push((name, std::fs::read(&path)?));
                }
            }
        }

        Ok(Self {
            spec,
            compiled_rules,
            wasm_plugins,
        })
    }

    /// Search accounts in the pack's Chart of Accounts (used by agents via MCP/CLI).
    pub fn search_accounts(&self, query: &str) -> Vec<&AccountDef> {
        let q = query.to_lowercase();
        self.spec
            .accounts
            .iter()
            .filter(|a| {
                q.is_empty()
                    || a.code.to_lowercase().contains(&q)
                    || a.name.to_lowercase().contains(&q)
                    || a.kind.to_lowercase().contains(&q)
            })
            .collect()
    }

    pub fn is_valid_account(&self, account_id: &str) -> bool {
        if self.spec.accounts.is_empty() {
            return true;
        }
        self.spec
            .accounts
            .iter()
            .any(|a| account_id.starts_with(&a.code))
    }

    /// Validate an event + journal entry against Kernel + COA + Compiled CEL Rules + WASM Plugins.
    pub fn validate_entry(
        &self,
        repo: &impl LedgerFacts,
        book_id: &str,
        event: &EconomicEvent,
        entry: &JournalEntry,
        entry_ref: Option<&str>,
    ) -> Result<ValidationReport, RuleError> {
        self.validate_projected(
            repo,
            book_id,
            event,
            entry,
            entry_ref,
            &batch::Projection::default(),
        )
    }

    fn validate_projected(
        &self,
        repo: &impl LedgerFacts,
        book_id: &str,
        event: &EconomicEvent,
        entry: &JournalEntry,
        entry_ref: Option<&str>,
        projection: &batch::Projection,
    ) -> Result<ValidationReport, RuleError> {
        let started = Instant::now();
        let mut diagnostics = validate_kernel_entry(entry, repo.currency_code(), entry_ref);

        // 1. Validate Chart of Accounts prefixes
        for (idx, line) in entry.lines.iter().enumerate() {
            if !self.is_valid_account(&line.account_id) {
                diagnostics.push(Diagnostic {
                    rule_id: "COA-001".into(),
                    severity: Severity::Error,
                    entry_ref: entry_ref.map(str::to_string),
                    line_index: Some(idx),
                    account: Some(line.account_id.clone()),
                    message: format!(
                        "Account '{}' does not belong to Chart of Accounts '{}'.",
                        line.account_id, self.spec.id
                    ),
                    hint: Some(format!(
                        "Run `libro accounts` or call MCP tool `search_accounts` to look up valid accounts in {}.",
                        self.spec.id
                    )),
                });
            }
        }

        // Precompute fast facts for CEL evaluation
        let is_period_closed = repo.period_closed(book_id, &entry.fiscal_period);

        let mut has_dup_evidence = false;
        for ev in &event.evidence {
            if projection.evidence.contains(&ev.hash) || repo.evidence_posted(book_id, &ev.hash)? {
                has_dup_evidence = true;
                break;
            }
        }

        let evidence_present = !event.evidence.is_empty();
        let counterparty_present = event
            .counterparty_id
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let is_reversal = entry.reverses.is_some();

        // Snapshot line summaries for closures
        let line_accounts: Arc<Vec<String>> =
            Arc::new(entry.lines.iter().map(|l| l.account_id.clone()).collect());
        let line_taxes: Arc<Vec<Option<String>>> =
            Arc::new(entry.lines.iter().map(|l| l.tax_code.clone()).collect());
        let line_amounts: Arc<Vec<(String, Side, i128)>> = Arc::new(
            entry
                .lines
                .iter()
                .map(|l| {
                    (
                        l.account_id.clone(),
                        l.side,
                        l.functional_amount.minor_units,
                    )
                })
                .collect(),
        );

        // Precompute projected balances for prefixes referenced by entry lines (3-char & full)
        let mut projected_cache = std::collections::BTreeMap::<String, i64>::new();
        for line in &entry.lines {
            let prefix3: String = line.account_id.chars().take(3).collect();
            for pref in [prefix3, line.account_id.clone()] {
                if let std::collections::btree_map::Entry::Vacant(slot) =
                    projected_cache.entry(pref)
                {
                    let pref_key = slot.key();
                    let (d, c) = repo.balance_through(book_id, pref_key, &entry.fiscal_period)?;
                    let mut net = (d - c)
                        .checked_add(projection.net(pref_key, &entry.fiscal_period)?)
                        .ok_or(RuleError::ArithmeticOverflow)?;
                    for (acc, side, amt) in line_amounts.iter() {
                        if acc.starts_with(pref_key.as_str()) {
                            net = match side {
                                Side::Debit => net.checked_add(*amt),
                                Side::Credit => net.checked_sub(*amt),
                            }
                            .ok_or(RuleError::ArithmeticOverflow)?;
                        }
                    }
                    slot.insert(net as i64);
                }
            }
        }
        let projected_cache = Arc::new(projected_cache);

        // 2. Build CEL context with deterministic accounting helper functions
        let mut ctx = Context::default();
        {
            let accts = Arc::clone(&line_accounts);
            ctx.add_function("has_account_prefix", move |prefix: Arc<String>| -> bool {
                accts.iter().any(|a| a.starts_with(prefix.as_str()))
            });
        }
        {
            let taxes = Arc::clone(&line_taxes);
            ctx.add_function("has_tax_code", move |code: Arc<String>| -> bool {
                taxes.iter().any(|t| t.as_deref() == Some(code.as_str()))
            });
        }
        {
            let taxes = Arc::clone(&line_taxes);
            ctx.add_function("has_any_tax_code", move |prefix: Arc<String>| -> bool {
                taxes
                    .iter()
                    .any(|t| t.as_deref().is_some_and(|s| s.starts_with(prefix.as_str())))
            });
        }
        {
            let amts = Arc::clone(&line_amounts);
            ctx.add_function("max_account_amount", move |prefix: Arc<String>| -> i64 {
                amts.iter()
                    .filter(|(a, _, _)| a.starts_with(prefix.as_str()))
                    .map(|(_, _, amt)| amt.abs() as i64)
                    .max()
                    .unwrap_or(0)
            });
        }
        {
            let cache = Arc::clone(&projected_cache);
            ctx.add_function("projected_balance", move |prefix: Arc<String>| -> i64 {
                *cache.get(prefix.as_str()).unwrap_or(&0)
            });
        }
        ctx.add_function("has_duplicate_evidence", move || -> bool {
            has_dup_evidence
        });
        ctx.add_function("evidence_present", move || -> bool { evidence_present });
        ctx.add_function("counterparty_present", move || -> bool {
            counterparty_present
        });
        ctx.add_function("is_period_closed", move || -> bool { is_period_closed });
        ctx.add_function("is_reversal", move || -> bool { is_reversal });

        // Evaluate compiled CEL rules
        for rule in &self.compiled_rules {
            let applies = match rule.when_prog.execute(&ctx) {
                Ok(Value::Bool(b)) => b,
                Ok(other) => {
                    return Err(RuleError::CelExec {
                        rule_id: rule.def.id.clone(),
                        reason: format!("'when' returned non-bool: {other:?}"),
                    });
                }
                Err(e) => {
                    return Err(RuleError::CelExec {
                        rule_id: rule.def.id.clone(),
                        reason: e.to_string(),
                    });
                }
            };
            if !applies {
                continue;
            }
            let passed = match rule.assert_prog.execute(&ctx) {
                Ok(Value::Bool(b)) => b,
                Ok(other) => {
                    return Err(RuleError::CelExec {
                        rule_id: rule.def.id.clone(),
                        reason: format!("'assert' returned non-bool: {other:?}"),
                    });
                }
                Err(e) => {
                    return Err(RuleError::CelExec {
                        rule_id: rule.def.id.clone(),
                        reason: e.to_string(),
                    });
                }
            };
            if !passed {
                diagnostics.push(Diagnostic {
                    rule_id: rule.def.id.clone(),
                    severity: rule.def.severity,
                    entry_ref: entry_ref.map(str::to_string),
                    line_index: None,
                    account: None,
                    message: rule.def.description.clone(),
                    hint: rule.def.hint.clone(),
                });
            }
        }

        // 3. Execute optional sandboxed WASM plugins (fuel-metered, zero I/O)
        for (plugin_name, wasm_bytes) in &self.wasm_plugins {
            let total_debit: i64 = entry
                .lines
                .iter()
                .filter(|l| l.side == Side::Debit)
                .map(|l| l.functional_amount.minor_units as i64)
                .sum();
            let code = run_wasm_validator_sandbox(wasm_bytes, total_debit)?;
            if code != 0 {
                diagnostics.push(Diagnostic {
                    rule_id: format!("WASM-{plugin_name}-{code}"),
                    severity: Severity::Error,
                    entry_ref: entry_ref.map(str::to_string),
                    line_index: None,
                    account: None,
                    message: format!(
                        "WASM rule plugin '{plugin_name}' rejected this entry (code {code})."
                    ),
                    hint: Some(
                        "Review the jurisdiction pack's WASM plugin validation requirements."
                            .into(),
                    ),
                });
            }
        }

        let mut reject = |id: &str, message: &str| {
            diagnostics.push(Diagnostic {
                rule_id: id.into(),
                severity: Severity::Error,
                entry_ref: entry_ref.map(str::to_owned),
                line_index: None,
                account: None,
                message: message.into(),
                hint: None,
            });
        };
        if event.event_id != entry.event_id {
            reject(
                "EVENT-001",
                "Entry and economic event must have the same event ID.",
            );
        }
        if is_period_closed {
            reject("PERIOD-001", "The posting period is closed.");
        }
        if entry.fiscal_period != entry.posting_date.format("%Y-%m").to_string() {
            reject(
                "PERIOD-002",
                "The posting date must fall within the specified fiscal period.",
            );
        }
        if let Some(hash) = &entry.reverses
            && !repo.exact_reversal(book_id, hash, event, entry)?
        {
            reject(
                "REVERSAL-001",
                "A reversal must exactly reverse a sealed entry and its event in this book.",
            );
        }
        let has_errors = diagnostics.iter().any(|d| d.severity == Severity::Error);
        Ok(ValidationReport {
            valid: !has_errors,
            pack: format!("{}@{}", self.spec.id, self.spec.version),
            book: book_id.to_string(),
            duration_us: started.elapsed().as_micros(),
            diagnostics,
        })
    }
}

/// Runs a sandboxed WASM module exporting `validate_total_debit(i64) -> i32`
/// with strict instruction fuel limits and zero host I/O.
pub fn run_wasm_validator_sandbox(wasm_bytes: &[u8], total_debit: i64) -> Result<i32, RuleError> {
    let mut config = Config::default();
    config.consume_fuel(true);
    let engine = Engine::new(&config);
    let module = Module::new(&engine, wasm_bytes).map_err(|e| RuleError::Wasm(e.to_string()))?;
    let mut store = Store::new(&engine, ());
    store
        .set_fuel(100_000)
        .map_err(|e| RuleError::Wasm(e.to_string()))?;
    let linker = <Linker<()>>::new(&engine);
    let instance = linker
        .instantiate(&mut store, &module)
        .map_err(|e| RuleError::Wasm(e.to_string()))?
        .start(&mut store)
        .map_err(|e| RuleError::Wasm(e.to_string()))?;
    let func = instance
        .get_typed_func::<i64, i32>(&store, "validate_total_debit")
        .map_err(|e| RuleError::Wasm(e.to_string()))?;
    func.call(&mut store, total_debit)
        .map_err(|e| RuleError::Wasm(e.to_string()))
}
