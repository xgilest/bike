#![allow(clippy::unwrap_used, clippy::expect_used)]

use libro_core::{CoreError, Currency, FixedRate, Money};

#[test]
fn resolve_accepts_iso_codes_names_and_unambiguous_symbols() {
    let eur = Currency::resolve("euro").unwrap();
    assert_eq!(eur.code, "EUR");
    assert_eq!(eur.scale, 2);
    assert_eq!(Currency::resolve("€").unwrap(), eur);
    assert_eq!(Currency::resolve("eur").unwrap(), eur);

    let jpy = Currency::resolve("yen").unwrap();
    assert_eq!(jpy.code, "JPY");
    assert_eq!(jpy.scale, 0);

    let kwd = Currency::resolve("kuwaiti dinar").unwrap();
    assert_eq!(kwd.code, "KWD");
    assert_eq!(kwd.scale, 3);

    let gbp = Currency::resolve("£").unwrap();
    assert_eq!(gbp.code, "GBP");
    assert_eq!(gbp.scale, 2);
}

#[test]
fn resolve_rejects_ambiguous_symbols_with_candidates() {
    let err = Currency::resolve("$").unwrap_err();
    assert!(matches!(err, CoreError::AmbiguousCurrency { .. }));

    let err_yen_yuan = Currency::resolve("¥").unwrap_err();
    assert!(matches!(err_yen_yuan, CoreError::AmbiguousCurrency { .. }));
}

#[test]
fn custom_currency_supports_non_iso_scales() {
    let btc = Currency::custom("btc", 8, "₿").unwrap();
    assert_eq!(btc.code, "BTC");
    assert_eq!(btc.scale, 8);

    let amt = Money::from_decimal("0.01250000", &btc).unwrap();
    assert_eq!(amt.minor_units, 1_250_000);
    assert_eq!(amt.format_decimal(), "0.01250000");
}

#[test]
fn convert_to_performs_exact_cross_scale_bankers_rounding() {
    let usd = Currency::resolve("USD").unwrap();
    let jpy = Currency::resolve("JPY").unwrap();
    let kwd = Currency::resolve("KWD").unwrap();

    // 10.00 USD * 150.25 JPY/USD = 1502.5 JPY -> Half-Even rounds to 1502 JPY
    let ten_usd = Money::from_decimal("10.00", &usd).unwrap();
    let rate_usd_jpy = FixedRate {
        numerator: 15_025,
        denominator: 100,
        source: Some("ECB".into()),
    };
    let in_jpy = ten_usd.convert_to(&jpy, &rate_usd_jpy).unwrap();
    assert_eq!(in_jpy, Money::from_minor(1_502, &jpy));

    // 10.00 USD * 0.3075 KWD/USD = 3.075 KWD (exact, scale 2 -> scale 3)
    let rate_usd_kwd = FixedRate {
        numerator: 3_075,
        denominator: 10_000,
        source: Some("ECB".into()),
    };
    let in_kwd = ten_usd.convert_to(&kwd, &rate_usd_kwd).unwrap();
    assert_eq!(in_kwd, Money::from_decimal("3.075", &kwd).unwrap());
}
