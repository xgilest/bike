use crate::CoreError;
use crate::currency_data::{AMBIGUOUS_INPUTS, ISO_CURRENCIES};
use serde::{Deserialize, Serialize};
use std::fmt;

/// First-class currency value object carrying its canonical code, official decimal scale,
/// and display symbol.
///
/// Built-in ISO-4217 currencies (List One, January 1, 2026 — 178 active codes) can be resolved
/// by ISO code, human name, or unambiguous symbol via [`Currency::resolve`], while non-ISO
/// currencies (e.g. crypto or internal units) can be created via [`Currency::custom`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Currency {
    /// Canonical uppercase code (e.g. `"EUR"`, `"USD"`, `"JPY"`, `"KWD"`, `"XCG"`, `"BTC"`).
    pub code: String,
    /// Number of decimal places for minor units (e.g. `2` for EUR/USD, `0` for JPY, `3` for KWD, `4` for CLF).
    pub scale: u8,
    /// Display symbol (e.g. `"€"`, `"$"`, `"£"`, `"ZiG"`).
    #[serde(default)]
    pub symbol: String,
}

impl Currency {
    /// Resolves a currency by ISO-4217 code (`"EUR"`, `"JPY"`, `"XCG"`), human name (`"euro"`,
    /// `"yen"`, `"zimbabwe gold"`), or unambiguous symbol (`"€"`, `"£"`, `"₹"`, `"₴"`),
    /// automatically populating its official decimal scale.
    ///
    /// Rejects ambiguous symbols like `"$"` or `"¥"` with a clear list of candidates.
    pub fn resolve(input: &str) -> Result<Self, CoreError> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err(CoreError::UnknownCurrency(input.to_string()));
        }
        let lower = trimmed.to_lowercase();
        let upper = trimmed.to_uppercase();

        for (ambiguous, candidates) in AMBIGUOUS_INPUTS {
            if lower == *ambiguous {
                return Err(CoreError::AmbiguousCurrency {
                    input: trimmed.to_string(),
                    candidates: (*candidates).to_string(),
                });
            }
        }

        for entry in ISO_CURRENCIES {
            if entry.code == upper || entry.aliases.iter().any(|a| *a == lower) {
                return Ok(Self {
                    code: entry.code.to_string(),
                    scale: entry.scale,
                    symbol: entry.symbol.to_string(),
                });
            }
        }

        Err(CoreError::UnknownCurrency(trimmed.to_string()))
    }

    /// Returns all built-in ISO-4217 currencies (List One, January 1, 2026).
    pub fn all_iso() -> Vec<Self> {
        ISO_CURRENCIES
            .iter()
            .map(|e| Self {
                code: e.code.to_string(),
                scale: e.scale,
                symbol: e.symbol.to_string(),
            })
            .collect()
    }

    /// Creates a custom (non-ISO) currency with explicit code, scale (0..=18), and display symbol.
    /// Useful for cryptocurrencies, tokens, or internal accounting units.
    pub fn custom(
        code: impl Into<String>,
        scale: u8,
        symbol: impl Into<String>,
    ) -> Result<Self, CoreError> {
        let code = code.into().trim().to_uppercase();
        if code.is_empty() || code.len() > 12 || !code.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Err(CoreError::InvalidCurrency(code));
        }
        if scale > 18 {
            return Err(CoreError::InvalidDecimalAmount {
                input: format!("scale={scale}"),
                reason: "currency scale cannot exceed 18 decimal places".into(),
            });
        }
        Ok(Self {
            code,
            scale,
            symbol: symbol.into(),
        })
    }
}

impl fmt::Display for Currency {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.code)
    }
}
