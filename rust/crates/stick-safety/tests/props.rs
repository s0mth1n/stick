//! Property tests: each one turns a bug Stick once had into a rule checked
//! on hundreds of made-up inputs. The bug each guards is named above it.
use proptest::prelude::*;
use stick_safety::redact;

fn secretish() -> impl Strategy<Value = String> {
    // Made-up secrets: long random runs that look like keys.
    "[A-Za-z0-9]{24,40}".prop_map(|s| format!("zq{s}"))
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]

    /// Bug: a secret Stick holds reached the chat when the words around it
    /// changed. Once registered, it never survives redaction, whatever
    /// surrounds it.
    #[test]
    fn a_held_secret_never_survives_redaction(secret in secretish(), before in "\\PC{0,40}", after in "\\PC{0,40}") {
        redact::register_secret(&secret);
        let text = format!("{before}{secret}{after}");
        let out = redact::redact(&text);
        redact::forget_secret(&secret);
        prop_assert!(!out.contains(&secret), "leaked in {out:?}");
    }

    /// Bug: redacting a reply twice changed it again (placeholders were
    /// themselves read as secrets). Redaction must settle after one pass.
    #[test]
    fn redaction_settles_after_one_pass(text in "\\PC{0,200}") {
        let once = redact::redact(&text);
        let twice = redact::redact(&once);
        prop_assert_eq!(once, twice);
    }

    /// Bug: text with odd unicode made the redactor panic mid-reply.
    #[test]
    fn redaction_never_panics(text in "\\PC{0,300}") {
        let _ = redact::redact(&text);
        let _ = redact::redact_egress(&text);
        let _ = redact::scrub_ingest(&text);
        let _ = redact::hide_said_passwords(&text);
    }

    /// Bug: held placeholders came back changed. Holding and releasing
    /// gives back exactly what went in.
    #[test]
    fn held_placeholders_come_back_unchanged(text in "\\PC{0,200}") {
        prop_assume!(!text.contains('\u{0}'));
        let (held_text, held) = redact::hold_placeholders(&text);
        prop_assert_eq!(redact::release_placeholders(&held_text, &held), text);
    }

    /// Bug: cut split a letter in two and panicked on non-English text.
    /// It never gives more than n letters and never panics.
    #[test]
    fn cut_keeps_to_its_length(text in "\\PC{0,120}", n in 0usize..80) {
        prop_assert!(redact::cut(&text, n).chars().count() <= n);
    }

    /// Bug: ordinary numbers were hidden as card numbers. The card check
    /// agrees with the textbook Luhn sum.
    #[test]
    fn card_check_matches_luhn(d in "[0-9]{12,19}") {
        let sum: u32 = d.chars().rev().enumerate().map(|(i, c)| {
            let v = c.to_digit(10).unwrap();
            if i % 2 == 1 { let x = v * 2; if x > 9 { x - 9 } else { x } } else { v }
        }).sum();
        prop_assert_eq!(redact::luhn_ok(&d), sum % 10 == 0);
    }

    /// The pattern cache must behave exactly like building the pattern
    /// fresh: same matches, same refusals.
    #[test]
    fn cached_patterns_match_fresh_ones(pat in "[a-c.*+?|()\\[\\]^$]{0,8}", hay in "[a-d]{0,30}") {
        let fresh = regex::Regex::new(&pat);
        let cached = stick_safety::re::new(&pat);
        prop_assert_eq!(fresh.is_ok(), cached.is_ok());
        if let (Ok(f), Ok(c)) = (fresh, cached) {
            let a: Vec<_> = f.find_iter(&hay).map(|m| m.range()).collect();
            let b: Vec<_> = c.find_iter(&hay).map(|m| m.range()).collect();
            prop_assert_eq!(a, b);
        }
    }

    /// Bug: the shell reader hung or panicked on unbalanced quotes and
    /// brackets. It always returns, within its budget.
    #[test]
    fn shell_reader_always_returns(cmd in "[a-z \"'`$(){}|;&<>\\\\]{0,80}") {
        let _ = stick_safety::shelllex::scan_shell_simple(&cmd, "$(", true, true);
    }
}
