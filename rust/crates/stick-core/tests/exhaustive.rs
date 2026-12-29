//! Rules the date and time code quietly relies on, checked for every case
//! in a bounded range rather than a sample: within that range each check is
//! a proof, and a failure is a counterexample.
use stick_core::{dates, elide, tz};

/// Every day from about 750 BC to AD 4700: calendar dates and day numbers
/// convert both ways, consecutive days are consecutive dates, and weekdays
/// cycle by seven.
#[test]
fn every_day_for_five_thousand_years_round_trips() {
    let mut prev = dates::civil_from_days(-1_000_001);
    for z in -1_000_000i64..1_000_000 {
        let (y, m, d) = dates::civil_from_days(z);
        assert_eq!(dates::days_from_civil(y, m, d), z, "day {z}");
        let next_of_prev = if prev.2 < dates::days_in_month(prev.0, prev.1) {
            (prev.0, prev.1, prev.2 + 1)
        } else if prev.1 < 12 {
            (prev.0, prev.1 + 1, 1)
        } else {
            (prev.0 + 1, 1, 1)
        };
        assert_eq!((y, m, d), next_of_prev, "day {z} does not follow the day before");
        assert_eq!(i64::from(dates::weekday_sun0(y, m, d)), (z + 4).rem_euclid(7));
        prev = (y, m, d);
    }
}

/// Every half hour from 2020 to 2035 in zones with every kind of clock
/// change (none, an hour, half an hour, 45 minutes, southern summers):
/// - a wall time that happens reads back as itself;
/// - one the clocks skip reads back moved forward by exactly the jump;
/// - among wall times that happen, a later one never maps to an earlier
///   moment. (Inside a skipped hour order is not kept, by design: 2:30
///   becomes 3:30 while 3:00 stays 3:00, the rule phones and Java follow.)
#[test]
fn every_half_hour_in_awkward_zones_maps_back() {
    let zones = [
        "Asia/Kolkata",
        "America/New_York",
        "Europe/London",
        "Australia/Sydney",
        "Australia/Lord_Howe",
        "Pacific/Chatham",
        "America/Santiago",
        "Asia/Kathmandu",
    ];
    for name in zones {
        let z = tz::resolve_zone(name).unwrap();
        let mut last = f64::MIN;
        let (start, end) = (dates::days_from_civil(2020, 1, 1), dates::days_from_civil(2035, 12, 31));
        for day in start..=end {
            let (y, m, d) = dates::civil_from_days(day);
            for half in 0..48u32 {
                let (h, mi) = (half / 2, (half % 2) * 30);
                let t = z.to_unix(y, m, d, h, mi, 0);
                let back = z.local_datetime(t);
                let asked = day * 1440 + i64::from(h * 60 + mi);
                let got = dates::days_from_civil(back.year, back.month, back.day) * 1440
                    + i64::from(back.hour * 60 + back.minute);
                if got == asked {
                    assert!(t >= last, "{name} {y}-{m}-{d} {h}:{mi:02} goes back in time");
                    last = t;
                } else {
                    // Only allowed inside a forward jump, and only forward by it.
                    let before = z.offset_at(t as i64 - 86_400);
                    let after = z.offset_at(t as i64 + 86_400);
                    let jump = i64::from(after - before) / 60;
                    assert!(
                        jump > 0 && got - asked == jump,
                        "{name} {y}-{m}-{d} {h}:{mi:02} read back as {}:{:02} on {}-{}-{}",
                        back.hour,
                        back.minute,
                        back.year,
                        back.month,
                        back.day
                    );
                }
            }
        }
    }
}

/// Every text length up to 300 against every limit up to 300: shortened
/// text keeps to the limit (or is just the note when the note itself is
/// longer), starts with the original's opening, and is untouched when it
/// already fits.
#[test]
fn shortening_every_length_against_every_limit() {
    let base: String = "Stick keeps notes, reads पत्र and 日本語 too. ".repeat(10);
    let chars: Vec<char> = base.chars().collect();
    for len in 0..=300.min(chars.len()) {
        let text: String = chars[..len].iter().collect();
        let widest = elide::marker(len, len, "").chars().count();
        for limit in 0..=300 {
            let out = elide::elide(&text, limit, "");
            let n = out.chars().count();
            if len <= limit {
                assert_eq!(out, text);
            } else {
                assert!(n <= limit.max(widest), "len {len} limit {limit} gave {n}");
                assert!(elide::contains_marker(&out));
                let at = out.find(elide::MARKER_PREFIX).expect("note present");
                let kept = &out[..at];
                assert!(text.starts_with(kept), "len {len} limit {limit}");
                assert_eq!(
                    &out[at..],
                    elide::marker(len - kept.chars().count(), len, ""),
                    "the note counts what was cut, len {len} limit {limit}"
                );
            }
        }
    }
}

/// Every text of up to five characters made of digits, a colon, a, p, m and
/// a space (about 810,000 of them): a clock reading either fails or gives a
/// real time of day, and never panics.
#[test]
fn every_short_clock_text_reads_as_a_real_time_or_not_at_all() {
    let alphabet: Vec<char> = "0123456789:apm ".chars().collect();
    let mut idx: Vec<usize> = Vec::new();
    let mut read = 0usize;
    loop {
        let s: String = idx.iter().map(|&i| alphabet[i]).collect();
        if let Some((h, m)) = dates::parse_clock_hm(&s) {
            assert!(h < 24 && m < 60, "{s:?} read as {h}:{m}");
            read += 1;
        }
        // next string, shortest first
        let mut k = idx.len();
        loop {
            if k == 0 {
                if idx.len() == 5 {
                    assert!(read > 1000, "only {read} readings");
                    return;
                }
                idx = vec![0; idx.len() + 1];
                break;
            }
            k -= 1;
            if idx[k] + 1 < alphabet.len() {
                idx[k] += 1;
                for j in &mut idx[k + 1..] {
                    *j = 0;
                }
                break;
            }
        }
    }
}
