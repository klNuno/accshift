//! Timestamps the UI shows.
//!
//! Every account carries Unix SECONDS ([`unix_ms_to_seconds`] converts the
//! millisecond stamps most backends write). Formatting reads "now" from an
//! injected [`Clock`] instead of the system time, so the parity bench can pin
//! it on the mock's `NOW`.
//!
//! The absolute formats reproduce what `Intl.DateTimeFormat` prints for the
//! seven shipped locales with `{ year: "numeric", month: "short", day:
//! "numeric" }` (plus `hour`/`minute: "2-digit"`), checked against Node's ICU
//! by `tests/platform_time.rs`. `Intl` renders in the machine's time zone with
//! its DST rules; so does this module, through a [`TimeZone`] the caller passes:
//! [`system_zone`] in the app (Windows dynamic time zones on Windows, jiff and
//! `/usr/share/zoneinfo` on Linux and macOS), a named or fixed zone in tests.

use crate::i18n::{self, Locale, DEFAULT_LOCALE};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

#[cfg(not(windows))]
mod tz_impl {
    use super::Civil;
    use jiff::tz::Offset;
    use jiff::Timestamp;

    /// A time zone with its DST rules (or a fixed UTC offset).
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct TimeZone(jiff::tz::TimeZone);

    impl TimeZone {
        pub const UTC: Self = Self(jiff::tz::TimeZone::UTC);

        /// The zone's identifier when it has one (IANA name on Unix).
        pub fn name(&self) -> Option<&str> {
            self.0.iana_name()
        }

        /// Seconds east of UTC at `timestamp_s`, `None` outside jiff's range.
        pub fn offset_seconds(&self, timestamp_s: i64) -> Option<i32> {
            let ts = Timestamp::from_second(timestamp_s).ok()?;
            Some(self.0.to_offset(ts).seconds())
        }

        pub(super) fn to_civil(&self, timestamp_s: i64) -> Option<Civil> {
            let at = self
                .0
                .to_datetime(Timestamp::from_second(timestamp_s).ok()?);
            Some(Civil {
                year: i64::from(at.year()),
                month: at.month() as u32,
                day: at.day() as u32,
                hour: at.hour() as u32,
                minute: at.minute() as u32,
            })
        }
    }

    /// The machine's time zone, DST rules included. UTC when the system zone
    /// cannot be read. Reads `TZ` first when it is set.
    pub fn system_zone() -> TimeZone {
        TimeZone(jiff::tz::TimeZone::try_system().unwrap_or(jiff::tz::TimeZone::UTC))
    }

    /// A zone by name (`Europe/Paris`), from `/usr/share/zoneinfo`.
    pub fn named_zone(name: &str) -> Option<TimeZone> {
        jiff::tz::TimeZone::get(name).ok().map(TimeZone)
    }

    /// A zone that is always `utc_offset_minutes` ahead of UTC (UTC+2 is 120).
    pub fn fixed_zone(utc_offset_minutes: i32) -> TimeZone {
        TimeZone(
            Offset::from_seconds(utc_offset_minutes.saturating_mul(60))
                .map_or(jiff::tz::TimeZone::UTC, jiff::tz::TimeZone::fixed),
        )
    }
}

#[cfg(windows)]
mod tz_impl {
    use super::Civil;
    use std::ffi::OsStr;
    use std::fmt;
    use std::ptr::null_mut;
    use std::sync::{Arc, OnceLock};
    use windows_sys::Win32::Foundation::{
        FreeLibrary, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS, SYSTEMTIME,
    };
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
    };
    use windows_sys::Win32::System::Time::{
        EnumDynamicTimeZoneInformation, GetDynamicTimeZoneInformation,
        SystemTimeToTzSpecificLocalTimeEx, DYNAMIC_TIME_ZONE_INFORMATION, TIME_ZONE_ID_INVALID,
    };

    // Same range jiff's `Offset::from_seconds` accepts (-25:59:59..=+25:59:59).
    const MAX_FIXED_OFFSET_SECONDS: i32 = 93_599;

    /// A time zone with its DST rules (or a fixed UTC offset).
    #[derive(Clone, PartialEq, Eq)]
    pub struct TimeZone(WinZone);

    #[derive(Clone, PartialEq, Eq)]
    enum WinZone {
        Fixed(i32),
        Dynamic(Arc<DynamicZone>),
    }

    struct DynamicZone {
        info: DYNAMIC_TIME_ZONE_INFORMATION,
        key_name: String,
    }

    impl DynamicZone {
        fn new(info: DYNAMIC_TIME_ZONE_INFORMATION) -> Self {
            let key_name = wide_to_string(&info.TimeZoneKeyName);
            Self { info, key_name }
        }
    }

    impl PartialEq for DynamicZone {
        fn eq(&self, other: &Self) -> bool {
            self.info.Bias == other.info.Bias
                && self.info.StandardBias == other.info.StandardBias
                && self.info.DaylightBias == other.info.DaylightBias
                && systemtime_eq(&self.info.StandardDate, &other.info.StandardDate)
                && systemtime_eq(&self.info.DaylightDate, &other.info.DaylightDate)
                && self.info.TimeZoneKeyName == other.info.TimeZoneKeyName
                && self.info.DynamicDaylightTimeDisabled == other.info.DynamicDaylightTimeDisabled
        }
    }

    impl Eq for DynamicZone {}

    impl fmt::Debug for TimeZone {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            match &self.0 {
                WinZone::Fixed(0) => f.write_str("TimeZone(UTC)"),
                WinZone::Fixed(secs) => write!(f, "TimeZone(Fixed({secs}s))"),
                WinZone::Dynamic(zone) => write!(f, "TimeZone(Dynamic({:?}))", zone.key_name),
            }
        }
    }

    impl TimeZone {
        pub const UTC: Self = Self(WinZone::Fixed(0));

        /// The zone's identifier when it has one (Windows key name, or `"UTC"`).
        pub fn name(&self) -> Option<&str> {
            match &self.0 {
                WinZone::Fixed(0) => Some("UTC"),
                WinZone::Fixed(_) => None,
                WinZone::Dynamic(zone) => {
                    (!zone.key_name.is_empty()).then_some(zone.key_name.as_str())
                }
            }
        }

        /// Seconds east of UTC at `timestamp_s`, `None` outside the supported range.
        pub fn offset_seconds(&self, timestamp_s: i64) -> Option<i32> {
            match &self.0 {
                WinZone::Fixed(offset_s) => Some(*offset_s),
                WinZone::Dynamic(zone) => {
                    let local = to_local_systemtime(&zone.info, timestamp_s)?;
                    let local_as_utc = unix_from_civil(
                        i64::from(local.wYear),
                        u32::from(local.wMonth),
                        u32::from(local.wDay),
                        u32::from(local.wHour),
                        u32::from(local.wMinute),
                        u32::from(local.wSecond),
                    );
                    i32::try_from(local_as_utc.checked_sub(timestamp_s)?).ok()
                }
            }
        }

        pub(super) fn to_civil(&self, timestamp_s: i64) -> Option<Civil> {
            match &self.0 {
                WinZone::Fixed(offset_s) => {
                    let local_s = timestamp_s.checked_add(i64::from(*offset_s))?;
                    let (year, month, day, hour, minute, _, _) = civil_from_unix(local_s);
                    if !(-9999..=9999).contains(&year) {
                        return None;
                    }
                    Some(Civil {
                        year,
                        month,
                        day,
                        hour,
                        minute,
                    })
                }
                WinZone::Dynamic(zone) => {
                    let local = to_local_systemtime(&zone.info, timestamp_s)?;
                    Some(Civil {
                        year: i64::from(local.wYear),
                        month: u32::from(local.wMonth),
                        day: u32::from(local.wDay),
                        hour: u32::from(local.wHour),
                        minute: u32::from(local.wMinute),
                    })
                }
            }
        }
    }

    /// The machine's time zone, DST rules included. UTC when the system zone
    /// cannot be read. Reads `TZ` first when it is set.
    pub fn system_zone() -> TimeZone {
        system_zone_from_tz(std::env::var_os("TZ").as_deref())
    }

    fn system_zone_from_tz(tz_env: Option<&OsStr>) -> TimeZone {
        if let Some(raw) = tz_env {
            if raw.is_empty() {
                return TimeZone::UTC;
            }
            let Some(text) = raw.to_str() else {
                return TimeZone::UTC;
            };
            let trimmed = text.strip_prefix(':').unwrap_or(text);
            return named_zone(trimmed).unwrap_or(TimeZone::UTC);
        }

        let mut info = DYNAMIC_TIME_ZONE_INFORMATION::default();
        // SAFETY: `info` is a writable out-struct of the expected layout.
        let id = unsafe { GetDynamicTimeZoneInformation(&mut info) };
        if id == TIME_ZONE_ID_INVALID {
            return TimeZone::UTC;
        }
        TimeZone(WinZone::Dynamic(Arc::new(DynamicZone::new(info))))
    }

    /// A zone by Windows key name (`Romance Standard Time`) or IANA name
    /// (`Europe/Paris`, mapped via System32's `icu.dll`).
    pub fn named_zone(name: &str) -> Option<TimeZone> {
        if is_utc_alias(name) {
            return Some(TimeZone::UTC);
        }
        if let Some(zone) = lookup_windows_key(name) {
            return Some(TimeZone(WinZone::Dynamic(Arc::new(zone))));
        }
        let win_key = iana_to_windows_key(name)?;
        if is_utc_alias(&win_key) {
            return Some(TimeZone::UTC);
        }
        lookup_windows_key(&win_key).map(|zone| TimeZone(WinZone::Dynamic(Arc::new(zone))))
    }

    /// A zone that is always `utc_offset_minutes` ahead of UTC (UTC+2 is 120).
    pub fn fixed_zone(utc_offset_minutes: i32) -> TimeZone {
        let seconds = utc_offset_minutes.saturating_mul(60);
        if seconds.abs() <= MAX_FIXED_OFFSET_SECONDS {
            TimeZone(WinZone::Fixed(seconds))
        } else {
            TimeZone::UTC
        }
    }

    fn is_utc_alias(name: &str) -> bool {
        name.eq_ignore_ascii_case("UTC")
            || name.eq_ignore_ascii_case("Etc/UTC")
            || name.eq_ignore_ascii_case("GMT")
            || name.eq_ignore_ascii_case("Etc/GMT")
            || name.eq_ignore_ascii_case("Z")
    }

    fn lookup_windows_key(key: &str) -> Option<DynamicZone> {
        let mut index = 0u32;
        loop {
            let mut info = DYNAMIC_TIME_ZONE_INFORMATION::default();
            // SAFETY: `info` is a writable out-struct of the expected layout.
            let status = unsafe { EnumDynamicTimeZoneInformation(index, &mut info) };
            match status {
                ERROR_SUCCESS => {
                    let zone = DynamicZone::new(info);
                    if zone.key_name.eq_ignore_ascii_case(key) {
                        return Some(zone);
                    }
                    index = index.checked_add(1)?;
                }
                ERROR_NO_MORE_ITEMS => return None,
                _ => return None,
            }
        }
    }

    // `icu.h` declares `ucal_getWindowsTimeZoneID` with `U_CAPI` (`extern "C"`).
    type UcalGetWindowsTimeZoneIdFn =
        unsafe extern "C" fn(*const u16, i32, *mut u16, i32, *mut i32) -> i32;

    static ICU_MAP_FN: OnceLock<Option<UcalGetWindowsTimeZoneIdFn>> = OnceLock::new();

    fn load_icu_mapper() -> Option<UcalGetWindowsTimeZoneIdFn> {
        // Windows 10 1903+ and Windows 11 ship `icu.dll`; earlier Win10 builds shipped `icuin.dll`.
        for dll in [windows_sys::w!("icu.dll"), windows_sys::w!("icuin.dll")] {
            // SAFETY: `dll` is a static NUL-terminated wide string; search is restricted to System32.
            let module = unsafe { LoadLibraryExW(dll, null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
            if module.is_null() {
                continue;
            }
            // SAFETY: `module` is valid and symbol name is NUL-terminated ASCII.
            if let Some(symbol) =
                unsafe { GetProcAddress(module, c"ucal_getWindowsTimeZoneID".as_ptr().cast()) }
            {
                // SAFETY: Signature matches `ucal_getWindowsTimeZoneID` in `icu.h`.
                let func: UcalGetWindowsTimeZoneIdFn = unsafe { std::mem::transmute_copy(&symbol) };
                return Some(func);
            }
            // SAFETY: `module` came from `LoadLibraryExW` and no symbol is retained.
            unsafe { FreeLibrary(module) };
        }
        None
    }

    fn iana_to_windows_key(iana: &str) -> Option<String> {
        let func = (*ICU_MAP_FN.get_or_init(load_icu_mapper))?;
        let input: Vec<u16> = iana.encode_utf16().collect();
        let input_len = i32::try_from(input.len()).ok()?;
        let mut output = [0u16; 128];
        let mut status: i32 = 0;
        // SAFETY: `input` has `input_len` elements, `output` has 128 writable elements, `status` is writable.
        let written = unsafe {
            func(
                input.as_ptr(),
                input_len,
                output.as_mut_ptr(),
                output.len() as i32,
                &mut status,
            )
        };
        // ICU treats `status <= 0` as success (`U_ZERO_ERROR` or a non-fatal warning).
        if status > 0 || written <= 0 || (written as usize) > output.len() {
            return None;
        }
        String::from_utf16(&output[..written as usize]).ok()
    }

    fn to_local_systemtime(
        info: &DYNAMIC_TIME_ZONE_INFORMATION,
        timestamp_s: i64,
    ) -> Option<SYSTEMTIME> {
        let (year, month, day, hour, minute, second, dow) = civil_from_unix(timestamp_s);
        // Windows `SYSTEMTIME` is defined for years 1601 through 30827.
        if !(1601..=30827).contains(&year) {
            return None;
        }
        let utc = SYSTEMTIME {
            wYear: year as u16,
            wMonth: month as u16,
            wDayOfWeek: dow as u16,
            wDay: day as u16,
            wHour: hour as u16,
            wMinute: minute as u16,
            wSecond: second as u16,
            wMilliseconds: 0,
        };
        let mut local = SYSTEMTIME::default();
        // SAFETY: `info`, `utc` and `local` point to valid initialized structs.
        if unsafe { SystemTimeToTzSpecificLocalTimeEx(info, &utc, &mut local) } == 0 {
            return None;
        }
        Some(local)
    }

    fn systemtime_eq(a: &SYSTEMTIME, b: &SYSTEMTIME) -> bool {
        a.wYear == b.wYear
            && a.wMonth == b.wMonth
            && a.wDayOfWeek == b.wDayOfWeek
            && a.wDay == b.wDay
            && a.wHour == b.wHour
            && a.wMinute == b.wMinute
            && a.wSecond == b.wSecond
            && a.wMilliseconds == b.wMilliseconds
    }

    fn wide_to_string(buf: &[u16]) -> String {
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..end])
    }

    /// Convert Unix seconds to proleptic Gregorian `(year, month, day, hour, minute, second, dow)`
    /// with `dow` in `0..=6` (0 = Sunday) using Howard Hinnant's civil-from-days algorithm.
    fn civil_from_unix(unix_s: i64) -> (i64, u32, u32, u32, u32, u32, u32) {
        let days = unix_s.div_euclid(86_400);
        let secs = unix_s.rem_euclid(86_400) as u32;
        let hour = secs / 3_600;
        let minute = (secs % 3_600) / 60;
        let second = secs % 60;
        // 1970-01-01 was Thursday (4).
        let dow = (days + 4).rem_euclid(7) as u32;

        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = (z - era * 146_097) as u64;
        let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
        let y = yoe as i64 + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
        let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
        let year = y + i64::from(month <= 2);
        (year, month, day, hour, minute, second, dow)
    }

    /// Inverse of [`civil_from_unix`] using Howard Hinnant's days-from-civil algorithm.
    fn unix_from_civil(
        year: i64,
        month: u32,
        day: u32,
        hour: u32,
        minute: u32,
        second: u32,
    ) -> i64 {
        let y = year - i64::from(month <= 2);
        let era = y.div_euclid(400);
        let yoe = (y - era * 400) as u64;
        let mp = u64::from(if month > 2 { month - 3 } else { month + 9 });
        let doy = (153 * mp + 2) / 5 + u64::from(day) - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        let days = era * 146_097 + doe as i64 - 719_468;
        days * 86_400 + i64::from(hour) * 3_600 + i64::from(minute) * 60 + i64::from(second)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn civil_unix_roundtrip() {
            for ts in [
                -62_135_596_800, // 0001-01-01
                0,               // 1970-01-01
                1_709_164_800,   // 2024-02-29 (leap day)
                1_760_000_000,   // 2025-10-09
                2_234_649_599,   // 2040-10-27
            ] {
                let (y, m, d, h, min, s, _) = civil_from_unix(ts);
                assert_eq!(unix_from_civil(y, m, d, h, min, s), ts);
            }
        }

        #[test]
        fn tz_env_takes_precedence_like_jiff() {
            assert_eq!(system_zone_from_tz(Some(OsStr::new(""))), TimeZone::UTC);
            assert_eq!(
                system_zone_from_tz(Some(OsStr::new("invalid/zone"))),
                TimeZone::UTC
            );
            let paris = named_zone("Europe/Paris").expect("Europe/Paris");
            assert_eq!(system_zone_from_tz(Some(OsStr::new("Europe/Paris"))), paris);
            assert_eq!(
                system_zone_from_tz(Some(OsStr::new(":Europe/Paris"))),
                paris
            );
            assert_eq!(
                system_zone_from_tz(Some(OsStr::new("Romance Standard Time"))),
                paris
            );
        }
    }
}

pub use tz_impl::{fixed_zone, named_zone, system_zone, TimeZone};

/// Ceiling for a plausible Unix *seconds* timestamp: 1e11 seconds lands
/// thousands of years from now, while a millisecond timestamp of today is
/// around 1.7e12. A larger value is milliseconds handed to a seconds API and
/// renders as "unknown", so a unit regression stays visible.
pub const MAX_UNIX_SECONDS: f64 = 1e11;

/// Past this age the relative wording stops carrying information, so the
/// absolute date is shown instead.
pub const ABSOLUTE_AFTER_DAYS: f64 = 30.0;

const MINUTE_MS: f64 = 60.0 * 1000.0;
const HOUR_MS: f64 = 60.0 * MINUTE_MS;
const DAY_MS: f64 = 24.0 * HOUR_MS;

/// Where "now" comes from.
#[derive(Debug, Clone)]
pub enum Clock {
    /// The system clock (`Date.now()`).
    System,
    /// The mock clock: `start_ms` plus the time elapsed since `started`. The
    /// parity bench pins `Date.now` on `NOW * 1000` and lets it run.
    Running { start_ms: f64, started: Instant },
    /// A clock that never moves, for tests.
    Fixed(f64),
}

impl Clock {
    pub fn system() -> Self {
        Clock::System
    }

    /// `NOW * 1000 + elapsed`, `now_s` being the mock's `NOW` in seconds.
    pub fn mock(now_s: u64) -> Self {
        Clock::Running {
            start_ms: now_s as f64 * 1000.0,
            started: Instant::now(),
        }
    }

    pub fn fixed(now_ms: f64) -> Self {
        Clock::Fixed(now_ms)
    }

    /// `Date.now()`: Unix milliseconds.
    pub fn now_ms(&self) -> f64 {
        match self {
            Clock::System => SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0.0, |elapsed| elapsed.as_millis() as f64),
            Clock::Running { start_ms, started } => start_ms + started.elapsed().as_millis() as f64,
            Clock::Fixed(now_ms) => *now_ms,
        }
    }
}

/// What a relative time needs besides the timestamp.
#[derive(Debug, Clone, PartialEq)]
pub struct TimeContext {
    /// `Date.now()`.
    pub now_ms: f64,
    pub locale: Locale,
    /// The zone absolute dates render in.
    pub zone: TimeZone,
}

impl TimeContext {
    pub fn new(clock: &Clock, locale: Locale, zone: TimeZone) -> Self {
        Self {
            now_ms: clock.now_ms(),
            locale,
            zone,
        }
    }
}

/// A finite, positive number small enough to be seconds.
pub fn is_unix_seconds(timestamp: Option<f64>) -> bool {
    timestamp.is_some_and(|value| value.is_finite() && value > 0.0 && value <= MAX_UNIX_SECONDS)
}

/// Unix milliseconds to seconds, `None` for anything that
/// is not a positive finite number.
pub fn unix_ms_to_seconds(timestamp_ms: Option<f64>) -> Option<f64> {
    let value = timestamp_ms?;
    if !value.is_finite() || value <= 0.0 {
        return None;
    }
    Some((value / 1000.0).floor())
}

/// A calendar moment in local time.
struct Civil {
    year: i64,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
}

/// The local calendar moment of a Unix seconds stamp in `zone`.
fn civil(timestamp_s: f64, zone: &TimeZone) -> Option<Civil> {
    zone.to_civil(timestamp_s.floor() as i64)
}

const MONTHS_EN: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const MONTHS_ES: [&str; 12] = [
    "ene", "feb", "mar", "abr", "may", "jun", "jul", "ago", "sept", "oct", "nov", "dic",
];
const MONTHS_FR: [&str; 12] = [
    "janv.",
    "f\u{e9}vr.",
    "mars",
    "avr.",
    "mai",
    "juin",
    "juil.",
    "ao\u{fb}t",
    "sept.",
    "oct.",
    "nov.",
    "d\u{e9}c.",
];
const MONTHS_PT: [&str; 12] = [
    "jan.", "fev.", "mar.", "abr.", "mai.", "jun.", "jul.", "ago.", "set.", "out.", "nov.", "dez.",
];
const MONTHS_RU: [&str; 12] = [
    "\u{44f}\u{43d}\u{432}.",
    "\u{444}\u{435}\u{432}\u{440}.",
    "\u{43c}\u{430}\u{440}.",
    "\u{430}\u{43f}\u{440}.",
    "\u{43c}\u{430}\u{44f}",
    "\u{438}\u{44e}\u{43d}.",
    "\u{438}\u{44e}\u{43b}.",
    "\u{430}\u{432}\u{433}.",
    "\u{441}\u{435}\u{43d}\u{442}.",
    "\u{43e}\u{43a}\u{442}.",
    "\u{43d}\u{43e}\u{44f}\u{431}.",
    "\u{434}\u{435}\u{43a}.",
];

fn date_part(locale: Locale, at: &Civil) -> String {
    let index = (at.month - 1) as usize;
    let (day, year) = (at.day, at.year);
    match locale {
        Locale::En => format!("{} {day}, {year}", MONTHS_EN[index]),
        Locale::Es => format!("{day} {} {year}", MONTHS_ES[index]),
        Locale::Fr => format!("{day} {} {year}", MONTHS_FR[index]),
        Locale::Pt | Locale::PtBr => format!("{day} de {} de {year}", MONTHS_PT[index]),
        Locale::Ru => format!("{day} {} {year} \u{433}.", MONTHS_RU[index]),
        Locale::Zh => format!("{year}\u{5e74}{}\u{6708}{day}\u{65e5}", at.month),
    }
}

fn time_part(locale: Locale, at: &Civil) -> String {
    match locale {
        Locale::En => {
            let hour12 = match at.hour % 12 {
                0 => 12,
                hour => hour,
            };
            let period = if at.hour < 12 { "AM" } else { "PM" };
            format!("{hour12:02}:{:02} {period}", at.minute)
        }
        _ => format!("{:02}:{:02}", at.hour, at.minute),
    }
}

/// The localized calendar day, empty when
/// the value is not usable Unix seconds.
pub fn format_absolute_date(timestamp: Option<f64>, locale: Locale, zone: &TimeZone) -> String {
    timestamp
        .filter(|_| is_unix_seconds(timestamp))
        .and_then(|value| civil(value, zone))
        .map(|at| date_part(locale, &at))
        .unwrap_or_default()
}

/// Day and time for the tooltip
/// behind a relative label, empty when the value is unusable.
pub fn format_absolute_date_time(
    timestamp: Option<f64>,
    locale: Locale,
    zone: &TimeZone,
) -> String {
    let Some(at) = timestamp
        .filter(|_| is_unix_seconds(timestamp))
        .and_then(|value| civil(value, zone))
    else {
        return String::new();
    };
    let separator = if locale == Locale::Zh { " " } else { ", " };
    format!(
        "{}{separator}{}",
        date_part(locale, &at),
        time_part(locale, &at)
    )
}

/// "5 minutes ago" and the like. `unknown_key` is what a missing or
/// unusable stamp reads as (`time.unknown` by default, Riot passes
/// `time.neverConnected`).
pub fn format_relative_time(
    timestamp: Option<f64>,
    ctx: &TimeContext,
    unknown_key: &str,
) -> String {
    let locale = ctx.locale;
    let Some(value) = timestamp.filter(|_| is_unix_seconds(timestamp)) else {
        return i18n::translate(locale, unknown_key);
    };
    let delta_ms = (ctx.now_ms - value * 1000.0).max(0.0);
    if delta_ms < MINUTE_MS {
        return i18n::translate(locale, "time.justNow");
    }
    if delta_ms < HOUR_MS {
        let minutes = (delta_ms / MINUTE_MS).floor();
        let key = if minutes > 1.0 {
            "time.minutesAgo"
        } else {
            "time.minuteAgo"
        };
        return i18n::translate_with(locale, key, &[("count", minutes.into())]);
    }
    if delta_ms < DAY_MS {
        let hours = (delta_ms / HOUR_MS).floor();
        let key = if hours > 1.0 {
            "time.hoursAgo"
        } else {
            "time.hourAgo"
        };
        return i18n::translate_with(locale, key, &[("count", hours.into())]);
    }
    let days = (delta_ms / DAY_MS).floor();
    if days > ABSOLUTE_AFTER_DAYS {
        return format_absolute_date(timestamp, locale, &ctx.zone);
    }
    let key = if days > 1.0 {
        "time.daysAgo"
    } else {
        "time.dayAgo"
    };
    i18n::translate_with(locale, key, &[("count", days.into())])
}

/// The relative label inside `time.compactWrapper`.
pub fn format_relative_time_compact(
    timestamp: Option<f64>,
    ctx: &TimeContext,
    unknown_key: &str,
) -> String {
    let base = format_relative_time(timestamp, ctx, unknown_key);
    i18n::translate_with(ctx.locale, "time.compactWrapper", &[("value", base.into())])
}

/// The default `unknown_key` of the relative formatters.
pub const UNKNOWN_KEY: &str = "time.unknown";

/// The default locale of the formatters, for callers that have none.
pub const FALLBACK_LOCALE: Locale = DEFAULT_LOCALE;
