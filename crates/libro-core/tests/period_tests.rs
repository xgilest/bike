#![allow(clippy::unwrap_used, clippy::expect_used)]

use chrono::NaiveDate;
use libro_core::{FiscalCalendar, FiscalPeriod, PeriodGranularity, PeriodKind};

#[test]
fn non_calendar_fiscal_year_maps_dates_accurately() {
    // UK / Japan / India style April–March fiscal year
    let cal_monthly = FiscalCalendar::new(4, PeriodGranularity::Monthly, 1).unwrap();
    let apr = NaiveDate::from_ymd_opt(2026, 4, 1).unwrap();
    let feb_next = NaiveDate::from_ymd_opt(2027, 2, 15).unwrap();
    let mar_next = NaiveDate::from_ymd_opt(2027, 3, 31).unwrap();

    assert_eq!(
        cal_monthly.period_for_date(apr),
        FiscalPeriod::month(2026, 1).unwrap()
    );
    assert_eq!(
        cal_monthly.period_for_date(feb_next),
        FiscalPeriod::month(2026, 11).unwrap()
    );
    assert_eq!(
        cal_monthly.period_for_date(mar_next),
        FiscalPeriod::month(2026, 12).unwrap()
    );

    // Quarterly granularity
    let cal_quarterly = FiscalCalendar::new(4, PeriodGranularity::Quarterly, 2).unwrap();
    assert_eq!(
        cal_quarterly.period_for_date(apr),
        FiscalPeriod::quarter(2026, 1).unwrap()
    );
    assert_eq!(
        cal_quarterly.period_for_date(feb_next),
        FiscalPeriod::quarter(2026, 4).unwrap()
    );
}

#[test]
fn fiscal_period_parses_opening_monthly_quarterly_and_adjustments() {
    assert_eq!(
        FiscalPeriod::parse("2026-00").unwrap(),
        FiscalPeriod {
            fiscal_year: 2026,
            kind: PeriodKind::Opening
        }
    );
    assert_eq!(
        FiscalPeriod::parse("2026-03").unwrap(),
        FiscalPeriod::month(2026, 3).unwrap()
    );
    assert_eq!(
        FiscalPeriod::parse("2026-Q2").unwrap(),
        FiscalPeriod::quarter(2026, 2).unwrap()
    );
    assert_eq!(
        FiscalPeriod::parse("2026-13").unwrap(),
        FiscalPeriod::adjustment(2026, 13).unwrap()
    );
    assert!(FiscalPeriod::parse("2026-17").is_err());
    assert!(FiscalPeriod::parse("2026-Q5").is_err());
}
