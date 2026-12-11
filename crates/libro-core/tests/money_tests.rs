#![allow(clippy::unwrap_used, clippy::expect_used)]

use libro_core::Money;

#[test]
fn parse_decimal_handles_multiple_currencies_and_scales() {
    // 2-decimal currencies (USD, EUR)
    assert_eq!(
        Money::parse_decimal("100.50", "USD", 2).unwrap(),
        Money::new(10_050, "USD", 2)
    );
    assert_eq!(
        Money::parse_decimal("100.5", "EUR", 2).unwrap(),
        Money::new(10_050, "EUR", 2)
    );
    assert_eq!(
        Money::parse_decimal("42", "GBP", 2).unwrap(),
        Money::new(4_200, "GBP", 2)
    );
    assert_eq!(
        Money::parse_decimal("0.05", "CHF", 2).unwrap(),
        Money::new(5, "CHF", 2)
    );
    assert_eq!(
        Money::parse_decimal("-12.34", "USD", 2).unwrap(),
        Money::new(-1_234, "USD", 2)
    );

    // 0-decimal currency (JPY)
    let jpy = Money::parse_decimal("1500", "JPY", 0).unwrap();
    assert_eq!(jpy, Money::new(1_500, "JPY", 0));
    assert_eq!(jpy.format_decimal(), "1500");
    assert!(Money::parse_decimal("1500.5", "JPY", 0).is_err());

    // 3-decimal currency (KWD)
    let kwd = Money::parse_decimal("12.345", "KWD", 3).unwrap();
    assert_eq!(kwd, Money::new(12_345, "KWD", 3));
    assert_eq!(kwd.format_decimal(), "12.345");

    // Reject excess precision and malformed strings
    assert!(Money::parse_decimal("10.125", "USD", 2).is_err());
    assert!(Money::parse_decimal("10.5.0", "USD", 2).is_err());
    assert!(Money::parse_decimal("", "USD", 2).is_err());
    assert!(Money::parse_decimal("abc", "USD", 2).is_err());
}

#[test]
fn checked_arithmetic_enforces_currency_and_scale_match() {
    let usd_a = Money::new(10_000, "USD", 2);
    let usd_b = Money::new(2_550, "USD", 2);
    let eur_a = Money::new(10_000, "EUR", 2);

    assert_eq!(
        usd_a.checked_add(&usd_b).unwrap(),
        Money::new(12_550, "USD", 2)
    );
    assert_eq!(
        usd_a.checked_sub(&usd_b).unwrap(),
        Money::new(7_450, "USD", 2)
    );
    assert!(usd_a.checked_add(&eur_a).is_err());
    assert!(usd_a.checked_sub(&eur_a).is_err());
}
