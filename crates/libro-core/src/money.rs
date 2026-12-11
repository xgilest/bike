use crate::CoreError;
use crate::currency::Currency;
use serde::{Deserialize, Serialize};
use std::fmt;

/// Exact fixed-point monetary amount (never uses floating point).
///
/// Currency-agnostic: works identically for any ISO-4217 currency and decimal scale
/// (e.g. `scale = 2` for EUR/USD, `scale = 0` for JPY, `scale = 3` for KWD/BHD).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Money {
    /// Amount in minor units (e.g., cents for `scale = 2`). Must be > 0 in posting lines.
    pub minor_units: i128,
    /// ISO-4217 3-letter currency code (e.g., `"EUR"`, `"USD"`, `"JPY"`).
    pub currency: String,
    /// Decimal places for this currency.
    #[serde(default = "default_scale")]
    pub scale: u8,
}

fn default_scale() -> u8 {
    2
}

impl Money {
    /// Creates a `Money` value from exact integer minor units, currency code, and decimal scale.
    pub fn new(minor_units: i128, currency: impl Into<String>, scale: u8) -> Self {
        Self {
            minor_units,
            currency: currency.into().to_uppercase(),
            scale,
        }
    }

    /// Creates a `Money` value from integer minor units using a resolved [`Currency`].
    pub fn from_minor(minor_units: i128, currency: &Currency) -> Self {
        Self::new(minor_units, currency.code.clone(), currency.scale)
    }

    /// Parses an exact base-10 decimal string using a resolved [`Currency`] (scale is inferred automatically).
    pub fn from_decimal(raw: &str, currency: &Currency) -> Result<Self, CoreError> {
        Self::parse_decimal(raw, currency.code.clone(), currency.scale)
    }

    /// Parses an exact base-10 decimal string (e.g. `"100.50"`, `"42"`, `"0.05"`) into
    /// fixed-point minor units without ever using floating-point arithmetic.
    ///
    /// Rejects inputs with more fractional digits than `scale` to prevent silent rounding.
    pub fn parse_decimal(
        raw: &str,
        currency: impl Into<String>,
        scale: u8,
    ) -> Result<Self, CoreError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(CoreError::InvalidDecimalAmount {
                input: raw.to_string(),
                reason: "amount cannot be empty".into(),
            });
        }

        let (negative, unsigned) = if let Some(rest) = trimmed.strip_prefix('-') {
            (true, rest)
        } else if let Some(rest) = trimmed.strip_prefix('+') {
            (false, rest)
        } else {
            (false, trimmed)
        };

        let mut parts = unsigned.split('.');
        let whole_str = parts.next().unwrap_or("");
        let frac_str = parts.next();
        if parts.next().is_some() {
            return Err(CoreError::InvalidDecimalAmount {
                input: raw.to_string(),
                reason: "multiple decimal separators".into(),
            });
        }

        let frac = frac_str.unwrap_or("");
        if whole_str.is_empty() && frac.is_empty() {
            return Err(CoreError::InvalidDecimalAmount {
                input: raw.to_string(),
                reason: "no digits found".into(),
            });
        }
        if !whole_str.bytes().all(|b| b.is_ascii_digit())
            || !frac.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(CoreError::InvalidDecimalAmount {
                input: raw.to_string(),
                reason: "expected ASCII digits with optional single '.' separator".into(),
            });
        }
        if frac.len() > usize::from(scale) {
            return Err(CoreError::InvalidDecimalAmount {
                input: raw.to_string(),
                reason: format!(
                    "too many decimal places (got {}, max {scale} for this currency)",
                    frac.len()
                ),
            });
        }

        let whole: i128 = if whole_str.is_empty() {
            0
        } else {
            whole_str
                .parse()
                .map_err(|_| CoreError::InvalidDecimalAmount {
                    input: raw.to_string(),
                    reason: "integer part overflow".into(),
                })?
        };

        let factor = 10i128.checked_pow(u32::from(scale)).ok_or_else(|| {
            CoreError::InvalidDecimalAmount {
                input: raw.to_string(),
                reason: "scale overflow".into(),
            }
        })?;

        let mut frac_val: i128 = 0;
        for b in frac.bytes() {
            frac_val = frac_val
                .checked_mul(10)
                .and_then(|v| v.checked_add(i128::from(b - b'0')))
                .ok_or_else(|| CoreError::InvalidDecimalAmount {
                    input: raw.to_string(),
                    reason: "fractional part overflow".into(),
                })?;
        }
        let pad_exp = u32::from(scale) - frac.len() as u32;
        if pad_exp > 0 {
            let pad =
                10i128
                    .checked_pow(pad_exp)
                    .ok_or_else(|| CoreError::InvalidDecimalAmount {
                        input: raw.to_string(),
                        reason: "scale padding overflow".into(),
                    })?;
            frac_val =
                frac_val
                    .checked_mul(pad)
                    .ok_or_else(|| CoreError::InvalidDecimalAmount {
                        input: raw.to_string(),
                        reason: "fractional scaling overflow".into(),
                    })?;
        }

        let abs_minor = whole
            .checked_mul(factor)
            .and_then(|v| v.checked_add(frac_val))
            .ok_or_else(|| CoreError::InvalidDecimalAmount {
                input: raw.to_string(),
                reason: "amount overflow".into(),
            })?;

        let minor_units = if negative {
            abs_minor
                .checked_neg()
                .ok_or_else(|| CoreError::InvalidDecimalAmount {
                    input: raw.to_string(),
                    reason: "negation overflow".into(),
                })?
        } else {
            abs_minor
        };

        Ok(Self::new(minor_units, currency, scale))
    }

    /// Formats the fixed-point amount as a base-10 decimal string without currency suffix.
    pub fn format_decimal(&self) -> String {
        let sign = if self.minor_units < 0 { "-" } else { "" };
        let abs = self.minor_units.unsigned_abs();
        if self.scale == 0 {
            return format!("{sign}{abs}");
        }
        let factor = 10u128.pow(u32::from(self.scale));
        let whole = abs / factor;
        let frac = abs % factor;
        format!("{sign}{whole}.{frac:0width$}", width = self.scale as usize)
    }

    /// Checked addition requiring identical currency and decimal scale.
    pub fn checked_add(&self, other: &Self) -> Result<Self, CoreError> {
        if self.currency != other.currency || self.scale != other.scale {
            return Err(CoreError::CurrencyMismatch {
                left: format!("{} (scale {})", self.currency, self.scale),
                right: format!("{} (scale {})", other.currency, other.scale),
            });
        }
        let sum = self
            .minor_units
            .checked_add(other.minor_units)
            .ok_or(CoreError::ArithmeticOverflow)?;
        Ok(Self::new(sum, self.currency.clone(), self.scale))
    }

    /// Checked subtraction requiring identical currency and decimal scale.
    pub fn checked_sub(&self, other: &Self) -> Result<Self, CoreError> {
        if self.currency != other.currency || self.scale != other.scale {
            return Err(CoreError::CurrencyMismatch {
                left: format!("{} (scale {})", self.currency, self.scale),
                right: format!("{} (scale {})", other.currency, other.scale),
            });
        }
        let diff = self
            .minor_units
            .checked_sub(other.minor_units)
            .ok_or(CoreError::ArithmeticOverflow)?;
        Ok(Self::new(diff, self.currency.clone(), self.scale))
    }

    /// Converts this monetary amount into `target` currency using an exact rational `rate`
    /// (`1 unit of self = rate.numerator / rate.denominator units of target`).
    ///
    /// Handles cross-scale conversions (e.g. `USD` scale 2 -> `JPY` scale 0) using exact
    /// integer arithmetic and Half-Even (banker's) rounding — never floating point.
    pub fn convert_to(&self, target: &Currency, rate: &FixedRate) -> Result<Self, CoreError> {
        if rate.denominator <= 0 || rate.numerator <= 0 {
            return Err(CoreError::InvalidExchangeRate);
        }

        let negative = self.minor_units < 0;
        let abs_minor = self
            .minor_units
            .checked_abs()
            .ok_or(CoreError::ArithmeticOverflow)?;

        let mut num = abs_minor
            .checked_mul(rate.numerator)
            .ok_or(CoreError::ArithmeticOverflow)?;
        let mut den = rate.denominator;

        if target.scale > self.scale {
            let factor = 10i128
                .checked_pow(u32::from(target.scale - self.scale))
                .ok_or(CoreError::ArithmeticOverflow)?;
            num = num
                .checked_mul(factor)
                .ok_or(CoreError::ArithmeticOverflow)?;
        } else if self.scale > target.scale {
            let factor = 10i128
                .checked_pow(u32::from(self.scale - target.scale))
                .ok_or(CoreError::ArithmeticOverflow)?;
            den = den
                .checked_mul(factor)
                .ok_or(CoreError::ArithmeticOverflow)?;
        }

        let quot = num / den;
        let rem = num % den;
        let twice_rem = rem.checked_mul(2).ok_or(CoreError::ArithmeticOverflow)?;

        // Half-Even (banker's) rounding
        let rounded = if twice_rem > den || (twice_rem == den && quot % 2 != 0) {
            quot.checked_add(1).ok_or(CoreError::ArithmeticOverflow)?
        } else {
            quot
        };

        let signed = if negative {
            rounded.checked_neg().ok_or(CoreError::ArithmeticOverflow)?
        } else {
            rounded
        };

        Ok(Self::from_minor(signed, target))
    }
}

impl fmt::Display for Money {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.format_decimal(), self.currency)
    }
}

/// Exact rational exchange rate (`numerator / denominator`), never floating point.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FixedRate {
    pub numerator: i128,
    pub denominator: i128,
    pub source: Option<String>,
}

impl FixedRate {
    /// Parses a positive base-10 decimal string (e.g. `"0.92"`, `"150.25"`, `"1.0845"`)
    /// into an exact rational `FixedRate` without ever touching floating-point math.
    pub fn parse_decimal(raw: &str, source: Option<String>) -> Result<Self, CoreError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('-') {
            return Err(CoreError::InvalidExchangeRate);
        }
        let unsigned = trimmed.strip_prefix('+').unwrap_or(trimmed);
        let mut parts = unsigned.split('.');
        let whole_str = parts.next().unwrap_or("");
        let frac_str = parts.next();
        if parts.next().is_some() {
            return Err(CoreError::InvalidExchangeRate);
        }
        let frac = frac_str.unwrap_or("");
        if (whole_str.is_empty() && frac.is_empty())
            || !whole_str.bytes().all(|b| b.is_ascii_digit())
            || !frac.bytes().all(|b| b.is_ascii_digit())
            || frac.len() > 18
        {
            return Err(CoreError::InvalidExchangeRate);
        }

        let denominator = 10i128
            .checked_pow(frac.len() as u32)
            .ok_or(CoreError::ArithmeticOverflow)?;
        let whole: i128 = if whole_str.is_empty() {
            0
        } else {
            whole_str
                .parse()
                .map_err(|_| CoreError::InvalidExchangeRate)?
        };
        let frac_val: i128 = if frac.is_empty() {
            0
        } else {
            frac.parse().map_err(|_| CoreError::InvalidExchangeRate)?
        };
        let numerator = whole
            .checked_mul(denominator)
            .and_then(|v| v.checked_add(frac_val))
            .ok_or(CoreError::ArithmeticOverflow)?;
        if numerator <= 0 {
            return Err(CoreError::InvalidExchangeRate);
        }
        Ok(Self {
            numerator,
            denominator,
            source,
        })
    }
}
