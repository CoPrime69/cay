//! The relaunch loop guard and the dump names: pure functions of the time.

/// At most this many relaunches within [`WINDOW_MS`]; the next crash stays down.
pub(super) const MAX: usize = 3;
pub(super) const WINDOW_MS: u64 = 10 * 60 * 1000;

/// The relaunch times to record for a relaunch at `now` (Unix milliseconds): the times in `prev`
/// less than the window before `now`, then `now`. `None` when [`MAX`] of them are already that
/// recent. A time after `now` (the clock went back) counts as recent.
pub(super) fn admit(prev: &[u64], now: u64) -> Option<Vec<u64>> {
    let mut recent: Vec<u64> = prev
        .iter()
        .copied()
        .filter(|&t| now.saturating_sub(t) < WINDOW_MS)
        .collect();
    if recent.len() >= MAX {
        return None;
    }
    recent.push(now);
    Some(recent)
}

/// The times in a record [`format`] wrote. Anything else reads as no relaunches, so a damaged
/// file cannot keep Cay down for good; the next relaunch rewrites it whole.
pub(super) fn parse(text: &str) -> Vec<u64> {
    let list = text
        .split_once("\"relaunches\"")
        .and_then(|(_, rest)| rest.trim_start().strip_prefix(':'))
        .and_then(|rest| rest.trim_start().strip_prefix('['))
        .and_then(|rest| rest.split_once(']'))
        .map_or("", |(list, _)| list);
    list.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::parse)
        .collect::<Result<_, _>>()
        .unwrap_or_default()
}

pub(super) fn format(times: &[u64]) -> String {
    let list: Vec<String> = times.iter().map(u64::to_string).collect();
    format!("{{\"relaunches\":[{}]}}\n", list.join(","))
}

/// `t` (Unix milliseconds) as a fixed-width UTC name, `YYYYMMDDTHHMMSS.mmmZ`, so names sort in
/// time order.
pub(super) fn stamp(t: u64) -> String {
    let (days, ms) = (t / 86_400_000, t % 86_400_000);
    let (y, m, d) = civil(days);
    let s = ms / 1000;
    format!(
        "{y:04}{m:02}{d:02}T{:02}{:02}{:02}.{:03}Z",
        s / 3600,
        s / 60 % 60,
        s % 60,
        ms % 1000
    )
}

/// The proleptic Gregorian date `days` after 1970-01-01 (H. Hinnant's `civil_from_days`).
fn civil(days: u64) -> (u64, u64, u64) {
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + u64::from(m <= 2);
    (y, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: u64 = 1_767_323_045_678;
    const MIN: u64 = 60_000;

    #[test]
    fn three_relaunches_within_ten_minutes_are_admitted_and_the_fourth_is_not() {
        let mut record = Vec::new();
        for i in 0..3 {
            record = admit(&record, T + i * MIN).expect("admitted");
        }
        assert_eq!(record, [T, T + MIN, T + 2 * MIN]);
        assert_eq!(admit(&record, T + 9 * MIN), None);
    }

    #[test]
    fn a_relaunch_ten_minutes_old_no_longer_counts() {
        let record = [T, T + MIN, T + 2 * MIN];
        assert_eq!(admit(&record, T + WINDOW_MS - 1), None);
        assert_eq!(
            admit(&record, T + WINDOW_MS),
            Some(vec![T + MIN, T + 2 * MIN, T + WINDOW_MS])
        );
    }

    #[test]
    fn times_after_now_count_as_recent() {
        assert_eq!(admit(&[T + MIN, T + 2 * MIN, T + 3 * MIN], T), None);
    }

    #[test]
    fn a_record_reads_back() {
        let times = [T, T + 1, u64::MAX];
        assert_eq!(parse(&format(&times)), times);
        assert_eq!(format(&[]), "{\"relaunches\":[]}\n");
        assert_eq!(parse(&format(&[])), Vec::<u64>::new());
        assert_eq!(parse(" { \"relaunches\" : [ 1 , 2 ] } "), [1, 2]);
    }

    #[test]
    fn a_damaged_record_reads_as_empty() {
        for bad in [
            "",
            "{",
            "{\"relaunches\":[1,x]}",
            "{\"relaunches\":[1,2",
            "[1,2,3]",
        ] {
            assert_eq!(parse(bad), Vec::<u64>::new(), "{bad:?}");
        }
    }

    #[test]
    fn stamps_are_utc_and_fixed_width() {
        assert_eq!(stamp(0), "19700101T000000.000Z");
        assert_eq!(stamp(T), "20260102T030405.678Z");
        // 2024-02-29T23:59:59.999Z, a leap day.
        assert_eq!(stamp(1_709_251_199_999), "20240229T235959.999Z");
        assert_eq!(stamp(951_782_400_000), "20000229T000000.000Z");
    }
}
