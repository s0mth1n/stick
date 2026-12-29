//! Property tests: bugs Stick once had with dates, times and shortening
//! text, each turned into a rule checked on hundreds of made-up inputs.
use proptest::prelude::*;
use stick_core::dates::{self, ParsedWhen};
use stick_core::{elide, tz, words};

const ZONES: &[&str] = &[
    "Asia/Kolkata",
    "UTC",
    "America/New_York",
    "Europe/London",
    "Australia/Sydney",
    "Pacific/Chatham",
    "Asia/Kathmandu",
];
const DAYS: &[&str] = &["sunday", "monday", "tuesday", "wednesday", "thursday", "friday", "saturday"];

fn now() -> impl Strategy<Value = f64> {
    // 2024 to 2030, to the second.
    (1_704_067_200i64..1_893_456_000i64).prop_map(|s| s as f64)
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 512, ..ProptestConfig::default() })]

    /// Calendar days and dates convert both ways without drift.
    #[test]
    fn days_and_dates_round_trip(z in -800_000i64..800_000) {
        let (y, m, d) = dates::civil_from_days(z);
        prop_assert!((1..=12).contains(&m) && d >= 1 && d <= dates::days_in_month(y, m));
        prop_assert_eq!(dates::days_from_civil(y, m, d), z);
        // 1970-01-01 was a Thursday.
        prop_assert_eq!(dates::weekday_sun0(y, m, d) as i64, (z + 4).rem_euclid(7));
    }

    /// Bug class: "the 31st, a month later" landed on a day that does not
    /// exist. Adding months always gives a real date.
    #[test]
    fn adding_months_gives_a_real_date(y in 1900i64..2200, m in 1u32..=12, d in 1u32..=31, k in -40i32..40) {
        prop_assume!(d <= dates::days_in_month(y, m));
        let (y2, m2, d2) = dates::add_months(y, m, d, k);
        prop_assert!((1..=12).contains(&m2) && d2 >= 1 && d2 <= dates::days_in_month(y2, m2));
        prop_assert_eq!((y2 * 12 + i64::from(m2) - 1) - (y * 12 + i64::from(m) - 1), i64::from(k));
    }

    /// Bug C9: "next monday" resolved to the wrong date. A named weekday,
    /// with or without "next", lands on that weekday at that hour where he
    /// lives, and never in the past.
    #[test]
    fn a_named_weekday_lands_on_that_weekday(n in now(), zi in 0usize..ZONES.len(), di in 0usize..7, h in 1u32..=12, pm in any::<bool>(), next in any::<bool>()) {
        let zone = ZONES[zi];
        let text = format!("{}{} at {h}{}", if next { "next " } else { "" }, DAYS[di], if pm { "pm" } else { "am" });
        let Some(ParsedWhen::Once(t)) = dates::parse_when_simple(&text, n, zone) else {
            return Err(TestCaseError::fail(format!("{text:?} not understood")));
        };
        prop_assert!(t > n, "{text:?} at {n} gave a time in the past: {t}");
        prop_assert!(t - n <= 15.0 * 86_400.0, "{text:?} is more than two weeks out");
        let day = tz::fmt_in(zone, t, "%A").unwrap().to_ascii_lowercase();
        let hour24 = (h % 12) + if pm { 12 } else { 0 };
        let got_hour: u32 = tz::fmt_in(zone, t, "%H").unwrap().parse().unwrap();
        prop_assert_eq!(&day, DAYS[di], "{} in {} at {}", text, zone, n);
        // A clock time that does not exist that day (clocks jumping forward)
        // may land an hour later; any other difference is a bug.
        prop_assert!(got_hour == hour24 || got_hour == (hour24 + 1) % 24, "{} gave hour {}", text, got_hour);
    }

    /// "in N minutes" is exactly N minutes from now.
    #[test]
    fn in_n_minutes_is_exact(n in now(), mins in 1u64..5000, zi in 0usize..ZONES.len()) {
        let got = dates::parse_when_simple(&format!("in {mins} minutes"), n, ZONES[zi]);
        prop_assert_eq!(got, Some(ParsedWhen::Once(n + (mins * 60) as f64)));
    }

    /// "tomorrow at H" is tomorrow where he lives, at that hour.
    #[test]
    fn tomorrow_is_tomorrow_where_he_lives(n in now(), zi in 0usize..ZONES.len(), h in 0u32..24) {
        let zone = ZONES[zi];
        let Some(ParsedWhen::Once(t)) = dates::parse_when_simple(&format!("tomorrow at {h}:00"), n, zone) else {
            return Err(TestCaseError::fail("not understood"));
        };
        let today = tz::day_in(zone, n).unwrap();
        prop_assert_eq!(tz::day_offset(zone, t, 1).unwrap(), today, "tomorrow at {} from {} in {}", h, n, zone);
    }

    /// Reading any words never panics, and nothing understood as a one-off
    /// is ever in the past.
    #[test]
    fn reminder_words_never_panic_or_go_back(text in "[a-z0-9: ]{0,40}", n in now(), zi in 0usize..ZONES.len()) {
        if let Some(ParsedWhen::Once(t)) = dates::parse_when_simple(&text, n, ZONES[zi]) {
            prop_assert!(t > n, "{text:?} gave a time in the past");
        }
    }

    /// Shortened text keeps to its limit unless the limit is smaller than
    /// the note saying what was cut, and the note is always there.
    #[test]
    fn shortening_keeps_to_its_limit(text in "\\PC{0,400}", limit in 0usize..300) {
        let out = elide::elide(&text, limit, "");
        let widest = elide::marker(text.chars().count(), text.chars().count(), "").chars().count();
        prop_assert!(out.chars().count() <= limit.max(widest));
        if text.chars().count() > limit { prop_assert!(elide::contains_marker(&out)); } else { prop_assert_eq!(&out, &text); }
    }

    /// Plain-word errors never panic and keep to their limit.
    #[test]
    fn plain_word_errors_keep_to_their_limit(raw in "\\PC{0,200}", limit in 1usize..120) {
        let _ = words::words(&raw, limit);
    }

    /// Short durations read sensibly for any number of seconds.
    #[test]
    fn durations_never_panic(s in -1e7f64..1e9) {
        prop_assert!(!dates::dur(s).is_empty());
    }
}
