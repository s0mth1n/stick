//! His earlier conversation is found again: by words, by meaning when a model
//! is there, and never once he has asked for it to be forgotten.

use std::path::{Path, PathBuf};

use stick_core::Store;
use stick_store::SqliteStore;

fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("stick-passages-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn say(store: &SqliteStore, role: &str, text: &str, ts: f64) {
    store.add_message("chat", role, text, None, ts).unwrap();
}

/// A model of six words where a puppy is nearly a dog and a car is not.
fn tiny_model(dir: &Path) {
    let words = ["[UNK]", "dog", "puppy", "car", "engine", "my"];
    let rows: [[f32; 2]; 6] = [[0.0, 0.0], [1.0, 0.0], [0.95, 0.1], [0.0, 1.0], [0.1, 0.9], [0.05, 0.05]];
    let vocab: Vec<String> = words.iter().enumerate().map(|(i, w)| format!("\"{w}\":{i}")).collect();
    std::fs::write(
        dir.join("tokenizer.json"),
        format!("{{\"normalizer\":{{\"lowercase\":true}},\"model\":{{\"vocab\":{{{}}}}}}}", vocab.join(",")),
    )
    .unwrap();
    let data: Vec<u8> = rows.iter().flatten().flat_map(|x| x.to_le_bytes()).collect();
    let header =
        format!("{{\"embeddings\":{{\"dtype\":\"F32\",\"shape\":[6,2],\"data_offsets\":[0,{}]}}}}", data.len());
    let mut file = (header.len() as u64).to_le_bytes().to_vec();
    file.extend(header.as_bytes());
    file.extend(data);
    std::fs::write(dir.join("model.safetensors"), file).unwrap();
}

#[test]
fn something_said_long_ago_is_found_with_its_date_and_the_reply() {
    let store = SqliteStore::open(folder("words")).unwrap();
    say(&store, "user", "The locker code at the gym is 4471, note it", 1_700_000_000.0);
    say(&store, "assistant", "Noted: gym locker 4471.", 1_700_000_001.0);
    for i in 0..40 {
        say(&store, "user", &format!("unrelated chatter number {i}"), 1_700_001_000.0 + f64::from(i));
    }
    let block = store.past("what was my locker code", 30, 6000).unwrap();
    assert!(block.contains("Tue 14 Nov 2023, him] The locker code"), "{block}");
    assert!(block.contains("you] Noted: gym locker 4471."), "{block}");
    // What is still in front of the model is not repeated.
    assert_eq!(store.past("unrelated chatter number 39", 42, 6000).unwrap(), "");
    assert_eq!(store.past("ok thanks bro", 30, 6000).unwrap(), "");
    assert_eq!(store.past("haan theek hai", 30, 6000).unwrap(), "");
}

#[test]
fn a_forgotten_thing_is_not_brought_back() {
    let store = SqliteStore::open(folder("forget")).unwrap();
    say(&store, "user", "my old landlord is called Verma", 1_700_000_000.0);
    say(&store, "user", "the plumber is called Iqbal", 1_700_000_001.0);
    store.memory_forget("landlord", 1_700_000_100.0).unwrap();
    assert!(!store.past("what was the landlord called", 0, 6000).unwrap().contains("Verma"));
    assert!(store.past("who is the plumber", 0, 6000).unwrap().contains("Iqbal"));
    assert!(store.history_search("landlord", 5).unwrap().is_empty());
}

#[test]
fn a_forgotten_thing_leaves_the_running_summary_and_the_last_messages() {
    let store = SqliteStore::open(folder("forget-said")).unwrap();
    say(&store, "user", "My old landlord is called Verma. The plumber is called Iqbal.", 1_700_000_000.0);
    say(&store, "assistant", "Noted: landlord Verma, plumber Iqbal.", 1_700_000_001.0);
    store
        .summary_fold(
            "chat",
            "He moved last year. His old landlord is called Verma. He likes chai.",
            2,
            1_700_000_050.0,
        )
        .unwrap();
    store.memory_forget("landlord", 1_700_000_100.0).unwrap();
    let said: Vec<String> = store.history("chat", 10).unwrap().into_iter().map(|h| h.content).collect();
    assert!(said.iter().all(|t| !t.contains("Verma")), "{said:?}");
    assert!(said[0].contains("The plumber is called Iqbal."), "{said:?}");
    assert!(said[0].contains("[forgotten]"), "{said:?}");
    let summary = store.summary_get("chat").unwrap().unwrap_or_default();
    assert!(!summary.contains("Verma"), "{summary}");
    assert!(summary.contains("He moved last year.") && summary.contains("He likes chai."), "{summary}");
}

#[test]
fn a_forgotten_thing_stays_forgotten_after_a_restart() {
    let dir = folder("forget-restart");
    {
        let store = SqliteStore::open(&dir).unwrap();
        say(&store, "user", "my old landlord is called Verma", 1_700_000_000.0);
        store.memory_forget("landlord", 1_700_000_100.0).unwrap();
    }
    let store = SqliteStore::open(&dir).unwrap();
    store.index_history().unwrap();
    assert!(store.passages("landlord Verma", 5, 0).unwrap().is_empty());
}

#[test]
fn with_a_model_a_puppy_answers_a_question_about_a_dog() {
    let dir = folder("meaning");
    let model = folder("meaning-model");
    tiny_model(&model);
    let store = SqliteStore::open(&dir).unwrap();
    say(&store, "user", "puppy", 1_700_000_000.0);
    say(&store, "user", "engine", 1_700_000_001.0);
    assert!(store.passages("dog", 5, 0).unwrap().is_empty());
    store.load_recall_model(&model).unwrap();
    let found = store.passages("dog", 5, 0).unwrap();
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].text, "puppy");
    // Messages said after the model was loaded are read as they arrive.
    say(&store, "user", "car", 1_700_000_002.0);
    assert_eq!(store.passages("engine", 1, 0).unwrap()[0].text, "engine");
}

#[test]
fn an_older_database_is_indexed_when_opened() {
    let dir = folder("backfill");
    {
        let store = SqliteStore::open(&dir).unwrap();
        say(&store, "user", "the passport is in the blue drawer", 1_700_000_000.0);
    }
    let conn = rusqlite::Connection::open(dir.join("stick.db")).unwrap();
    conn.execute("DELETE FROM passages", []).unwrap();
    drop(conn);
    let store = SqliteStore::open(&dir).unwrap();
    assert!(store.passages("passport", 5, 0).unwrap().is_empty());
    assert_eq!(store.index_history().unwrap(), 1);
    assert_eq!(store.passages("where is the passport", 5, 0).unwrap().len(), 1);
}

#[test]
fn a_damaged_model_is_refused_and_words_still_work() {
    let dir = folder("damaged");
    let model = folder("damaged-model");
    tiny_model(&model);
    std::fs::write(model.join("model.safetensors"), [0xff; 16]).unwrap();
    let store = SqliteStore::open(&dir).unwrap();
    assert!(store.load_recall_model(&model).is_err());
    say(&store, "user", "the passport is in the blue drawer", 1_700_000_000.0);
    assert_eq!(store.passages("passport", 5, 0).unwrap().len(), 1);
}

/// Seen in a sandbox run: one long message held three facts, and forgetting
/// where he works took the other two with it, while a reply that said
/// "backend at Acme" in other words was left for the model to read again.
#[test]
fn forgetting_one_fact_takes_only_what_says_it() {
    let store = SqliteStore::open(folder("forget-clause")).unwrap();
    say(&store, "user", "hi, I'm Srini. A few things about me: my sister Meera lives in Pune, I'm allergic to peanuts, and I work at Acme as a backend developer.", 1_700_000_000.0);
    say(
        &store,
        "assistant",
        "Got it: Meera in Pune, the peanut allergy, and backend at Acme are all saved.",
        1_700_000_001.0,
    );
    say(&store, "assistant", "Yep, you're a backend developer at Acme.", 1_700_000_002.0);
    store
        .remember(&stick_core::MemoryWriteRequest::owner_fact(
            "Srini works at Acme as a backend developer",
            1_700_000_003.0,
        ))
        .unwrap();
    store.memory_forget("works at Acme", 1_700_000_100.0).unwrap();
    let said: Vec<String> = store.history("chat", 10).unwrap().into_iter().map(|h| h.content).collect();
    assert!(said.iter().all(|t| !t.contains("Acme")), "{said:?}");
    let all = said.join(" | ");
    for kept in ["my sister Meera lives in Pune", "allergic to peanuts", "Meera in Pune", "the peanut allergy"] {
        assert!(all.contains(kept), "lost {kept:?}: {all}");
    }
}

/// Seen in a sandbox run: the model saved "Srini is allergic to peanuts" with
/// its tool (filed as health, tentative), then the same words were taken
/// from his message (filed as a fact, his own), and both stayed, so recall
/// gave every fact twice.
#[test]
fn a_fact_saved_by_a_tool_and_said_by_him_is_one_fact() {
    let store = SqliteStore::open(folder("one-fact")).unwrap();
    let mut by_tool = stick_core::MemoryWriteRequest::owner_fact("Srini is allergic to peanuts", 1_700_000_000.0);
    by_tool.kind = "health".to_string();
    by_tool.status = "tentative".to_string();
    by_tool.source = Some("tool".to_string());
    by_tool.trust = Some("agent".to_string());
    store.remember(&by_tool).unwrap();
    store
        .remember(&stick_core::MemoryWriteRequest::owner_fact("Srini is allergic to peanuts", 1_700_000_010.0))
        .unwrap();
    let live = store.memory_all_live(50).unwrap();
    let peanuts: Vec<_> = live.iter().filter(|m| m.text.contains("peanuts")).collect();
    assert_eq!(peanuts.len(), 1, "{peanuts:?}");
    assert_eq!(peanuts[0].status, "confirmed", "his own words confirm it");
}

/// Seen in a sandbox run: one saved line held her birthday and her pottery;
/// "forget that she loves pottery" cut the birthday out of an old reply too.
#[test]
fn forgetting_part_of_a_fact_leaves_the_rest_where_it_was_said() {
    let store = SqliteStore::open(folder("forget-part")).unwrap();
    say(&store, "assistant", "She's your sister, her birthday's 14 March, and she loves pottery.", 1_700_000_001.0);
    store
        .remember(&stick_core::MemoryWriteRequest::owner_fact(
            "His sister Meera's birthday is 14 March, and she loves pottery",
            1_700_000_003.0,
        ))
        .unwrap();
    store.memory_forget("she loves pottery", 1_700_000_100.0).unwrap();
    let all = store.history("chat", 10).unwrap().into_iter().map(|h| h.content).collect::<Vec<_>>().join(" | ");
    assert!(!all.contains("pottery"), "{all}");
    assert!(all.contains("14 March"), "the birthday was cut too: {all}");
}
