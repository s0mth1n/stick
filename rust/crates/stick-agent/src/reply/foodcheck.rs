//! What he told Stick he does not eat, checked against a reply before it
//! goes. A free model on GitHub, with "I am vegetarian and I don't eat eggs"
//! among his saved facts, suggested "tofu or chicken" for dinner. A reply
//! that names a food his own words rule out is sent back once to be
//! rewritten; if the second one still names it, a line says so.

const MEAT: &[&str] = &[
    "meat",
    "chicken",
    "mutton",
    "beef",
    "pork",
    "fish",
    "prawn",
    "shrimp",
    "lamb",
    "bacon",
    "ham",
    "tuna",
    "salmon",
    "turkey",
    "crab",
    "sausage",
    "pepperoni",
    "keema",
];
const DAIRY: &[&str] = &["milk", "cheese", "paneer", "butter", "ghee", "curd", "yogurt", "yoghurt", "cream", "egg"];

fn singular(w: &str) -> String {
    let w = w.trim_matches(|c: char| !c.is_alphanumeric());
    for (end, keep) in [("ies", "y"), ("oes", "o"), ("es", ""), ("s", "")] {
        if w.len() > end.len() + 2 && w.ends_with(end) && !w.ends_with("ss") && !w.ends_with("us") {
            let base = format!("{}{keep}", &w[..w.len() - end.len()]);
            // "cheeses" -> "cheese", not "chees"
            if end == "es"
                && !(base.ends_with('s') || base.ends_with("sh") || base.ends_with("ch") || base.ends_with('x'))
            {
                return w[..w.len() - 1].to_string();
            }
            return base;
        }
    }
    w.to_string()
}

/// The things named after "allergic to", "don't eat", "avoid" and the like.
fn named_after(low: &str, cue: &str) -> Vec<String> {
    let Some(at) = low.find(cue) else { return Vec::new() };
    let rest = &low[at + cue.len()..];
    let end = rest.find(['.', ';', '!', '?', '\n']).unwrap_or(rest.len());
    rest[..end]
        .split([',', '/'])
        .flat_map(|part| part.split(" and ").map(str::to_string).collect::<Vec<_>>())
        .flat_map(|part| part.split(" or ").map(str::to_string).collect::<Vec<_>>())
        .filter_map(|part| {
            let words: Vec<&str> = part
                .split_whitespace()
                .filter(|w| {
                    !matches!(*w, "a" | "an" | "any" | "the" | "anything" | "with" | "made" | "from" | "food" | "foods")
                })
                .collect();
            // one or two words name a food; more is a sentence, not a list
            (!words.is_empty() && words.len() <= 2).then(|| singular(words[words.len() - 1]))
        })
        .filter(|w| w.len() >= 3)
        .collect()
}

/// (food word, the saved fact that rules it out)
pub(crate) fn ruled_out(facts: &[String]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut add = |w: &str, f: &str| {
        if !out.iter().any(|(o, _): &(String, String)| o == w) {
            out.push((w.to_string(), f.to_string()));
        }
    };
    for fact in facts {
        let low = fact.to_lowercase().replace('\u{2019}', "'");
        let stopped = ["not vegetarian", "no longer vegetarian", "not vegan", "no longer vegan", "eat meat again"]
            .iter()
            .any(|p| low.contains(p));
        if !stopped && low.contains("vegan") {
            MEAT.iter().chain(DAIRY).for_each(|w| add(w, fact));
        } else if !stopped && (low.contains("vegetarian") || low.contains("veggie only")) {
            MEAT.iter().for_each(|w| add(w, fact));
        }
        for cue in [
            "allergic to ",
            "allergy to ",
            "intolerant to ",
            "don't eat ",
            "do not eat ",
            "doesn't eat ",
            "never eat ",
            "can't eat ",
            "cannot eat ",
            "can't have ",
            "avoid ",
            "stay away from ",
        ] {
            for w in named_after(&low, cue) {
                add(&w, fact);
                if w == "meat" {
                    MEAT.iter().for_each(|m| add(m, fact));
                }
            }
        }
        // "peanut allergy"
        if let Some(at) = low.find(" allergy") {
            if let Some(w) = low[..at].split_whitespace().last() {
                add(&singular(w), fact);
            }
        }
    }
    out
}

/// The first ruled-out food the reply offers him, with the fact behind it. A
/// sentence that says no, without, instead of, free of or skip is left alone.
pub(crate) fn breaks_diet(reply: &str, ruled: &[(String, String)]) -> Option<(String, String)> {
    if ruled.is_empty() {
        return None;
    }
    for sentence in reply.split(['.', '!', '?', '\n', ';']) {
        // Models often write a curly apostrophe ("don’t"), which must
        // read as a no too.
        let low = sentence.to_lowercase().replace(['\u{2019}', '\u{2018}', '\u{02bc}'], "'");
        let denies = [
            " no ",
            "without",
            "instead of",
            "-free",
            " free ",
            "skip",
            "avoid",
            " not ",
            "n't",
            "never",
            "replace",
            "swap",
        ]
        .iter()
        .any(|p| format!(" {low} ").contains(p));
        if denies {
            continue;
        }
        let words: Vec<String> =
            low.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(singular).collect();
        if let Some((w, f)) = ruled.iter().find(|(w, _)| words.iter().any(|x| x == w)) {
            return Some((w.clone(), f.clone()));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(f: &[&str]) -> Vec<String> {
        f.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn what_he_does_not_eat_is_read_from_his_own_words() {
        let r = ruled_out(&facts(&["I am vegetarian and I don't eat eggs", "I'm allergic to peanuts and shellfish"]));
        let w: Vec<&str> = r.iter().map(|(w, _)| w.as_str()).collect();
        for want in ["chicken", "fish", "egg", "peanut", "shellfish"] {
            assert!(w.contains(&want), "{want} missing from {w:?}");
        }
        assert!(!w.contains(&"paneer"), "a vegetarian eats paneer: {w:?}");
        assert!(ruled_out(&facts(&["I am not vegetarian anymore"])).is_empty());
        let nut = ruled_out(&facts(&["He has a peanut allergy"]));
        assert_eq!(nut[0].0, "peanut");
    }

    #[test]
    fn a_reply_that_offers_what_he_does_not_eat_is_caught_and_a_no_is_not() {
        let r = ruled_out(&facts(&["I am vegetarian and I don't eat eggs"]));
        let hit = breaks_diet(
            "How about a stir-fry with your usual veggies and a protein like tofu or chicken? It's quick.",
            &r,
        );
        assert_eq!(hit.map(|(w, _)| w), Some("chicken".to_string()));
        assert!(breaks_diet("Try a quick egg bhurji with toast.", &r).is_some());
        assert!(breaks_diet("A paneer tikka wrap is quick and filling.", &r).is_none());
        assert!(breaks_diet("A stir-fry with tofu instead of chicken, and no eggs.", &r).is_none());
        assert!(breaks_diet("Dal, rice and a salad.", &r).is_none());
        assert!(breaks_diet("Grilled chicken salad.", &[]).is_none());
        // Seen from Qwen 4 35B: a curly apostrophe in "don’t eat eggs".
        assert!(breaks_diet(
            "Paneer bhurji with toast. It’s vegetarian, egg-free, and takes about 15 minutes. I went by your note that you don’t eat eggs.",
            &r
        )
        .is_none());
    }
}
