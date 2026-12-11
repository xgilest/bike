mod batch;
pub use batch::BatchValidation;
use cel_interpreter::{Context, Program, Value};
use chrono::NaiveDate;
use libro_core::{
    AccountKind, AccountRecord, AccountStatus, CounterpartyRecord, Diagnostic, DimensionRecord,
    EconomicEvent, FiscalCalendar, FixedRate, JournalEntry, PeriodKind, Severity, Side,
    TaxCodeRecord, validate_kernel_entry,
};
use uuid::Uuid;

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
    fn fiscal_calendar(&self) -> &FiscalCalendar;
    fn period_closed(&self, book: &str, period: &str) -> bool;
    fn evidence_posted(&self, book: &str, hash: &str) -> Result<bool, RuleError>;
    fn idempotency_posted(&self, book: &str, key: &str) -> Result<bool, RuleError>;
    fn balance_through(
        &self,
        book: &str,
        prefix: &str,
        period: &str,
    ) -> Result<(i128, i128), RuleError>;
    fn account(&self, book: &str, code: &str) -> Result<Option<AccountRecord>, RuleError>;
    fn counterparty(&self, id: Uuid) -> Result<Option<CounterpartyRecord>, RuleError>;
    fn dimension(&self, key: &str, value: &str) -> Result<Option<DimensionRecord>, RuleError>;
    fn has_dimension_key(&self, key: &str) -> Result<bool, RuleError>;
    fn tax_code(&self, book: &str, code: &str) -> Result<Option<TaxCodeRecord>, RuleError>;
    fn has_tax_plan(&self, book: &str) -> Result<bool, RuleError>;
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

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountDef {
    pub code: String,
    pub name: String,
    pub kind: String,
    pub normal_side: String,
    #[serde(default = "default_true")]
    pub is_postable: bool,
    #[serde(default)]
    pub requires_counterparty: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaxDef {
    pub code: String,
    pub name: String,
    pub rate_numerator: i64,
    pub rate_denominator: i64,
    pub regime: String,
    #[serde(default)]
    pub account_prefix: Option<String>,
    #[serde(default)]
    pub valid_from: Option<NaiveDate>,
    #[serde(default)]
    pub valid_to: Option<NaiveDate>,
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
    pub taxes: Vec<TaxDef>,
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

    /// Converts the pack's Chart of Accounts template into event-sourced `AccountRecord`s
    /// to seed a newly initialized book's Master Data catalog.
    pub fn seed_account_records(&self, book_id: &str) -> Vec<AccountRecord> {
        self.spec
            .accounts
            .iter()
            .map(|a| {
                let kind = match a.kind.to_lowercase().as_str() {
                    "asset" => AccountKind::Asset,
                    "liability" => AccountKind::Liability,
                    "equity" => AccountKind::Equity,
                    "revenue" => AccountKind::Revenue,
                    _ => AccountKind::Expense,
                };
                let normal_side = match a.normal_side.to_lowercase().as_str() {
                    "credit" => Side::Credit,
                    _ => Side::Debit,
                };
                AccountRecord {
                    book_id: book_id.to_string(),
                    code: a.code.clone(),
                    name: a.name.clone(),
                    kind,
                    normal_side,
                    is_postable: a.is_postable,
                    parent_code: None,
                    requires_counterparty: a.requires_counterparty,
                    status: AccountStatus::Active,
                    valid_from: None,
                    valid_to: None,
                    version: 1,
                }
            })
            .collect()
    }

    /// Converts the pack's Tax Plan template (`[[taxes]]`) into event-sourced `TaxCodeRecord`s
    /// to seed a newly initialized book's Master Data catalog.
    pub fn seed_tax_records(&self, book_id: &str) -> Vec<TaxCodeRecord> {
        self.spec
            .taxes
            .iter()
            .filter_map(|t| {
                if t.rate_denominator <= 0 {
                    return None;
                }
                let rate = FixedRate {
                    numerator: i128::from(t.rate_numerator),
                    denominator: i128::from(t.rate_denominator),
                    source: None,
                };
                Some(TaxCodeRecord {
                    book_id: book_id.to_string(),
                    code: t.code.clone(),
                    name: t.name.clone(),
                    rate,
                    regime: t.regime.clone(),
                    account_prefix: t.account_prefix.clone(),
                    active: true,
                    valid_from: t.valid_from,
                    valid_to: t.valid_to,
                    version: 1,
                })
            })
            .collect()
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

        // 1. Master Data Referential Integrity & Idempotency (Accounts, Counterparties, Dimensions)
        if let Some(key) = &event.idempotency_key
            && (projection.idempotency.contains(key) || repo.idempotency_posted(book_id, key)?)
        {
            diagnostics.push(Diagnostic {
                rule_id: "REF-007".into(),
                severity: Severity::Error,
                entry_ref: entry_ref.map(str::to_string),
                line_index: None,
                account: None,
                message: format!(
                    "Duplicate idempotency_key '{key}' already exists in book '{book_id}'."
                ),
                hint: Some("Use a unique idempotency_key for distinct economic events.".into()),
            });
        }

        if let Some(cp_id) = event.counterparty_id {
            match repo.counterparty(cp_id)? {
                None => diagnostics.push(Diagnostic {
                    rule_id: "REF-004".into(),
                    severity: Severity::Error,
                    entry_ref: entry_ref.map(str::to_string),
                    line_index: None,
                    account: None,
                    message: format!("Counterparty '{cp_id}' is not registered in Master Data."),
                    hint: Some("Register it first with `libro counterparty add`.".into()),
                }),
                Some(cp) if !cp.active => diagnostics.push(Diagnostic {
                    rule_id: "REF-004".into(),
                    severity: Severity::Error,
                    entry_ref: entry_ref.map(str::to_string),
                    line_index: None,
                    account: None,
                    message: format!("Counterparty '{}' ({cp_id}) is inactive.", cp.legal_name),
                    hint: Some("Select an active counterparty.".into()),
                }),
                Some(_) => {}
            }
        }

        let has_tax_plan = repo.has_tax_plan(book_id)?;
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

            match repo.account(book_id, &line.account_id)? {
                None => diagnostics.push(Diagnostic {
                    rule_id: "REF-001".into(),
                    severity: Severity::Error,
                    entry_ref: entry_ref.map(str::to_string),
                    line_index: Some(idx),
                    account: Some(line.account_id.clone()),
                    message: format!(
                        "Account '{}' is not registered in book '{book_id}'.",
                        line.account_id
                    ),
                    hint: Some(format!(
                        "Register it with `libro account add {} --book {book_id}`.",
                        line.account_id
                    )),
                }),
                Some(acct) => {
                    if !acct.is_postable {
                        diagnostics.push(Diagnostic {
                            rule_id: "REF-002".into(),
                            severity: Severity::Error,
                            entry_ref: entry_ref.map(str::to_string),
                            line_index: Some(idx),
                            account: Some(line.account_id.clone()),
                            message: format!(
                                "Account '{}' ({}) is a header/group account and cannot receive direct postings.",
                                acct.code, acct.name
                            ),
                            hint: Some("Post to a registered postable subaccount.".into()),
                        });
                    }
                    if acct.status != AccountStatus::Active || !acct.is_valid_on(entry.posting_date)
                    {
                        diagnostics.push(Diagnostic {
                            rule_id: "REF-003".into(),
                            severity: Severity::Error,
                            entry_ref: entry_ref.map(str::to_string),
                            line_index: Some(idx),
                            account: Some(line.account_id.clone()),
                            message: format!(
                                "Account '{}' is {:?} or outside its validity window on {}.",
                                acct.code, acct.status, entry.posting_date
                            ),
                            hint: Some("Use an active account valid on posting_date.".into()),
                        });
                    }
                    if acct.requires_counterparty
                        && line.counterparty_id.or(event.counterparty_id).is_none()
                    {
                        diagnostics.push(Diagnostic {
                            rule_id: "REF-005".into(),
                            severity: Severity::Error,
                            entry_ref: entry_ref.map(str::to_string),
                            line_index: Some(idx),
                            account: Some(line.account_id.clone()),
                            message: format!(
                                "Account '{}' ({}) requires a registered counterparty_id.",
                                acct.code, acct.name
                            ),
                            hint: Some(
                                "Attach a registered counterparty UUID to the event or line."
                                    .into(),
                            ),
                        });
                    }
                }
            }

            if let Some(line_cp) = line.counterparty_id {
                match repo.counterparty(line_cp)? {
                    None => diagnostics.push(Diagnostic {
                        rule_id: "REF-004".into(),
                        severity: Severity::Error,
                        entry_ref: entry_ref.map(str::to_string),
                        line_index: Some(idx),
                        account: Some(line.account_id.clone()),
                        message: format!("Line counterparty '{line_cp}' is not registered."),
                        hint: Some("Register it with `libro counterparty add`.".into()),
                    }),
                    Some(cp) if !cp.active => diagnostics.push(Diagnostic {
                        rule_id: "REF-004".into(),
                        severity: Severity::Error,
                        entry_ref: entry_ref.map(str::to_string),
                        line_index: Some(idx),
                        account: Some(line.account_id.clone()),
                        message: format!("Line counterparty '{}' is inactive.", cp.legal_name),
                        hint: Some("Use an active counterparty.".into()),
                    }),
                    Some(_) => {}
                }
            }

            for (dim_key, dim_val) in &line.dimensions {
                if repo.has_dimension_key(dim_key)? {
                    match repo.dimension(dim_key, dim_val)? {
                        None => diagnostics.push(Diagnostic {
                            rule_id: "REF-006".into(),
                            severity: Severity::Error,
                            entry_ref: entry_ref.map(str::to_string),
                            line_index: Some(idx),
                            account: Some(line.account_id.clone()),
                            message: format!(
                                "Dimension '{dim_key}={dim_val}' is not registered in the dimension catalog."
                            ),
                            hint: Some(format!("Register it with `libro dimension add {dim_key} {dim_val}`.")),
                        }),
                        Some(d) if !d.active => diagnostics.push(Diagnostic {
                            rule_id: "REF-006".into(),
                            severity: Severity::Error,
                            entry_ref: entry_ref.map(str::to_string),
                            line_index: Some(idx),
                            account: Some(line.account_id.clone()),
                            message: format!("Dimension '{dim_key}={dim_val}' is inactive."),
                            hint: Some("Use an active dimension value.".into()),
                        }),
                        Some(_) => {}
                    }
                }
            }

            if has_tax_plan {
                if let Some(code) = &line.tax_code {
                    match repo.tax_code(book_id, code)? {
                        None => diagnostics.push(Diagnostic {
                            rule_id: "TAX-001".into(),
                            severity: Severity::Error,
                            entry_ref: entry_ref.map(str::to_string),
                            line_index: Some(idx),
                            account: Some(line.account_id.clone()),
                            message: format!(
                                "Tax code '{code}' is not registered in the tax plan of book '{book_id}'."
                            ),
                            hint: Some(format!(
                                "Use a code from `libro taxes --book {book_id}` or register it with `libro tax add`."
                            )),
                        }),
                        Some(rec) if !rec.active || !rec.is_valid_on(entry.posting_date) => {
                            diagnostics.push(Diagnostic {
                                rule_id: "TAX-002".into(),
                                severity: Severity::Error,
                                entry_ref: entry_ref.map(str::to_string),
                                line_index: Some(idx),
                                account: Some(line.account_id.clone()),
                                message: format!(
                                    "Tax code '{}' is inactive or outside its validity window on {}.",
                                    rec.code, entry.posting_date
                                ),
                                hint: Some("Use an active tax code valid on posting_date.".into()),
                            });
                        }
                        Some(_) => {}
                    }
                }

                if let Some(td) = &line.tax_detail {
                    match repo.tax_code(book_id, &td.tax_code)? {
                        None => diagnostics.push(Diagnostic {
                            rule_id: "TAX-001".into(),
                            severity: Severity::Error,
                            entry_ref: entry_ref.map(str::to_string),
                            line_index: Some(idx),
                            account: Some(line.account_id.clone()),
                            message: format!(
                                "Tax detail code '{}' is not registered in the tax plan of book '{book_id}'.",
                                td.tax_code
                            ),
                            hint: Some(format!(
                                "Use a code from `libro taxes --book {book_id}` or register it with `libro tax add`."
                            )),
                        }),
                        Some(rec) => {
                            if !rec.active || !rec.is_valid_on(entry.posting_date) {
                                diagnostics.push(Diagnostic {
                                    rule_id: "TAX-002".into(),
                                    severity: Severity::Error,
                                    entry_ref: entry_ref.map(str::to_string),
                                    line_index: Some(idx),
                                    account: Some(line.account_id.clone()),
                                    message: format!(
                                        "Tax code '{}' is inactive or outside its validity window on {}.",
                                        rec.code, entry.posting_date
                                    ),
                                    hint: Some(
                                        "Use an active tax code valid on posting_date.".into(),
                                    ),
                                });
                            }
                            if !rec.matches_rate(&td.rate) {
                                diagnostics.push(Diagnostic {
                                    rule_id: "TAX-003".into(),
                                    severity: Severity::Error,
                                    entry_ref: entry_ref.map(str::to_string),
                                    line_index: Some(idx),
                                    account: Some(line.account_id.clone()),
                                    message: format!(
                                        "Tax detail rate {}/{} does not match statutory rate {}/{} for tax code '{}'.",
                                        td.rate.numerator,
                                        td.rate.denominator,
                                        rec.rate.numerator,
                                        rec.rate.denominator,
                                        rec.code
                                    ),
                                    hint: Some(
                                        "Use the exact statutory rate defined in the book's tax plan."
                                            .into(),
                                    ),
                                });
                            }
                            if let Some(ref regime) = td.regime
                                && regime != &rec.regime
                            {
                                diagnostics.push(Diagnostic {
                                    rule_id: "TAX-004".into(),
                                    severity: Severity::Error,
                                    entry_ref: entry_ref.map(str::to_string),
                                    line_index: Some(idx),
                                    account: Some(line.account_id.clone()),
                                    message: format!(
                                        "Tax detail regime '{regime}' does not match statutory regime '{}' for tax code '{}'.",
                                        rec.regime, rec.code
                                    ),
                                    hint: Some(format!(
                                        "Use regime '{}' or omit regime to inherit from the tax plan.",
                                        rec.regime
                                    )),
                                });
                            }
                        }
                    }
                }
            }
        }

        // Precompute fast facts for CEL evaluation
        let period_str = entry.fiscal_period.as_canonical_str();
        let is_period_closed = repo.period_closed(book_id, &period_str);

        let mut has_dup_evidence = false;
        for ev in &event.evidence {
            if projection.evidence.contains(&ev.hash) || repo.evidence_posted(book_id, &ev.hash)? {
                has_dup_evidence = true;
                break;
            }
        }

        let evidence_present = !event.evidence.is_empty();
        let counterparty_present = event.counterparty_id.is_some()
            || entry.lines.iter().any(|l| l.counterparty_id.is_some());
        let is_reversal = entry.reverses.is_some();

        // Snapshot line summaries for closures
        let line_accounts: Arc<Vec<String>> =
            Arc::new(entry.lines.iter().map(|l| l.account_id.clone()).collect());
        let line_taxes: Arc<Vec<Option<String>>> = Arc::new(
            entry
                .lines
                .iter()
                .map(|l| {
                    l.tax_code
                        .clone()
                        .or_else(|| l.tax_detail.as_ref().map(|t| t.tax_code.clone()))
                })
                .collect(),
        );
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
                    let (d, c) = repo.balance_through(book_id, pref_key, &period_str)?;
                    let mut net = (d - c)
                        .checked_add(projection.net(pref_key, &period_str)?)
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
        let expected_period = repo.fiscal_calendar().period_for_date(entry.posting_date);
        let period_matches = match entry.fiscal_period.kind {
            PeriodKind::Opening | PeriodKind::Adjustment(_) => {
                entry.fiscal_period.fiscal_year == expected_period.fiscal_year
            }
            PeriodKind::Month(_) | PeriodKind::Quarter(_) => entry.fiscal_period == expected_period,
        };
        if !period_matches {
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
