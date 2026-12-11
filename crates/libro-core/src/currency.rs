use crate::CoreError;
use serde::{Deserialize, Serialize};
use std::fmt;

/// First-class currency value object carrying its canonical code, official decimal scale,
/// and display symbol.
///
/// Built-in ISO-4217 currencies can be resolved by code, human name, or unambiguous symbol
/// via [`Currency::resolve`], while non-ISO currencies (e.g. crypto or internal units) can
/// be created via [`Currency::custom`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Currency {
    /// Canonical uppercase code (e.g. `"EUR"`, `"USD"`, `"JPY"`, `"KWD"`, `"BTC"`).
    pub code: String,
    /// Number of decimal places for minor units (e.g. `2` for EUR/USD, `0` for JPY, `3` for KWD).
    pub scale: u8,
    /// Display symbol (e.g. `"€"`, `"$"`, `"£"`).
    #[serde(default)]
    pub symbol: String,
}

struct IsoCurrencyEntry {
    code: &'static str,
    scale: u8,
    symbol: &'static str,
    aliases: &'static [&'static str],
}

/// Compact, data-driven ISO-4217 registry covering major currencies across scales 0, 2, and 3.
const ISO_CURRENCIES: &[IsoCurrencyEntry] = &[
    // Scale 2 (most world currencies)
    IsoCurrencyEntry {
        code: "EUR",
        scale: 2,
        symbol: "€",
        aliases: &["€", "euro", "euros"],
    },
    IsoCurrencyEntry {
        code: "USD",
        scale: 2,
        symbol: "$",
        aliases: &["us dollar", "us dollars", "usd$", "us$"],
    },
    IsoCurrencyEntry {
        code: "GBP",
        scale: 2,
        symbol: "£",
        aliases: &["£", "pound", "pounds", "sterling", "british pound"],
    },
    IsoCurrencyEntry {
        code: "CHF",
        scale: 2,
        symbol: "CHF",
        aliases: &["swiss franc", "swiss francs", "franc"],
    },
    IsoCurrencyEntry {
        code: "CAD",
        scale: 2,
        symbol: "CA$",
        aliases: &["ca$", "cad$", "canadian dollar", "canadian dollars"],
    },
    IsoCurrencyEntry {
        code: "AUD",
        scale: 2,
        symbol: "A$",
        aliases: &["a$", "aud$", "australian dollar", "australian dollars"],
    },
    IsoCurrencyEntry {
        code: "NZD",
        scale: 2,
        symbol: "NZ$",
        aliases: &["nz$", "new zealand dollar"],
    },
    IsoCurrencyEntry {
        code: "MXN",
        scale: 2,
        symbol: "MX$",
        aliases: &["mx$", "mexican peso", "mexican pesos"],
    },
    IsoCurrencyEntry {
        code: "BRL",
        scale: 2,
        symbol: "R$",
        aliases: &["r$", "real", "brazilian real"],
    },
    IsoCurrencyEntry {
        code: "ARS",
        scale: 2,
        symbol: "AR$",
        aliases: &["ar$", "argentine peso"],
    },
    IsoCurrencyEntry {
        code: "COP",
        scale: 2,
        symbol: "CO$",
        aliases: &["co$", "colombian peso"],
    },
    IsoCurrencyEntry {
        code: "PEN",
        scale: 2,
        symbol: "S/",
        aliases: &["s/", "sol", "peruvian sol"],
    },
    IsoCurrencyEntry {
        code: "SEK",
        scale: 2,
        symbol: "kr",
        aliases: &["swedish krona"],
    },
    IsoCurrencyEntry {
        code: "NOK",
        scale: 2,
        symbol: "kr",
        aliases: &["norwegian krone"],
    },
    IsoCurrencyEntry {
        code: "DKK",
        scale: 2,
        symbol: "kr",
        aliases: &["danish krone"],
    },
    IsoCurrencyEntry {
        code: "PLN",
        scale: 2,
        symbol: "zł",
        aliases: &["zł", "zloty", "polish zloty"],
    },
    IsoCurrencyEntry {
        code: "CZK",
        scale: 2,
        symbol: "Kč",
        aliases: &["kč", "czech koruna"],
    },
    IsoCurrencyEntry {
        code: "HUF",
        scale: 2,
        symbol: "Ft",
        aliases: &["forint", "hungarian forint"],
    },
    IsoCurrencyEntry {
        code: "RON",
        scale: 2,
        symbol: "lei",
        aliases: &["romanian leu"],
    },
    IsoCurrencyEntry {
        code: "CNY",
        scale: 2,
        symbol: "CN¥",
        aliases: &["cn¥", "yuan", "renminbi", "rmb"],
    },
    IsoCurrencyEntry {
        code: "HKD",
        scale: 2,
        symbol: "HK$",
        aliases: &["hk$", "hong kong dollar"],
    },
    IsoCurrencyEntry {
        code: "SGD",
        scale: 2,
        symbol: "S$",
        aliases: &["s$", "singapore dollar"],
    },
    IsoCurrencyEntry {
        code: "INR",
        scale: 2,
        symbol: "₹",
        aliases: &["₹", "rupee", "rupees", "indian rupee"],
    },
    IsoCurrencyEntry {
        code: "ZAR",
        scale: 2,
        symbol: "R",
        aliases: &["rand", "south african rand"],
    },
    IsoCurrencyEntry {
        code: "TRY",
        scale: 2,
        symbol: "₺",
        aliases: &["₺", "turkish lira"],
    },
    IsoCurrencyEntry {
        code: "ILS",
        scale: 2,
        symbol: "₪",
        aliases: &["₪", "shekel", "israeli shekel"],
    },
    IsoCurrencyEntry {
        code: "AED",
        scale: 2,
        symbol: "AED",
        aliases: &["uae dirham", "dirham"],
    },
    IsoCurrencyEntry {
        code: "SAR",
        scale: 2,
        symbol: "SAR",
        aliases: &["saudi riyal"],
    },
    IsoCurrencyEntry {
        code: "THB",
        scale: 2,
        symbol: "฿",
        aliases: &["฿", "baht", "thai baht"],
    },
    IsoCurrencyEntry {
        code: "MYR",
        scale: 2,
        symbol: "RM",
        aliases: &["ringgit", "malaysian ringgit"],
    },
    IsoCurrencyEntry {
        code: "IDR",
        scale: 2,
        symbol: "Rp",
        aliases: &["rupiah", "indonesian rupiah"],
    },
    IsoCurrencyEntry {
        code: "PHP",
        scale: 2,
        symbol: "₱",
        aliases: &["₱", "philippine peso"],
    },
    IsoCurrencyEntry {
        code: "TWD",
        scale: 2,
        symbol: "NT$",
        aliases: &["nt$", "new taiwan dollar"],
    },
    // Scale 0 (zero-decimal currencies)
    IsoCurrencyEntry {
        code: "JPY",
        scale: 0,
        symbol: "¥",
        aliases: &["yen", "japanese yen"],
    },
    IsoCurrencyEntry {
        code: "KRW",
        scale: 0,
        symbol: "₩",
        aliases: &["₩", "won", "south korean won"],
    },
    IsoCurrencyEntry {
        code: "CLP",
        scale: 0,
        symbol: "CL$",
        aliases: &["cl$", "chilean peso"],
    },
    IsoCurrencyEntry {
        code: "VND",
        scale: 0,
        symbol: "₫",
        aliases: &["₫", "dong", "vietnamese dong"],
    },
    IsoCurrencyEntry {
        code: "ISK",
        scale: 0,
        symbol: "kr",
        aliases: &["icelandic krona"],
    },
    // Scale 3 (three-decimal currencies)
    IsoCurrencyEntry {
        code: "KWD",
        scale: 3,
        symbol: "KD",
        aliases: &["kuwaiti dinar"],
    },
    IsoCurrencyEntry {
        code: "BHD",
        scale: 3,
        symbol: "BD",
        aliases: &["bahraini dinar"],
    },
    IsoCurrencyEntry {
        code: "OMR",
        scale: 3,
        symbol: "OMR",
        aliases: &["omani rial"],
    },
    IsoCurrencyEntry {
        code: "JOD",
        scale: 3,
        symbol: "JD",
        aliases: &["jordanian dinar"],
    },
    IsoCurrencyEntry {
        code: "TND",
        scale: 3,
        symbol: "DT",
        aliases: &["tunisian dinar"],
    },
];

/// Ambiguous symbols or names that must never be silently guessed in an accounting System of Record.
const AMBIGUOUS_INPUTS: &[(&str, &str)] = &[
    ("$", "USD, CAD, AUD, NZD, MXN, HKD, SGD"),
    ("dollar", "USD, CAD, AUD, NZD, HKD, SGD"),
    ("dollars", "USD, CAD, AUD, NZD, HKD, SGD"),
    ("¥", "JPY (yen), CNY (yuan)"),
    ("peso", "MXN, ARS, COP, CLP, PHP"),
    ("pesos", "MXN, ARS, COP, CLP, PHP"),
    ("kr", "SEK, NOK, DKK, ISK"),
];

impl Currency {
    /// Resolves a currency by ISO-4217 code (`"EUR"`, `"JPY"`), human name (`"euro"`, `"yen"`),
    /// or unambiguous symbol (`"€"`, `"£"`, `"₹"`), automatically populating its official scale.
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
