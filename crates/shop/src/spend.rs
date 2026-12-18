//! Estimated AWS spend per calendar month (UTC), for the real-Atmos cap (docs/shop-design.md
//! §4.8). Estimates come from `AtmosConfig::estimate_usd`, an upper bound; the AWS bill is
//! authoritative.

use std::collections::BTreeMap;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::config::Home;
use crate::store;

pub const FILE: &str = "aws-spend.json";

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Ledger {
    /// `YYYY-MM` → estimated USD.
    pub months: BTreeMap<String, f64>,
}

pub fn this_month() -> String {
    month_of(store::now())
}

/// (year, month, day) in UTC of a Unix time (Hinnant's civil-from-days).
pub fn civil(unix_s: u64) -> (i64, u32, u32) {
    let z = (unix_s / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    (y, m, d)
}

/// `YYYY-MM` (UTC) of a Unix time.
pub fn month_of(unix_s: u64) -> String {
    let (y, m, _) = civil(unix_s);
    format!("{y:04}-{m:02}")
}

/// `2026-12-17 21:40 UTC`.
pub fn fmt_utc(unix_s: u64) -> String {
    let (y, m, d) = civil(unix_s);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02} UTC", (unix_s % 86_400) / 3600, (unix_s % 3600) / 60)
}

/// `$0.27`, or `$0.005` below a dime (one Atmos song is about $0.03).
pub fn usd(x: f64) -> String {
    if x != 0.0 && x.abs() < 0.1 { format!("${x:.3}") } else { format!("${x:.2}") }
}

pub fn spent(home: &Home, month: &str) -> Result<f64> {
    let l: Ledger = store::load(home, FILE)?;
    Ok(l.months.get(month).copied().unwrap_or(0.0))
}

pub fn add(home: &Home, usd: f64) -> Result<()> {
    let m = this_month();
    store::update(home, FILE, |l: &mut Ledger| {
        *l.months.entry(m).or_insert(0.0) += usd;
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn months() {
        assert_eq!(month_of(0), "1970-01");
        assert_eq!(month_of(951_782_400), "2000-02"); // 2000-02-29
        assert_eq!(month_of(1_798_675_200), "2026-12"); // 2026-12-31
        assert_eq!(month_of(1_798_761_600), "2027-01"); // 2027-01-01
        assert_eq!(fmt_utc(1_798_675_200 + 3600 * 21 + 60 * 40), "2026-12-31 21:40 UTC");
        assert_eq!(fmt_utc(951_782_400), "2000-02-29 00:00 UTC");
        assert_eq!((usd(0.004862), usd(0.27), usd(5.0), usd(0.0)), ("$0.005".into(), "$0.27".into(), "$5.00".into(), "$0.00".into()));
    }
}
