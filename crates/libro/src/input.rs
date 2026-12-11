use crate::Error;
type Result<T> = std::result::Result<T, Error>;
use chrono::NaiveDate;
use libro_core::{
    BookScope, Currency, EconomicEvent, EntryKind, EvidenceRef, FiscalCalendar, FiscalPeriod,
    FixedRate, JournalEntry, Money, OpenItemAction, OpenItemRef, PostingLine, Side, TaxDetail,
};
use serde::{Deserialize, Deserializer, de::Error as _};
use serde_json::Value;
use std::collections::BTreeMap;
use uuid::Uuid;

/// JSON input accepted by all clients: a single entry, an array, or a labeled batch.
pub enum EntryPayload {
    BatchObject {
        label: Option<String>,
        entries: Vec<EntryInput>,
    },
    Array(Vec<EntryInput>),
    Single(Box<EntryInput>),
}

impl<'de> Deserialize<'de> for EntryPayload {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Batch {
            label: Option<String>,
            entries: Vec<EntryInput>,
        }
        let value = Value::deserialize(deserializer)?;
        if value.is_array() {
            serde_json::from_value(value)
                .map(Self::Array)
                .map_err(D::Error::custom)
        } else if value.get("entries").is_some() {
            let batch: Batch = serde_json::from_value(value).map_err(D::Error::custom)?;
            Ok(Self::BatchObject {
                label: batch.label,
                entries: batch.entries,
            })
        } else {
            serde_json::from_value(value)
                .map(Box::new)
                .map(Self::Single)
                .map_err(D::Error::custom)
        }
    }
}

#[derive(Deserialize)]
pub struct EntryInput {
    /// Shorthand date used as default for `posting_date`, `document_date`, and `accrual_date`.
    #[serde(default)]
    pub date: Option<String>,
    #[serde(default)]
    pub posting_date: Option<String>,
    #[serde(default)]
    pub document_date: Option<String>,
    #[serde(default)]
    pub accrual_date: Option<String>,
    #[serde(default)]
    pub fiscal_period: Option<String>,
    #[serde(default)]
    pub entry_kind: EntryKind,
    pub description: String,
    #[serde(default)]
    pub book: Option<String>,
    #[serde(default)]
    pub external_ref: Option<String>,
    #[serde(default)]
    pub idempotency_key: Option<String>,
    #[serde(default)]
    pub counterparty_id: Option<Uuid>,
    #[serde(default)]
    pub created_by: Option<String>,
    #[serde(default)]
    pub evidence_hash: Option<String>,
    pub lines: Vec<LineInput>,
}

pub enum FxRateInput {
    Decimal(String),
    Rational {
        numerator: i128,
        denominator: i128,
        source: Option<String>,
    },
}

impl<'de> Deserialize<'de> for FxRateInput {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Rational {
            numerator: i128,
            denominator: i128,
            source: Option<String>,
        }
        let value = Value::deserialize(deserializer)?;
        if let Value::String(decimal) = value {
            return Ok(Self::Decimal(decimal));
        }
        let rate: Rational = serde_json::from_value(value).map_err(D::Error::custom)?;
        Ok(Self::Rational {
            numerator: rate.numerator,
            denominator: rate.denominator,
            source: rate.source,
        })
    }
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
pub struct TaxDetailInput {
    pub tax_code: String,
    pub tax_base: String,
    pub rate: FxRateInput,
    #[serde(default)]
    pub regime: Option<String>,
}

#[derive(Deserialize)]
pub struct OpenItemInput {
    pub open_item_id: Uuid,
    pub action: OpenItemAction,
}

#[derive(Deserialize)]
pub struct LineInput {
    pub account: String,
    pub side: Side,
    #[serde(default)]
    pub amount: Option<String>,
    #[serde(default)]
    pub amount_minor: Option<i128>,
    #[serde(default)]
    pub currency: Option<String>,
    #[serde(default)]
    pub fx_rate: Option<FxRateInput>,
    #[serde(default)]
    pub functional_amount: Option<String>,
    #[serde(default)]
    pub counterparty_id: Option<Uuid>,
    #[serde(default)]
    pub tax_code: Option<String>,
    #[serde(default)]
    pub tax_detail: Option<TaxDetailInput>,
    #[serde(default)]
    pub open_item: Option<OpenItemInput>,
    #[serde(default)]
    pub dimensions: BTreeMap<String, String>,
}

pub fn parse_entry_input(
    input: EntryInput,
    functional_currency: &Currency,
    calendar: &FiscalCalendar,
) -> Result<(EconomicEvent, JournalEntry)> {
    let posting_date = match (input.posting_date.as_deref(), input.date.as_deref()) {
        (Some(p), _) => NaiveDate::parse_from_str(p, "%Y-%m-%d").map_err(Error::Date)?,
        (None, Some(d)) => NaiveDate::parse_from_str(d, "%Y-%m-%d").map_err(Error::Date)?,
        (None, None) => {
            return Err(Error::Input(
                "Entry must specify 'posting_date' (or shorthand 'date')".into(),
            ));
        }
    };
    let document_date = match input.document_date.as_deref() {
        Some(d) => NaiveDate::parse_from_str(d, "%Y-%m-%d").map_err(Error::Date)?,
        None => posting_date,
    };
    let accrual_date = match input.accrual_date.as_deref() {
        Some(d) => NaiveDate::parse_from_str(d, "%Y-%m-%d").map_err(Error::Date)?,
        None => document_date,
    };
    let fiscal_period = match input.fiscal_period.as_deref() {
        Some(p) => FiscalPeriod::parse(p)?,
        None => calendar.period_for_date(posting_date),
    };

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
        document_date,
        accrual_date,
        description: input.description.clone(),
        external_ref: input.external_ref,
        idempotency_key: input.idempotency_key,
        counterparty_id: input.counterparty_id,
        created_by: input.created_by.unwrap_or_else(|| "libro".to_string()),
        evidence,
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
                return Err(Error::Input(format!(
                    "Line for account '{}' cannot set both 'amount' and 'amount_minor'",
                    l.account
                )));
            }
            (None, None) => {
                return Err(Error::Input(format!(
                    "Line for account '{}' must specify either 'amount' (e.g. \"100.50\") or 'amount_minor'",
                    l.account
                )));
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
            Money::from_minor(orig.minor_units, functional_currency)
        };

        let tax_detail = match l.tax_detail {
            Some(td) => Some(TaxDetail {
                tax_code: td.tax_code,
                tax_base: Money::from_decimal(&td.tax_base, functional_currency)?,
                rate: td.rate.into_fixed_rate()?,
                regime: td.regime,
            }),
            None => None,
        };

        let open_item = l.open_item.map(|oi| OpenItemRef {
            open_item_id: oi.open_item_id,
            action: oi.action,
        });

        lines.push(PostingLine {
            account_id: l.account,
            side: l.side,
            original_amount: orig,
            functional_amount: func,
            fx_rate,
            counterparty_id: l.counterparty_id,
            dimensions: l.dimensions,
            tax_code: l.tax_code,
            tax_detail,
            open_item,
        });
    }

    let entry = JournalEntry {
        event_id: event.event_id,
        book_scope: match input.book {
            Some(b) => BookScope::Specific(b),
            None => BookScope::Common,
        },
        entry_kind: input.entry_kind,
        posting_date,
        fiscal_period,
        description: input.description,
        reverses: None,
        lines,
    };

    Ok((event, entry))
}
