use crate::CoreError;
use chrono::{Datelike, NaiveDate};
use serde::{Deserialize, Serialize};
use std::fmt;

/// Granularity of operating periods within a fiscal year.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeriodGranularity {
    #[default]
    Monthly,
    Quarterly,
}

/// Configurable fiscal calendar supporting both calendar years (Jan-Dec) and non-calendar
/// fiscal years (e.g. April-March in UK/JP/IN, October-September in US Gov, July-June in AU).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FiscalCalendar {
    /// Starting month of the fiscal year (`1` = January, `4` = April, `7` = July, `10` = October).
    pub year_start_month: u8,
    /// Operating period granularity (`Monthly` = 1..12, `Quarterly` = Q1..Q4).
    #[serde(default)]
    pub granularity: PeriodGranularity,
    /// Number of special closing/adjustment periods allowed (default `1` -> period `13`; max `4` -> `13..=16`).
    #[serde(default = "default_adjustment_periods")]
    pub adjustment_periods: u8,
}

fn default_adjustment_periods() -> u8 {
    1
}

impl Default for FiscalCalendar {
    fn default() -> Self {
        Self {
            year_start_month: 1,
            granularity: PeriodGranularity::Monthly,
            adjustment_periods: 1,
        }
    }
}

impl FiscalCalendar {
    pub fn new(
        year_start_month: u8,
        granularity: PeriodGranularity,
        adjustment_periods: u8,
    ) -> Result<Self, CoreError> {
        if !(1..=12).contains(&year_start_month) {
            return Err(CoreError::InvalidFiscalPeriod(format!(
                "year_start_month must be 1..=12, got {year_start_month}"
            )));
        }
        if adjustment_periods > 4 {
            return Err(CoreError::InvalidFiscalPeriod(format!(
                "adjustment_periods must be 0..=4, got {adjustment_periods}"
            )));
        }
        Ok(Self {
            year_start_month,
            granularity,
            adjustment_periods,
        })
    }

    /// Maps any calendar `NaiveDate` to its corresponding operating `FiscalPeriod`.
    ///
    /// For non-calendar fiscal years (e.g. `year_start_month = 4`), `2026-04-01` belongs to
    /// fiscal year `2026` (period 1 / Q1), while `2027-02-15` belongs to fiscal year `2026`
    /// (period 11 / Q4).
    pub fn period_for_date(&self, date: NaiveDate) -> FiscalPeriod {
        let cal_year = u16::try_from(date.year()).unwrap_or(0);
        let cal_month = date.month() as u8;

        let (fiscal_year, offset_month) = if cal_month >= self.year_start_month {
            (cal_year, cal_month - self.year_start_month + 1)
        } else {
            (
                cal_year.saturating_sub(1),
                12 - self.year_start_month + cal_month + 1,
            )
        };

        let kind = match self.granularity {
            PeriodGranularity::Monthly => PeriodKind::Month(offset_month),
            PeriodGranularity::Quarterly => PeriodKind::Quarter((offset_month - 1) / 3 + 1),
        };

        FiscalPeriod { fiscal_year, kind }
    }
}

/// Modality of an accounting period within a fiscal year.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeriodKind {
    /// Period 0: opening balances carried forward from the prior fiscal year.
    Opening,
    /// Monthly operating period (`1..=12`).
    Month(u8),
    /// Quarterly operating period (`1..=4`, formatted as `Q1`..`Q4`).
    Quarter(u8),
    /// Special closing / audit adjustment period (`13..=16`).
    Adjustment(u8),
}

/// Typed fiscal period (`YYYY-00`, `YYYY-01`..`YYYY-12`, `YYYY-Q1`..`YYYY-Q4`, `YYYY-13`..`YYYY-16`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct FiscalPeriod {
    pub fiscal_year: u16,
    pub kind: PeriodKind,
}

impl FiscalPeriod {
    pub fn opening(fiscal_year: u16) -> Self {
        Self {
            fiscal_year,
            kind: PeriodKind::Opening,
        }
    }

    pub fn month(fiscal_year: u16, month: u8) -> Result<Self, CoreError> {
        if !(1..=12).contains(&month) {
            return Err(CoreError::InvalidFiscalPeriod(format!(
                "{fiscal_year:04}-{month:02}"
            )));
        }
        Ok(Self {
            fiscal_year,
            kind: PeriodKind::Month(month),
        })
    }

    pub fn quarter(fiscal_year: u16, quarter: u8) -> Result<Self, CoreError> {
        if !(1..=4).contains(&quarter) {
            return Err(CoreError::InvalidFiscalPeriod(format!(
                "{fiscal_year:04}-Q{quarter}"
            )));
        }
        Ok(Self {
            fiscal_year,
            kind: PeriodKind::Quarter(quarter),
        })
    }

    pub fn adjustment(fiscal_year: u16, period: u8) -> Result<Self, CoreError> {
        if !(13..=16).contains(&period) {
            return Err(CoreError::InvalidFiscalPeriod(format!(
                "{fiscal_year:04}-{period:02}"
            )));
        }
        Ok(Self {
            fiscal_year,
            kind: PeriodKind::Adjustment(period),
        })
    }

    /// Parses canonical period strings:
    /// - `"2026-00"` -> `Opening`
    /// - `"2026-03"` -> `Month(3)`
    /// - `"2026-Q1"` -> `Quarter(1)`
    /// - `"2026-13"` -> `Adjustment(13)`
    pub fn parse(raw: &str) -> Result<Self, CoreError> {
        let trimmed = raw.trim();
        let (year_part, p_part) = trimmed
            .split_once('-')
            .ok_or_else(|| CoreError::InvalidFiscalPeriod(raw.to_string()))?;
        if year_part.len() != 4 {
            return Err(CoreError::InvalidFiscalPeriod(raw.to_string()));
        }
        let fiscal_year: u16 = year_part
            .parse()
            .map_err(|_| CoreError::InvalidFiscalPeriod(raw.to_string()))?;

        if let Some(q_str) = p_part
            .strip_prefix('Q')
            .or_else(|| p_part.strip_prefix('q'))
        {
            let q: u8 = q_str
                .parse()
                .map_err(|_| CoreError::InvalidFiscalPeriod(raw.to_string()))?;
            return Self::quarter(fiscal_year, q);
        }

        if p_part.len() != 2 {
            return Err(CoreError::InvalidFiscalPeriod(raw.to_string()));
        }
        let num: u8 = p_part
            .parse()
            .map_err(|_| CoreError::InvalidFiscalPeriod(raw.to_string()))?;
        match num {
            0 => Ok(Self::opening(fiscal_year)),
            1..=12 => Self::month(fiscal_year, num),
            13..=16 => Self::adjustment(fiscal_year, num),
            _ => Err(CoreError::InvalidFiscalPeriod(raw.to_string())),
        }
    }

    /// Canonical sortable key string (e.g. `"2026-00"`, `"2026-03"`, `"2026-Q1"`, `"2026-13"`).
    pub fn as_canonical_str(&self) -> String {
        match self.kind {
            PeriodKind::Opening => format!("{:04}-00", self.fiscal_year),
            PeriodKind::Month(m) => format!("{:04}-{m:02}", self.fiscal_year),
            PeriodKind::Quarter(q) => format!("{:04}-Q{q}", self.fiscal_year),
            PeriodKind::Adjustment(a) => format!("{:04}-{a:02}", self.fiscal_year),
        }
    }
}

impl fmt::Display for FiscalPeriod {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.as_canonical_str())
    }
}
