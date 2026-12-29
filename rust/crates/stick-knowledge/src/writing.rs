//! How he writes, learned from mail he sent: how he opens and signs off, how
//! long his mails and sentences run, his casing, emoji and exclamation marks.
//! Only the shape is kept, never what a mail said, and his name stays out.

use std::collections::HashMap;

/// A sent mail's own words: quoted replies and forwarded text cut off.
pub fn own_words(body: &str) -> String {
    let mut out = Vec::new();
    for line in body.lines() {
        let t = line.trim();
        let low = t.to_lowercase();
        if t.starts_with('>')
            || (low.starts_with("on ") && low.ends_with("wrote:"))
            || low.starts_with("-----original message")
            || low.starts_with("---------- forwarded message")
            || low.starts_with("from: ")
        {
            break;
        }
        if t == "--" || t == "-- " {
            break;
        }
        out.push(line.trim_end());
    }
    out.join("\n").trim().to_string()
}

fn first_line(body: &str) -> &str {
    body.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("")
}

/// The opening word of a greeting line, such as "Hi" or "Hey", if the mail
/// opens with one.
fn greeting(body: &str) -> Option<String> {
    let line = first_line(body);
    let word = line.split(|c: char| !c.is_alphabetic()).next().unwrap_or("");
    let w = word.to_lowercase();
    let known = ["hi", "hey", "hello", "dear", "hii", "heya", "yo", "namaste", "good"];
    (known.contains(&w.as_str()) && line.split_whitespace().count() <= 4).then(|| {
        if w == "good" {
            "Good morning/afternoon".to_string()
        } else {
            word.to_string()
        }
    })
}

/// The sign-off before his name, such as "Thanks" or "Best", with its comma
/// if he uses one; `None` when the mail just ends.
fn sign_off(body: &str) -> Option<String> {
    let lines: Vec<&str> = body.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let n = lines.len();
    if n < 2 {
        return None;
    }
    let known = [
        "thanks",
        "thank you",
        "thanks a lot",
        "best",
        "best regards",
        "regards",
        "cheers",
        "warm regards",
        "kind regards",
        "thx",
        "ty",
        "sincerely",
        "take care",
        "talk soon",
    ];
    for cand in [lines[n - 1], lines[n - 2]] {
        let core = cand.trim_end_matches([',', '!', '.']).to_lowercase();
        if known.contains(&core.as_str()) {
            return Some(cand.trim_end_matches(['!', '.']).to_string());
        }
    }
    None
}

fn ends_with_name(body: &str) -> bool {
    let last = body.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or("");
    let words: Vec<&str> = last.split_whitespace().collect();
    (1..=2).contains(&words.len())
        && words.iter().all(|w| w.chars().next().is_some_and(char::is_uppercase) && w.chars().all(char::is_alphabetic))
        && sign_off(&format!("x\n{last}")).is_none()
}

/// The lines between the greeting and the sign-off.
fn middle(body: &str) -> String {
    let mut lines: Vec<&str> = body.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    if greeting(body).is_some() && !lines.is_empty() {
        lines.remove(0);
    }
    if ends_with_name(body) {
        lines.pop();
    }
    if lines.last().is_some_and(|l| sign_off(&format!("x\n{l}")).is_some()) {
        lines.pop();
    }
    lines.join("\n")
}

fn is_emoji(c: char) -> bool {
    matches!(c as u32, 0x1F300..=0x1FAFF | 0x2600..=0x27BF)
}

fn most_common(items: impl Iterator<Item = String>) -> Option<(String, usize)> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for i in items {
        *counts.entry(i).or_default() += 1;
    }
    counts.into_iter().max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(&a.0)))
}

fn share(part: usize, all: usize) -> &'static str {
    match part * 100 / all.max(1) {
        80.. => "almost always",
        55..=79 => "usually",
        30..=54 => "often",
        10..=29 => "sometimes",
        _ => "rarely",
    }
}

/// A few plain lines on how he writes, from the mails he sent; `None` when
/// fewer than three have words of his own.
pub fn profile(bodies: &[String]) -> Option<String> {
    let mails: Vec<String> =
        bodies.iter().map(|b| own_words(b)).filter(|b| b.split_whitespace().count() >= 3).collect();
    let n = mails.len();
    if n < 3 {
        return None;
    }
    let mut lines = vec![format!("How he writes mail, learned from {n} he sent (shape only):")];
    let greets: Vec<String> = mails.iter().filter_map(|m| greeting(m)).collect();
    match most_common(greets.iter().cloned()) {
        Some((g, _)) if greets.len() * 100 / n >= 30 => {
            lines.push(format!("- Opens with \"{g} <name>\" {}.", share(greets.len(), n)));
        }
        _ => lines.push("- Usually starts straight in, with no greeting.".to_string()),
    }
    let offs: Vec<String> = mails.iter().filter_map(|m| sign_off(m)).collect();
    let named = mails.iter().filter(|m| ends_with_name(m)).count();
    match most_common(offs.iter().cloned()) {
        Some((s, _)) if offs.len() * 100 / n >= 30 => {
            let name = if named * 100 / n >= 30 { ", then his first name" } else { "" };
            lines.push(format!("- Signs off \"{s}\"{name} {}.", share(offs.len(), n)));
        }
        _ if named * 100 / n >= 30 => lines.push(format!("- Ends with just his first name {}.", share(named, n))),
        _ => lines.push("- Usually just ends, with no sign-off.".to_string()),
    }
    let mut words: Vec<usize> = mails.iter().map(|m| m.split_whitespace().count()).collect();
    words.sort_unstable();
    let median = words[n / 2];
    let middles: Vec<String> = mails.iter().map(|m| middle(m)).collect();
    let sentences: usize =
        middles.iter().map(|m| m.split(['.', '!', '?', '\n']).filter(|s| !s.trim().is_empty()).count().max(1)).sum();
    let per_sentence = middles.iter().map(|m| m.split_whitespace().count()).sum::<usize>() / sentences.max(1);
    lines.push(format!("- Mails run about {median} words; sentences about {per_sentence} words."));
    let lower_start = mails
        .iter()
        .filter(|m| {
            let body_start = m
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .nth(usize::from(greeting(m).is_some()))
                .unwrap_or("");
            body_start.chars().next().is_some_and(char::is_lowercase)
        })
        .count();
    let lower_i = mails.iter().filter(|m| m.contains(" i ") || m.starts_with("i ")).count();
    if lower_start * 100 / n >= 30 || lower_i * 100 / n >= 30 {
        lines.push(format!(
            "- Writes in lower case {} (\"i\" for \"I\" {}).",
            share(lower_start.max(lower_i), n),
            share(lower_i, n)
        ));
    } else {
        lines.push("- Uses normal capitals.".to_string());
    }
    let emoji = mails.iter().filter(|m| m.chars().any(is_emoji)).count();
    let bang = mails.iter().filter(|m| m.contains('!')).count();
    lines.push(format!("- Emoji {}; exclamation marks {}.", share(emoji, n), share(bang, n)));
    let apostrophes = ["'m", "'s", "'ll", "'re", "'ve", "'d", "n't", "\u{2019}m", "\u{2019}s", "n\u{2019}t"];
    let contr = mails.iter().filter(|m| apostrophes.iter().any(|a| m.contains(a))).count();
    lines.push(format!("- Contractions (I'm, don't) {}.", share(contr, n)));
    Some(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn his_shape_is_learned_and_nothing_he_said_is_kept() {
        let sent: Vec<String> = [
            "Hi Priya,\n\nThe invoice for the Pune trip is attached. I'll send the rest by Friday.\n\nThanks,\nSrini",
            "Hi Arjun,\n\nCan we move the call to 4? I'm stuck in a meeting till then.\n\nThanks,\nSrini\n\nOn Mon, Dec 1, Arjun wrote:\n> Are we on for 3?",
            "Hi team,\n\nShipping the build tonight. Don't merge anything after 6.\n\nThanks,\nSrini",
            "Hey Ma,\n\nReached safe. Will call tomorrow.\n\nSrini",
            "Hi Ravi,\n\nSounds good, let's do Saturday.\n\nThanks,\nSrini",
        ]
        .map(String::from)
        .to_vec();
        let p = profile(&sent).unwrap();
        assert!(p.contains("Opens with \"Hi <name>\" almost always"), "{p}");
        assert!(p.contains("Signs off \"Thanks,\", then his first name almost always"), "{p}");
        assert!(p.contains("sentences about 5 words"), "{p}");
        assert!(p.contains("Emoji rarely") && p.contains("Uses normal capitals"), "{p}");
        for kept_out in ["Srini", "Priya", "invoice", "Pune", "Saturday", "Are we on"] {
            assert!(!p.contains(kept_out), "{kept_out} leaked into the profile: {p}");
        }
        assert!(profile(&sent[..2]).is_none(), "two mails are too few to say");
        assert_eq!(own_words("ok see you\n\nOn Tue, X wrote:\n> hi"), "ok see you");
    }

    #[test]
    fn a_lower_case_no_greeting_writer_is_described_as_such() {
        let sent: Vec<String> = [
            "sure, i can do that tmrw",
            "ya send it over i'll check",
            "done 👍 lmk if anything else",
            "i think friday works",
        ]
        .map(String::from)
        .to_vec();
        let p = profile(&sent).unwrap();
        assert!(p.contains("no greeting") && p.contains("no sign-off"), "{p}");
        assert!(p.contains("lower case"), "{p}");
        assert!(p.contains("Emoji sometimes"), "{p}");
    }
}
