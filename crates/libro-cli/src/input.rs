use anyhow::{Context, Result, bail};
use chrono::NaiveDate;
use libro_core::{
    BookScope, Currency, EconomicEvent, EvidenceRef, FixedRate, JournalEntry, Money, PostingLine,
    Side,
};
use serde::Deserialize;
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(untagged)]
pub(crate) enum EntryPayload {
    BatchObject {
        label: Option<String>,
        entries: Vec<EntryInput>,
    },
    Array(Vec<EntryInput>),
    Single(EntryInput),
}

#[derive(Deserialize)]
pub(crate) struct EntryInput {
    pub(crate) date: String,
    pub(crate) description: String,
    #[serde(default)]
    pub(crate) book: Option<String>,
    #[serde(default)]
    pub(crate) counterparty_id: Option<String>,
    #[serde(default)]
    pub(crate) evidence_hash: Option<String>,
    pub(crate) lines: Vec<LineInput>,
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(crate) enum FxRateInput {
    Decimal(String),
    Rational {
        numerator: i128,
        denominator: i128,
        #[serde(default)]
        source: Option<String>,
    },
}

impl FxRateInput {
    fn into_fixed_rate(self) -> Result<FixedRate> {
        match self {
            FxRateInput::Decimal(s) => Ok(FixedRate::parse_decimal(&s, None)?),
            FxRateInput::Rational {
                numerator,
                denominator,
                source,
            } => Ok(FixedRate {
                numerator,
                denominator,
                source,
            }),
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct LineInput {
    pub(crate) account: String,
    pub(crate) side: Side,
    /// Exact decimal string (e.g. `"100.50"`). Mutually exclusive with `amount_minor`.
    #[serde(default)]
    pub(crate) amount: Option<String>,
    /// Integer minor units (e.g. `10050` for 100.50 EUR). Mutually exclusive with `amount`.
    #[serde(default)]
    pub(crate) amount_minor: Option<i128>,
    /// Optional line currency (ISO code, name, or unambiguous symbol); defaults to repository functional currency.
    #[serde(default)]
    pub(crate) currency: Option<String>,
    /// Required when `currency` differs from repository functional currency (decimal string `"0.92"` or `{numerator, denominator}`).
    #[serde(default)]
    pub(crate) fx_rate: Option<FxRateInput>,
    /// Optional explicit functional amount (decimal string); auto-computed via `fx_rate` when omitted.
    #[serde(default)]
    pub(crate) functional_amount: Option<String>,
    #[serde(default)]
    pub(crate) tax_code: Option<String>,
    #[serde(default)]
    pub(crate) dimensions: BTreeMap<String, String>,
}

pub(crate) fn parse_entry_input(
    input: EntryInput,
    functional_currency: &Currency,
) -> Result<(EconomicEvent, JournalEntry)> {
    let date = NaiveDate::parse_from_str(&input.date, "%Y-%m-%d")
        .context("Invalid date format (expected YYYY-MM-DD)")?;

    let mut evidence = Vec::new();
    if let Some(h) = input.evidence_hash {
        evidence.push(EvidenceRef {
            hash: h,
            uri: None,
            kind: Some("document".into()),
        });
    }

    let event = EconomicEvent {
        event_id: Uuid::now_v7(),
        occurred_at: date,
        description: input.description.clone(),
        evidence,
        counterparty_id: input.counterparty_id,
        metadata: BTreeMap::new(),
    };

    let mut lines = Vec::with_capacity(input.lines.len());
    for l in input.lines {
        let line_currency = match l.currency.as_deref() {
            Some(c) => Currency::resolve(c)?,
            None => functional_currency.clone(),
        };
        let orig = match (l.amount.as_deref(), l.amount_minor) {
            (Some(dec), None) => Money::from_decimal(dec, &line_currency)?,
            (None, Some(minor)) => Money::from_minor(minor, &line_currency),
            (Some(_), Some(_)) => {
                bail!(
                    "Line for account '{}' cannot set both 'amount' and 'amount_minor'",
                    l.account
                );
            }
            (None, None) => {
                bail!(
                    "Line for account '{}' must specify either 'amount' (e.g. \"100.50\") or 'amount_minor'",
                    l.account
                );
            }
        };

        let fx_rate = match l.fx_rate {
            Some(r) => Some(r.into_fixed_rate()?),
            None => None,
        };

        let func = if let Some(explicit_func) = l.functional_amount.as_deref() {
            Money::from_decimal(explicit_func, functional_currency)?
        } else if line_currency.code == functional_currency.code {
            Money::from_minor(orig.minor_units, functional_currency)
        } else if let Some(rate) = &fx_rate {
            orig.convert_to(functional_currency, rate)?
        } else {
            // Preserve foreign original_amount; kernel validation (KERNEL-009) will report missing fx_rate clearly.
            Money::from_minor(orig.minor_units, functional_currency)
        };

        lines.push(PostingLine {
            account_id: l.account,
            side: l.side,
            original_amount: orig,
            functional_amount: func,
            fx_rate,
            dimensions: l.dimensions,
            tax_code: l.tax_code,
        });
    }

    let entry = JournalEntry {
        event_id: event.event_id,
        book_scope: match input.book {
            Some(b) => BookScope::Specific(b),
            None => BookScope::Common,
        },
        posting_date: date,
        fiscal_period: date.format("%Y-%m").to_string(),
        description: input.description,
        reverses: None,
        lines,
    };

    Ok((event, entry))
}
