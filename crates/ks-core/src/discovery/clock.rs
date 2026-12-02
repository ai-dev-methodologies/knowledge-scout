//! UTC timestamps as Unix seconds. Every discovery function takes `now` as an argument, so tests run on a fake clock.
use crate::normalize::iso_date;

/// Unix seconds, UTC.
pub type Ts = i64;
pub const HOUR: Ts = 3_600;
pub const DAY: Ts = 86_400;

/// Days since 1970-01-01 of a proleptic Gregorian date (H. Hinnant's `days_from_civil`).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn num(s: &str) -> Option<i64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// Midnight UTC of a valid `YYYY-MM-DD`.
fn date_ts(date: &str) -> Option<Ts> {
    let d = iso_date(date)?; // validates month and day, including leap years
    Some(days_from_civil(num(&d[..4])?, num(&d[5..7])?, num(&d[8..10])?) * DAY)
}

/// RFC 3339 (`2026-12-02T12:00:00Z`, fractional seconds and `±HH:MM` offsets allowed), a bare date (midnight UTC),
/// or the date forms `normalize::iso_date` reads (`Dec 2, 2026`).
pub fn parse_ts(s: &str) -> Option<Ts> {
    let s = s.trim();
    if s.is_ascii() && s.len() >= 19 && matches!(&s[10..11], "T" | "t" | " ") {
        let day = date_ts(&s[..10])?;
        let time = &s[11..];
        let (hh, mm, ss) = (num(time.get(0..2)?)?, num(time.get(3..5)?)?, num(time.get(6..8)?)?);
        if &time[2..3] != ":" || &time[5..6] != ":" || hh > 23 || mm > 59 || ss > 60 {
            return None;
        }
        let mut rest = &time[8..];
        if let Some(frac) = rest.strip_prefix('.') {
            let digits = frac.bytes().take_while(u8::is_ascii_digit).count();
            if digits == 0 {
                return None;
            }
            rest = &frac[digits..];
        }
        let offset = match rest {
            "Z" | "z" => 0,
            _ if rest.len() == 6 && matches!(&rest[..1], "+" | "-") && &rest[3..4] == ":" => {
                let (oh, om) = (num(&rest[1..3])?, num(&rest[4..6])?);
                if oh > 23 || om > 59 {
                    return None;
                }
                let o = oh * HOUR + om * 60;
                if &rest[..1] == "+" {
                    o
                } else {
                    -o
                }
            }
            _ => return None,
        };
        return Some(day + hh * HOUR + mm * 60 + ss - offset);
    }
    date_ts(s)
}

/// `YYYY-MM-DDTHH:MM:SSZ`.
pub fn format_ts(t: Ts) -> String {
    let (days, rem) = (t.div_euclid(DAY), t.rem_euclid(DAY));
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / HOUR, rem % HOUR / 60, rem % 60)
}

/// The UTC day of `t`, `YYYY-MM-DD`.
pub fn day(t: Ts) -> String {
    format_ts(t)[..10].to_string()
}

/// The current time.
pub fn system_now() -> Ts {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as Ts).unwrap_or(0)
}
