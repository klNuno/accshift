//! The relative and absolute time formats, the absolute ones checked against
//! what Node's `Intl.DateTimeFormat` prints in UTC, Europe/Paris,
//! America/New_York and Asia/Kolkata, on both sides of every DST change
//! (`tests/data/platform/time_formats.json`, recorded from Node).

use accshift_app::i18n::Locale;
use accshift_app::mock::NOW;
use accshift_app::time::{
    format_absolute_date, format_absolute_date_time, format_relative_time,
    format_relative_time_compact, is_unix_seconds, named_zone, system_zone, unix_ms_to_seconds,
    Clock, TimeContext, TimeZone, UNKNOWN_KEY,
};
use serde_json::Value;
use std::time::Instant;

const MINUTE: f64 = 60.0;
const HOUR: f64 = 60.0 * MINUTE;
const DAY: f64 = 24.0 * HOUR;

fn ctx() -> TimeContext {
    TimeContext::new(
        &Clock::fixed(NOW as f64 * 1000.0),
        Locale::En,
        TimeZone::UTC,
    )
}

fn seconds_ago(seconds: f64) -> f64 {
    (ctx().now_ms / 1000.0).floor() - seconds
}

fn relative(timestamp: Option<f64>) -> String {
    format_relative_time(timestamp, &ctx(), UNKNOWN_KEY)
}

// ------------------------------------------------ relative time

#[test]
fn relative_unknown_for_null() {
    assert!(!relative(None).is_empty());
}

#[test]
fn relative_unknown_for_undefined() {
    // A missing stamp is `None`.
    assert_eq!(relative(None), "unknown");
}

#[test]
fn relative_unknown_for_zero() {
    assert_eq!(relative(Some(0.0)), relative(None));
}

#[test]
fn relative_unknown_for_negative() {
    assert_eq!(relative(Some(-1.0)), relative(None));
}

#[test]
fn relative_just_now() {
    assert!(relative(Some(seconds_ago(0.0))).contains("just now"));
}

#[test]
fn relative_minutes_ago() {
    let result = relative(Some(seconds_ago(5.0 * MINUTE)));
    assert!(
        result.contains('5') && result.contains("minute"),
        "{result}"
    );
}

#[test]
fn relative_hours_ago() {
    let result = relative(Some(seconds_ago(2.0 * HOUR)));
    assert!(result.contains('2') && result.contains("hour"), "{result}");
}

#[test]
fn relative_days_ago() {
    let result = relative(Some(seconds_ago(3.0 * DAY)));
    assert!(result.contains('3') && result.contains("day"), "{result}");
}

#[test]
fn relative_still_days_at_30() {
    let result = relative(Some(seconds_ago(30.0 * DAY)));
    assert!(result.contains("30") && result.contains("day"), "{result}");
}

#[test]
fn relative_absolute_past_30_days() {
    let result = relative(Some(seconds_ago(412.0 * DAY)));
    assert!(!result.contains("day"), "{result}");
    assert!(
        result
            .as_bytes()
            .windows(4)
            .any(|w| w.iter().all(u8::is_ascii_digit)),
        "{result}"
    );
}

// ------------------------------------------------ unit guard

#[test]
fn unit_guard_millisecond_now_is_unknown() {
    let result = relative(Some(ctx().now_ms));
    assert!(!result.contains("just now"));
    assert_eq!(result, relative(None));
}

#[test]
fn unit_guard_millisecond_year_ago_is_unknown() {
    assert_eq!(
        relative(Some(seconds_ago(365.0 * DAY) * 1000.0)),
        relative(None)
    );
}

#[test]
fn unit_guard_nan_and_infinity_are_unknown() {
    assert_eq!(relative(Some(f64::NAN)), relative(None));
    assert_eq!(relative(Some(f64::INFINITY)), relative(None));
}

#[test]
fn unit_guard_caller_unknown_wording() {
    assert_eq!(
        format_relative_time(Some(ctx().now_ms), &ctx(), "time.neverConnected"),
        "never connected"
    );
}

// ------------------------------------------------ Unix seconds

#[test]
fn is_unix_seconds_accepts_plausible() {
    assert!(is_unix_seconds(Some(1_760_000_000.0)));
}

#[test]
fn is_unix_seconds_ceiling() {
    assert!(is_unix_seconds(Some(1e11)));
    assert!(!is_unix_seconds(Some(1e11 + 1.0)));
    assert!(!is_unix_seconds(Some(1_760_000_000_000.0)));
}

#[test]
fn is_unix_seconds_rejects_bad_values() {
    assert!(!is_unix_seconds(None));
    assert!(!is_unix_seconds(Some(0.0)));
    assert!(!is_unix_seconds(Some(-1.0)));
    assert!(!is_unix_seconds(Some(f64::NAN)));
}

// ------------------------------------------------ milliseconds to seconds

#[test]
fn unix_ms_to_seconds_floors() {
    assert_eq!(
        unix_ms_to_seconds(Some(1_760_000_000_999.0)),
        Some(1_760_000_000.0)
    );
}

#[test]
fn unix_ms_to_seconds_rejects_bad_values() {
    assert_eq!(unix_ms_to_seconds(None), None);
    assert_eq!(unix_ms_to_seconds(Some(0.0)), None);
    assert_eq!(unix_ms_to_seconds(Some(-5.0)), None);
    assert_eq!(unix_ms_to_seconds(Some(f64::NAN)), None);
}

// ------------------------------------------------ absolute formatters

const OCTOBER_2025: f64 = 1_760_000_000.0;

#[test]
fn absolute_localized_day() {
    let result = format_absolute_date(Some(OCTOBER_2025), Locale::En, &TimeZone::UTC);
    assert!(
        result.contains("2025") && result.contains("Oct"),
        "{result}"
    );
}

#[test]
fn absolute_localized_day_and_time() {
    let result = format_absolute_date_time(Some(OCTOBER_2025), Locale::En, &TimeZone::UTC);
    assert!(result.contains("2025"));
    let has_time = result
        .split(|c: char| !c.is_ascii_digit() && c != ':')
        .any(|part| {
            part.split_once(':').is_some_and(|(h, m)| {
                (1..=2).contains(&h.len()) && m.len() == 2 && m.bytes().all(|b| b.is_ascii_digit())
            })
        });
    assert!(has_time, "{result}");
}

#[test]
fn absolute_follows_locale() {
    let en = format_absolute_date(Some(OCTOBER_2025), Locale::En, &TimeZone::UTC);
    let fr = format_absolute_date(Some(OCTOBER_2025), Locale::Fr, &TimeZone::UTC);
    assert!(fr.contains("2025"));
    assert_ne!(fr, en);
}

#[test]
fn absolute_empty_for_non_seconds() {
    assert_eq!(format_absolute_date(None, Locale::En, &TimeZone::UTC), "");
    assert_eq!(
        format_absolute_date(Some(0.0), Locale::En, &TimeZone::UTC),
        ""
    );
    assert_eq!(
        format_absolute_date_time(None, Locale::En, &TimeZone::UTC),
        ""
    );
    assert_eq!(
        format_absolute_date_time(Some(1_760_000_000_000.0), Locale::En, &TimeZone::UTC),
        ""
    );
}

// ------------------------------------------------ other checks

fn locale_of(code: &str) -> Locale {
    match code {
        "en" => Locale::En,
        "es" => Locale::Es,
        "fr" => Locale::Fr,
        "pt" => Locale::Pt,
        "pt-br" => Locale::PtBr,
        "ru" => Locale::Ru,
        "zh" => Locale::Zh,
        other => panic!("unknown locale {other}"),
    }
}

#[test]
fn absolute_formats_match_node_intl() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/data/platform/time_formats.json"
    );
    let fixture: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let rows = fixture["rows"].as_array().unwrap();
    let mut zone_cases = 0;
    for row in rows {
        let zone_name = row["zone"].as_str().unwrap();
        let zone = named_zone(zone_name).unwrap_or_else(|| panic!("no zone {zone_name}"));
        let locale = locale_of(row["locale"].as_str().unwrap());
        let stamp = row["stamp"].as_f64().unwrap();
        let offset = zone
            .offset_seconds(stamp as i64)
            .unwrap_or_else(|| panic!("no offset for {zone_name} at {stamp}"));
        assert_eq!(
            i64::from(offset),
            row["offset"].as_i64().unwrap() * 60,
            "offset {row}"
        );
        assert_eq!(
            format_absolute_date(Some(stamp), locale, &zone),
            row["date"].as_str().unwrap(),
            "date {row}"
        );
        assert_eq!(
            format_absolute_date_time(Some(stamp), locale, &zone),
            row["dateTime"].as_str().unwrap(),
            "dateTime {row}"
        );
        if zone_name != "UTC" {
            zone_cases += 1;
        }
    }
    // Paris and New York: 6 DST changes each (2025, 2026, 2040).
    for zone in ["Europe/Paris", "America/New_York"] {
        assert_eq!(
            fixture["changes"][zone].as_array().unwrap().len(),
            6,
            "{zone}"
        );
    }
    assert!(zone_cases > 900, "{zone_cases}");
    eprintln!("time-zones: {zone_cases} zone cases equal to Node");
}

#[test]
fn july_date_keeps_summer_time_in_january() {
    // 2025-07-09 21:30 UTC is 23:30 in Paris (UTC+2) even when "now" is a
    // January day at UTC+1: the offset is the stamp's, not today's.
    let paris = named_zone("Europe/Paris").unwrap();
    assert_eq!(
        format_absolute_date_time(Some(1_752_096_600.0), Locale::Fr, &paris),
        "9 juil. 2025, 23:30"
    );
    assert_eq!(
        format_absolute_date_time(Some(1_736_458_200.0), Locale::Fr, &paris),
        "9 janv. 2025, 22:30"
    );
}

#[test]
fn system_zone_loads() {
    let started = Instant::now();
    let zone = system_zone();
    let first = started.elapsed();
    let started = Instant::now();
    let again = system_zone();
    let cached = started.elapsed();
    assert_eq!(zone, again);
    eprintln!(
        "system zone {:?}: first load {} us, cached {} us",
        zone.name(),
        first.as_micros(),
        cached.as_micros()
    );
}

#[test]
fn utc_offset_moves_the_day() {
    // 2025-10-09 23:30 UTC is the 10th at UTC+2 and still the 9th at UTC-2.
    let stamp = 1_760_052_600.0;
    assert_eq!(
        format_absolute_date(Some(stamp), Locale::En, &TimeZone::UTC),
        "Oct 9, 2025"
    );
    assert_eq!(
        format_absolute_date(
            Some(stamp),
            Locale::En,
            &accshift_app::time::fixed_zone(120)
        ),
        "Oct 10, 2025"
    );
    assert_eq!(
        format_absolute_date(
            Some(stamp),
            Locale::En,
            &accshift_app::time::fixed_zone(-120)
        ),
        "Oct 9, 2025"
    );
}

#[test]
fn compact_wraps_the_relative_label() {
    let base = relative(Some(seconds_ago(5.0 * MINUTE)));
    let compact =
        format_relative_time_compact(Some(seconds_ago(5.0 * MINUTE)), &ctx(), UNKNOWN_KEY);
    assert!(compact.contains(&base), "{compact} / {base}");
}

#[test]
fn mock_clock_starts_at_now_and_runs() {
    let clock = Clock::mock(NOW);
    let first = clock.now_ms();
    assert!(first >= NOW as f64 * 1000.0 && first < NOW as f64 * 1000.0 + 5_000.0);
    assert!(clock.now_ms() >= first);
}

#[cfg(windows)]
mod windows_jiff_parity {
    use super::*;

    const YEARS: &[i16] = &[2022, 2023, 2024, 2025, 2026, 2027, 2030, 2040];

    fn expected_zh_datetime(at: jiff::civil::DateTime) -> String {
        format!(
            "{}\u{5e74}{}\u{6708}{}\u{65e5} {:02}:{:02}",
            at.year(),
            at.month(),
            at.day(),
            at.hour(),
            at.minute()
        )
    }

    fn assert_zone_matches_jiff(label: &str, win_zone: &TimeZone, jiff_zone: &jiff::tz::TimeZone) {
        let mut samples = Vec::new();
        for &year in YEARS {
            // Sample every month (1st and 15th) plus year boundaries.
            for month in 1..=12 {
                for day in [1, 15] {
                    let ts = jiff::civil::date(year, month, day)
                        .at(12, 0, 0, 0)
                        .to_zoned(jiff::tz::TimeZone::UTC)
                        .unwrap()
                        .timestamp()
                        .as_second();
                    samples.push(ts);
                }
            }
            let year_start = jiff::civil::date(year, 1, 1)
                .at(0, 0, 0, 0)
                .to_zoned(jiff::tz::TimeZone::UTC)
                .unwrap()
                .timestamp();
            let year_end = jiff::civil::date(year, 12, 31)
                .at(23, 59, 59, 0)
                .to_zoned(jiff::tz::TimeZone::UTC)
                .unwrap()
                .timestamp();
            samples.push(year_start.as_second());
            samples.push(year_end.as_second());

            // Walk every DST transition in `year` and test every hour within
            // +-48 hours plus the exact transition boundary (-1s, 0s, +1s).
            for transition in jiff_zone.following(year_start) {
                let ts = transition.timestamp();
                if ts > year_end {
                    break;
                }
                let center = ts.as_second();
                for delta_hours in -48..=48 {
                    samples.push(center + delta_hours * 3_600);
                }
                samples.push(center - 1);
                samples.push(center);
                samples.push(center + 1);
            }
        }

        for ts in samples {
            let jiff_ts = jiff::Timestamp::from_second(ts).unwrap();
            let expected_offset = jiff_zone.to_offset(jiff_ts).seconds();
            let actual_offset = win_zone
                .offset_seconds(ts)
                .unwrap_or_else(|| panic!("{label}: missing offset at {ts}"));
            assert_eq!(
                actual_offset, expected_offset,
                "{label}: offset mismatch at {ts} ({jiff_ts})"
            );

            let expected_wall = expected_zh_datetime(jiff_zone.to_datetime(jiff_ts));
            let actual_wall = format_absolute_date_time(Some(ts as f64), Locale::Zh, win_zone);
            assert_eq!(
                actual_wall, expected_wall,
                "{label}: wall time mismatch at {ts} ({jiff_ts})"
            );
        }
    }

    #[test]
    fn windows_system_zone_matches_jiff_across_dst_transitions() {
        let win_zone = system_zone();
        let jiff_zone = jiff::tz::TimeZone::try_system().unwrap_or(jiff::tz::TimeZone::UTC);
        assert_zone_matches_jiff("system_zone", &win_zone, &jiff_zone);
    }

    #[test]
    fn windows_key_zones_match_jiff_across_dst_transitions() {
        let cases = [
            ("Romance Standard Time", "Europe/Paris"),
            ("Eastern Standard Time", "America/New_York"),
            // Southern hemisphere DST (crosses New Year).
            ("AUS Eastern Standard Time", "Australia/Sydney"),
            ("New Zealand Standard Time", "Pacific/Auckland"),
            // Zones without DST (whole-hour and half-hour offsets).
            ("Tokyo Standard Time", "Asia/Tokyo"),
            ("India Standard Time", "Asia/Kolkata"),
            ("UTC", "UTC"),
        ];

        for (win_key, iana) in cases {
            let win_zone =
                named_zone(win_key).unwrap_or_else(|| panic!("missing Windows zone {win_key}"));
            let jiff_zone = jiff::tz::TimeZone::get(iana).unwrap();
            assert_zone_matches_jiff(win_key, &win_zone, &jiff_zone);
        }
    }
}
