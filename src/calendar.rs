//! Days since the Unix epoch to and from proleptic Gregorian dates, after Howard Hinnant's
//! `days_from_civil` and `civil_from_days`.

pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

pub fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edition::Edition;

    #[test]
    fn civil_from_days_inverts_jst_midnight() {
        for date in ["1872-11-09", "1960-01-01", "1970-01-01", "2024-02-29"] {
            let ts = Edition::Jj.time(date).unwrap();
            let (y, m, d) = civil_from_days((ts + 9 * 3600).div_euclid(86400));
            assert_eq!(format!("{y:04}-{m:02}-{d:02}"), date);
        }
    }
}
