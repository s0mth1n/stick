//! What every front turn is given from memory: his standing rules, what he
//! asked to keep for good, and then every saved fact while they are few. Once
//! they are many: the ones that share words with this message, the newest few,
//! and the ones a light model picks by meaning ("what do I ride" shares no word
//! with "he owns a Royal Enfield").

use crate::evidence::MemoryRoute;
use crate::AgentShared;
use std::collections::HashSet;
use std::time::Duration;
use stick_core::{ChatRequest, MemoryRow, Message, RecallOptions, Store};

const NEWEST: usize = 8;
/// Up to this many characters of facts, all of them go in the prompt.
const ALL_CHARS: usize = 6_000;
/// The most the light model is asked to read when picking by meaning.
const PICK_CHARS: usize = 24_000;
const PICKED: usize = 6;
const PICK_TIMEOUT: Duration = Duration::from_secs(8);
const PICK_ASK: &str = "Below are notes an assistant saved about its owner, then his message. \
Copy out the notes that help answer it, by meaning and not only by shared words (a spare key left with \
a neighbour helps someone locked out; a kid is a son or daughter; being vegetarian matters for dinner). \
At most 6, each on its own line exactly as written, nothing else. Reply NONE when none help.";

/// His preferences go in every turn, newest first, up to this many: they
/// shape advice on things that share no word with them ("suggest a dinner
/// place" and "the owner is vegetarian"). Letta keeps a core block in every
/// prompt for the same reason, and so do assistants that keep a preferences
/// file always loaded.
const PREFS: usize = 30;
const KEPT: usize = 40;
const RULES: usize = 20;

#[derive(Default)]
pub(crate) struct Recollection {
    pub text: String,
    /// The routes facts took into the prompt, for the trust state.
    pub seen: Vec<(MemoryRoute, String)>,
    /// Facts left out because there are too many: (line, status), newest first.
    pub left_out: Vec<(String, String)>,
}

fn line(m: &MemoryRow) -> String {
    if m.status == "tentative" {
        format!("- {} [tentative]", m.text)
    } else {
        format!("- {}", m.text)
    }
}

fn section(out: &mut String, title: &str, lines: &[String]) {
    if !lines.is_empty() {
        out.push_str("\n\n");
        out.push_str(title);
        out.push('\n');
        out.push_str(&lines.join("\n"));
    }
}

/// Standing rules and pinned/standing facts for delegated and scheduled jobs,
/// so rules like "always quote prices in rupees" hold outside chat too.
pub(crate) fn rules_and_pinned(store: &dyn Store) -> String {
    let mut text = String::new();
    let rules: Vec<String> = store
        .constraints_list()
        .unwrap_or_default()
        .iter()
        .filter(|c| c.active)
        .take(RULES)
        .map(|c| format!("- {}", c.text))
        .collect();
    section(&mut text, "Standing rules from him (always follow them):", &rules);
    let kept: Vec<String> = store
        .memory_all_live(2000)
        .unwrap_or_default()
        .iter()
        .filter(|m| m.pinned || m.standing)
        .take(KEPT)
        .map(line)
        .collect();
    section(&mut text, "Kept for good (he asked):", &kept);
    text.trim_start().to_string()
}

pub(crate) fn recollect(store: &dyn Store, message: &str, now: f64) -> Recollection {
    let mut out = Recollection::default();

    let rules = store.constraints_list();
    let rows = store.memory_all_live(2000);
    if rules.is_err() || rows.is_err() {
        // A broken store must not read as an empty memory.
        out.text.push_str(
            "\n\nHis saved memory could not be read this turn. If he asks about \
             something you cannot see, say you could not check just now, not \
             that he never told you.",
        );
    }
    let rules: Vec<String> =
        rules.unwrap_or_default().iter().filter(|c| c.active).take(RULES).map(|c| format!("- {}", c.text)).collect();
    section(&mut out.text, "Standing rules from him (always follow them):", &rules);
    let rows = rows.unwrap_or_default();

    let mut shown: HashSet<i64> = HashSet::new();
    let kept: Vec<String> = rows
        .iter()
        .filter(|m| m.pinned || m.standing)
        .take(KEPT)
        .map(|m| {
            shown.insert(m.id);
            out.seen.push((MemoryRoute::SystemDump, m.status.clone()));
            line(m)
        })
        .collect();
    section(&mut out.text, "Kept for good (he asked):", &kept);

    let mut prefs: Vec<String> = Vec::new();
    for m in rows.iter().filter(|m| m.kind == "preference") {
        if prefs.len() >= PREFS {
            break;
        }
        if shown.insert(m.id) {
            out.seen.push((MemoryRoute::SystemDump, m.status.clone()));
            prefs.push(line(m));
        }
    }
    section(&mut out.text, "His preferences and tastes (let them shape advice):", &prefs);

    let mut matching = Vec::new();
    let opts = RecallOptions::new(now);
    // The lines carry the date and origin notes; the rows say what they are.
    if let (Ok((lines, _)), Ok((found, _))) =
        (store.memory_recall(message, &opts), store.memory_recall_rows(message, &opts))
    {
        for (m, text) in found.iter().zip(lines) {
            if shown.insert(m.id) {
                out.seen.push((MemoryRoute::TurnContext, m.status.clone()));
                matching.push(format!("- {text}"));
            }
        }
    }
    section(&mut out.text, "Saved facts that match this message:", &matching);

    let few = rows.iter().map(|m| m.text.len() + 3).sum::<usize>() <= ALL_CHARS;
    let mut newest = Vec::new();
    for m in rows.iter().filter(|m| !shown.contains(&m.id)) {
        if few || newest.len() < NEWEST {
            out.seen.push((MemoryRoute::SystemDump, m.status.clone()));
            newest.push(line(m));
        } else {
            out.left_out.push((line(m), m.status.clone()));
        }
    }
    let title = if few { "Other saved facts:" } else { "Newest saved facts:" };
    section(&mut out.text, title, &newest);

    if !out.text.is_empty() {
        out.text.push_str(
            "\n\nVerify live figures before stating them. The history_search \
             tool reaches older conversation.",
        );
    }
    out
}

/// Words people use when they talk about the thing an ask for advice is
/// about, and about what they like, own, do or can't have. What he said a
/// month ago rarely shares a word with the ask: "I got a Sony A7 III and
/// shoot landscapes" for "accessories for my camera setup", "I'm vegetarian
/// and can't handle spicy food" for "what should I cook tonight". Without a
/// meaning model the search finds only shared words, so these go with it.
/// The same idea as asking a search several ways at once (LangChain's
/// MultiQueryRetriever, HyDE), done with fixed word lists and no model call.
pub(crate) fn advice_words(message: &str) -> String {
    const TOPICS: &[(&[&str], &str)] = &[
        (
            &["camera", "cameras", "photo", "photos", "photography", "lens", "lenses", "shoot", "shooting"],
            "camera lens photo photos photography shoot shooting sony canon nikon fujifilm landscapes portraits",
        ),
        (
            &["cook", "cooking", "dinner", "lunch", "breakfast", "recipe", "recipes", "meal", "meals", "eat", "food", "restaurant", "snack"],
            "vegetarian vegan eggetarian jain spicy allergic allergy diet eat meat gluten lactose dairy food",
        ),
        (
            &["song", "songs", "music", "instrument", "chords", "practice", "practise"],
            "guitar piano keyboard violin drums ukulele flute sing singing play fingerstyle acoustic band music",
        ),
        (
            &["workout", "workouts", "exercise", "exercises", "gym", "fitness", "training", "run", "running", "stretch", "stretches"],
            "run running marathon gym knee knees back shoulder injury sore train training lift lifting yoga swim cycling",
        ),
        (
            &["trip", "trips", "travel", "holiday", "vacation", "getaway", "visit", "outing", "weekend"],
            "travel trip daughter son kids kid child baby toddler dog pet family wife husband partner parents trek hike beach mountains drive crowds",
        ),
        (
            &["book", "books", "read", "reading", "novel", "novels", "author", "authors"],
            "read reading books novels author fiction nonfiction genre fantasy thriller mystery science",
        ),
        (
            &["gift", "gifts", "present", "presents", "birthday", "anniversary"],
            "likes loves hobby favourite favorite wife husband daughter son mother father sister brother friend",
        ),
        (
            &["movie", "movies", "film", "films", "show", "shows", "series", "watch"],
            "watch movies films series genre favourite favorite thriller comedy horror anime",
        ),
        (
            &["laptop", "phone", "headphones", "setup", "gear", "buy", "upgrade"],
            "laptop phone headphones bought got own budget use",
        ),
    ];
    // What people say about their own tastes and limits, whatever the topic.
    const CUES: &str = "love prefer favourite favorite mostly usually only hate allergic can't cannot avoid finally got bought play training";
    let low = message.to_lowercase();
    let words: Vec<&str> = low.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let mut out: Vec<&str> = Vec::new();
    for (keys, related) in TOPICS {
        if words.iter().any(|w| keys.contains(w)) {
            out.push(related);
        }
    }
    out.push(CUES);
    out.join(" ")
}

/// An ask for advice, a suggestion or a pick, where what he said in past chats
/// about his tastes, gear and plans should shape the answer: "suggest some
/// accessories for my camera", "any tips for my trip?", "what should I cook".
pub(crate) fn asks_for_advice(message: &str) -> bool {
    let low = message.to_lowercase();
    if message.chars().count() > 400 {
        return false;
    }
    let words: Vec<&str> = low.split(|c: char| !c.is_alphanumeric() && c != '\'').filter(|w| !w.is_empty()).collect();
    let opens = words.iter().take(4).any(|w| {
        matches!(*w, "suggest" | "recommend" | "recommendations" | "suggestions" | "ideas" | "tips" | "advice")
    });
    let anywhere = [
        "can you suggest",
        "could you suggest",
        "can you recommend",
        "could you recommend",
        "any suggestions",
        "any recommendations",
        "any tips",
        "any ideas",
        "any advice",
        "what should i",
        "which should i",
        "what would you recommend",
        "what do you recommend",
        // "What books would you recommend for my flight?" put the verb fifth,
        // past the opening words, and got no look-up at all.
        "would you recommend",
        "would you suggest",
        "do you recommend",
        "do you suggest",
        "recommend me",
        "suggest me",
        "ideas for",
        "tips for",
        "advice on",
        "help me choose",
        "help me pick",
        "help me plan",
        "what's a good",
        "what is a good",
        "do you have any suggestions",
    ]
    .iter()
    .any(|p| low.contains(p));
    opens || anywhere
}

/// Is this worth a second look through memory: a question, or about himself.
fn about_him(message: &str) -> bool {
    let words: Vec<String> =
        message.split(|c: char| !c.is_alphanumeric() && c != '\'').map(|w| w.to_lowercase()).collect();
    // An ask for advice or a pick is where his tastes matter most, and it
    // often says neither "I" nor "?": "suggest a dinner place for tonight".
    let asks_for_advice = words.iter().take(3).any(|w| {
        matches!(
            w.as_str(),
            "suggest"
                | "recommend"
                | "plan"
                | "book"
                | "find"
                | "pick"
                | "choose"
                | "play"
                | "order"
                | "buy"
                | "get"
                | "make"
                | "set"
                | "help"
                | "should"
                | "best"
                | "ideas"
        )
    });
    message.chars().count() <= 400
        && (message.contains('?')
            || asks_for_advice
            || words
                .iter()
                .any(|w| ["i", "my", "me", "our", "i'm", "i'd", "i've", "i'll", "mine"].contains(&w.as_str())))
}

/// The left-out facts a light model says answer this message.
pub(crate) async fn by_meaning(shared: &AgentShared, message: &str, recalled: &mut Recollection) {
    if recalled.left_out.is_empty() || !about_him(message) {
        return;
    }
    let mut list = String::new();
    let mut count = 0;
    for (text, _) in &recalled.left_out {
        if list.len() + text.len() > PICK_CHARS {
            break;
        }
        count += 1;
        list.push_str(text);
        list.push('\n');
    }
    let req = ChatRequest {
        messages: vec![Message::system(PICK_ASK), Message::user(format!("NOTES:\n{list}\nHIS MESSAGE:\n{message}"))],
        max_tokens: Some(600),
        light: true,
        ..Default::default()
    };
    let Ok(Ok(resp)) = tokio::time::timeout(PICK_TIMEOUT, shared.provider.chat(&req)).await else {
        return;
    };
    let mut found = Vec::new();
    for i in picked(&resp.content, &recalled.left_out[..count]) {
        let (text, status) = &recalled.left_out[i];
        recalled.seen.push((MemoryRoute::TurnContext, status.clone()));
        found.push(text.clone());
    }
    section(&mut recalled.text, "Saved facts that may answer this:", &found);
}

/// A question about his own past that the saved facts may not answer: "when
/// did I last…", "how many times have I…", "what did I say about…".
pub(crate) fn asks_about_his_past(message: &str) -> bool {
    let low = message.to_lowercase();
    if message.chars().count() > 400 {
        return false;
    }
    [
        "when did i",
        "when was the last time",
        "last time i",
        "how long ago",
        "how many times",
        "how many days",
        "how many weeks",
        "how much did i",
        "how much have i",
        "did i ever",
        "have i ever",
        "what did i say",
        "what did i tell you",
        "did i tell you",
        "did i mention",
        "remember when",
        "do you remember",
        "earlier i said",
        "before i",
        "the first time i",
        "how long have i",
        "how long did i",
        "which did i",
        "what was the name of",
        "how long has it been",
        "since i",
        "back when i",
    ]
    .iter()
    .any(|p| low.contains(p))
}

const DEEP_ASK: &str = "You search an assistant's past chats with its owner to answer one question of his about his own past. \
Use history_search with short queries of the words he would have used, up to three times, trying other words when a search finds nothing. \
Then write what the chats show, as plain short lines, each with its date in brackets, only facts the search results state, \
and how they answer the question (for example the days between two dates). Reply NONE when the chats do not show it.";
const DEEP_STEPS: usize = 4;
const DEEP_TIMEOUT: Duration = Duration::from_secs(25);

/// Deeper recall for a question about his past when the saved facts found
/// nothing for it: a light model searches the old chats with the history
/// tool up to three times and says what they show, or NONE. Its findings go
/// in front of the main model, which answers as usual. (OpenClaw's active
/// memory escalates to a recall helper in the same case.)
pub(crate) async fn deep_recall(shared: &AgentShared, message: &str, recalled: &mut Recollection) {
    let nothing_matched = !recalled.text.contains("Saved facts that match this message:")
        && !recalled.text.contains("Saved facts that may answer this:");
    // STICK_DEEP_RECALL_OFF is only for measuring its effect on a real model.
    if !nothing_matched || !asks_about_his_past(message) || std::env::var_os("STICK_DEEP_RECALL_OFF").is_some() {
        return;
    }
    let found = tokio::time::timeout(DEEP_TIMEOUT, deep_search(shared, message)).await;
    if let Ok(Some(lines)) = found {
        if let Some(lines) = on_the_question(&lines, message) {
            section(
                &mut recalled.text,
                "From his past chats, found by a deeper search (check them against the dates):",
                &[lines],
            );
        }
    }
}

/// Only the helper's lines that share a word with his question: a small
/// model's helper handed back "remind me to pay the electricity bill" for a
/// question about his geyser, and the answer repeated it.
pub(crate) fn on_the_question(found: &str, question: &str) -> Option<String> {
    let skip = [
        "what",
        "when",
        "where",
        "which",
        "about",
        "tell",
        "told",
        "remember",
        "mention",
        "mentioned",
        "did",
        "does",
        "have",
        "much",
        "many",
        "long",
        "your",
        "that",
        "this",
        "with",
        "from",
        "were",
        "they",
        "them",
        "their",
    ];
    let words = |t: &str| -> Vec<String> {
        t.to_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| w.len() >= 3 && !skip.contains(w))
            // the first four letters: "moved" meets "move", "named" meets "name"
            .map(|w| w.chars().take(4).collect::<String>())
            .collect()
    };
    let asked = words(question);
    let kept: Vec<&str> = found.lines().filter(|l| words(l).iter().any(|w| asked.contains(w))).collect();
    (!kept.is_empty()).then(|| kept.join("\n"))
}

async fn deep_search(shared: &AgentShared, message: &str) -> Option<String> {
    let spec = stick_core::ToolSpec {
        name: "history_search".to_string(),
        description: "Search the past chats by words.".to_string(),
        parameters: serde_json::json!({"type": "object", "properties": {"query": {"type": "string"}}, "required": ["query"]}),
    };
    let mut messages = vec![Message::system(DEEP_ASK), Message::user(format!("HIS QUESTION:\n{message}"))];
    let tz = shared.store.timezone_name();
    for step in 0..DEEP_STEPS {
        let req = ChatRequest {
            messages: messages.clone(),
            tools: if step + 1 < DEEP_STEPS { vec![spec.clone()] } else { Vec::new() },
            max_tokens: Some(500),
            light: true,
            ..Default::default()
        };
        let resp = shared.provider.chat(&req).await.ok()?;
        if resp.tool_calls.is_empty() {
            let said = resp.content.trim();
            if said.is_empty() || said.eq_ignore_ascii_case("none") || said.to_ascii_uppercase().starts_with("NONE") {
                return None;
            }
            return Some(stick_core::redact::redact_literals(said));
        }
        messages.push(Message::assistant_with_tools(resp.content.clone(), resp.tool_calls.clone()));
        for call in &resp.tool_calls {
            let q = serde_json::from_str::<serde_json::Value>(&call.function.arguments)
                .ok()
                .and_then(|v| v.get("query").and_then(|q| q.as_str()).map(str::to_string))
                .unwrap_or_default();
            let hits = shared.store.passages(&q, 8, 0).unwrap_or_default();
            let text = if hits.is_empty() {
                "Nothing matched.".to_string()
            } else {
                hits.iter()
                    .map(|p| {
                        let day = stick_core::tz::fmt_in(&tz, p.ts, "%Y-%m-%d").unwrap_or_default();
                        format!("[{day}, {}] {}", p.role, stick_core::redact::redact_literals(&p.text))
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            messages.push(Message::tool(call.id.clone(), text));
        }
    }
    None
}

/// Which notes the reply copied back. A line that is not one of them is ignored.
fn picked(reply: &str, notes: &[(String, String)]) -> Vec<usize> {
    let bare = |s: &str| {
        s.trim()
            .trim_start_matches(|c: char| c.is_ascii_digit() || "-*.) ".contains(c))
            .trim_end_matches(" [tentative]")
            .trim_end_matches('.')
            .to_lowercase()
    };
    let mut out: Vec<usize> = Vec::new();
    for said in reply.lines().map(bare).filter(|l| l.len() >= 4) {
        if let Some(i) = notes.iter().position(|(text, _)| bare(text) == said) {
            if !out.contains(&i) && out.len() < PICKED {
                out.push(i);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_deeper_search_keeps_only_lines_about_the_question() {
        let found = "[2026-11-28] The plumber said the geyser is a Racold, 15 litres.\n[2026-12-27] remind me to pay the electricity bill";
        assert_eq!(
            on_the_question(found, "Did I mention what brand my geyser is?").as_deref(),
            Some("[2026-11-28] The plumber said the geyser is a Racold, 15 litres.")
        );
        assert_eq!(on_the_question("[2026-12-27] ok thanks", "How much did I sell my scooter for?"), None);
        assert!(on_the_question(
            "[2026-11-02] sold the old Activa scooter for 38,000",
            "How much did I sell my scooter for?"
        )
        .is_some());
        assert!(on_the_question(
            "[2026-10-30] I moved to Pune last weekend",
            "How long ago did I move to my new city?"
        )
        .is_some());
    }

    use super::*;
    use stick_core::MemoryWriteRequest;
    use stick_store::SqliteStore;

    #[test]
    fn an_old_fact_that_matches_the_message_is_in_the_prompt() {
        let dir = std::env::temp_dir().join(format!("stick-recollect-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = SqliteStore::open(&dir).unwrap();
        let now = 1_766_664_000.0;
        let add = |text: &str, days: f64| {
            let mut req = MemoryWriteRequest::owner_fact(text, now);
            req.ts = Some(now - days * 86_400.0);
            store.remember(&req).unwrap()
        };
        add("Meera is my dentist and the clinic is in Sector 12", 200.0);
        add("he owns a Royal Enfield", 200.0);
        let pinned = add("my blood group is O positive", 300.0);
        for i in 0..20 {
            add(&format!("parcel {i} arrived"), 1.0);
        }
        let _ = pinned;
        let blood = store.memory_all_live(100).unwrap().into_iter().find(|m| m.text.contains("blood")).unwrap();
        store.memory_pin(blood.id, true).unwrap();
        store.constraint_add("never send mail without asking me", "owner", now).unwrap();

        let got = recollect(&store, "who is my dentist", now);
        // while facts are few, all of them are there
        assert!(got.text.contains("Royal Enfield") && got.left_out.is_empty(), "{}", got.text);
        for i in 0..200 {
            add(&format!("receipt {i} is filed in the blue folder on the second shelf"), 1.0);
        }
        let many = recollect(&store, "what do I ride?", now);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(many.left_out.iter().any(|(l, _)| l.contains("Royal Enfield")));
        assert!(about_him("what do I ride?") && !about_him("thanks"));
        let notes =
            vec![("- tea".to_string(), String::new()), ("- he rides to work [tentative]".to_string(), String::new())];
        assert_eq!(picked("1. He rides to work.\n- he rides to work\nsomething made up\nNONE", &notes), vec![1]);
        assert!(got.text.contains("Sector 12"), "{}", got.text);
        assert!(got.text.contains("O positive"), "{}", got.text);
        assert!(got.text.contains("never send mail"), "{}", got.text);
    }
}
