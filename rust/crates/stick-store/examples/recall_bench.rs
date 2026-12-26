//! How often search finds the messages that hold an answer, on two public
//! long-memory benchmarks. Needs the data files; nothing is downloaded.
//!
//!   cargo run --release -p stick-store --example recall_bench -- \
//!       longmemeval longmemeval_s_cleaned.json [every-nth [from]]
//!   cargo run --release -p stick-store --example recall_bench -- \
//!       locomo locomo10.json
//!
//! RECALL_ROOM=<characters> sizes the block the prompt gets (default 6000).
//! RECALL_MODEL=<folder> searches by meaning too. RECALL_DUMP=<file> writes
//! each question with what the prompt would be given, one JSON object a line.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write;
use std::path::PathBuf;

use serde_json::Value;
use stick_core::{dates, Store};
use stick_store::SqliteStore;

struct Case {
    kind: String,
    question: String,
    answer: String,
    now: f64,
    /// (session name, turn name, role, text, time) in the order said.
    turns: Vec<(String, String, String, String, f64)>,
    want_sessions: HashSet<String>,
    want_turns: HashSet<String>,
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

/// "2023/05/20 (Sat) 02:21"
fn lme_time(s: &str) -> f64 {
    let n: Vec<i64> = s
        .split(|c: char| !c.is_ascii_digit())
        .filter_map(|p| p.parse().ok())
        .collect();
    if n.len() < 5 {
        return 0.0;
    }
    (dates::days_from_civil(n[0], n[1] as u32, n[2] as u32) * 86_400 + n[3] * 3600 + n[4] * 60) as f64
}

fn longmemeval(data: &Value) -> Vec<Case> {
    let mut out = Vec::new();
    for q in data.as_array().into_iter().flatten() {
        let ids: Vec<String> = q["haystack_session_ids"].as_array().unwrap().iter().map(text).collect();
        let times: Vec<f64> = q["haystack_dates"].as_array().unwrap().iter().map(|d| lme_time(&text(d))).collect();
        let mut turns = Vec::new();
        let mut want_turns = HashSet::new();
        for (i, session) in q["haystack_sessions"].as_array().unwrap().iter().enumerate() {
            for (j, t) in session.as_array().unwrap().iter().enumerate() {
                let name = format!("{}#{j}", ids[i]);
                if t["has_answer"].as_bool() == Some(true) {
                    want_turns.insert(name.clone());
                }
                turns.push((ids[i].clone(), name, text(&t["role"]), text(&t["content"]), times[i] + j as f64));
            }
        }
        turns.sort_by(|a, b| a.4.total_cmp(&b.4));
        let abstain = text(&q["question_id"]).ends_with("_abs");
        if abstain {
            continue;
        }
        out.push(Case {
            kind: text(&q["question_type"]),
            question: text(&q["question"]),
            answer: q["answer"].as_str().map_or_else(|| q["answer"].to_string(), str::to_string),
            now: lme_time(&text(&q["question_date"])),
            turns,
            want_sessions: q["answer_session_ids"].as_array().unwrap().iter().map(text).collect(),
            want_turns,
        });
    }
    out
}

fn locomo(data: &Value) -> Vec<Case> {
    let mut out = Vec::new();
    for c in data.as_array().into_iter().flatten() {
        let conv = &c["conversation"];
        let mut turns = Vec::new();
        for n in 1.. {
            let Some(session) = conv[format!("session_{n}")].as_array() else {
                break;
            };
            // Sessions are in order; the exact clock does not matter here.
            let day = 1_672_531_200.0 + n as f64 * 86_400.0;
            for (j, t) in session.iter().enumerate() {
                let said = format!("{}: {}", text(&t["speaker"]), text(&t["text"]));
                turns.push((format!("D{n}"), text(&t["dia_id"]), "user".to_string(), said, day + j as f64));
            }
        }
        for qa in c["qa"].as_array().into_iter().flatten() {
            // Category 5 asks about things that were never said.
            if qa["category"].as_i64() == Some(5) {
                continue;
            }
            let want: HashSet<String> = qa["evidence"].as_array().into_iter().flatten().map(text).collect();
            if want.is_empty() {
                continue;
            }
            out.push(Case {
                kind: format!("category {}", qa["category"]),
                question: text(&qa["question"]),
                answer: qa["answer"].as_str().map_or_else(|| qa["answer"].to_string(), str::to_string),
                now: 1_700_000_000.0,
                turns: turns.clone(),
                want_sessions: want.iter().filter_map(|d| d.split(':').next()).map(str::to_string).collect(),
                want_turns: want,
            });
        }
    }
    out
}

#[derive(Default)]
struct Score {
    cases: usize,
    any: [usize; 3],
    all: [usize; 3],
    turns: f64,
    /// Questions whose every evidence turn is in the block the prompt gets.
    told: usize,
    block_chars: usize,
}

const KS: [usize; 3] = [1, 5, 10];

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (Some(kind), Some(path)) = (args.get(1), args.get(2)) else {
        eprintln!("usage: recall_bench longmemeval|locomo FILE [every-nth]");
        std::process::exit(2);
    };
    let every = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(1).max(1);
    let data: Value = serde_json::from_slice(&std::fs::read(path).expect("data file")).expect("json");
    let skip: usize = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(0);
    let all = match kind.as_str() {
        "longmemeval" => longmemeval(&data),
        "locomo" => locomo(&data),
        other => panic!("unknown benchmark {other}"),
    };
    drop(data);
    let cases: Vec<Case> = all.into_iter().skip(skip).step_by(every).collect();
    let model = std::env::var("RECALL_MODEL").ok();

    let mut dump = std::env::var("RECALL_DUMP")
        .ok()
        .map(|path| std::fs::File::create(path).expect("dump file"));
    let room = std::env::var("RECALL_ROOM")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(stick_core::traits::RECALL_ROOM);
    let base = PathBuf::from("/dev/shm").join(format!("stick-bench-{}", std::process::id()));
    let mut scores: BTreeMap<String, Score> = BTreeMap::new();
    let mut loaded: Option<(Vec<(String, String)>, SqliteStore, HashMap<i64, String>)> = None;
    let started = std::time::Instant::now();
    for (n, case) in cases.iter().enumerate() {
        let key: Vec<(String, String)> = case.turns.iter().map(|t| (t.0.clone(), t.1.clone())).collect();
        if loaded.as_ref().map(|l| &l.0) != Some(&key) {
            loaded.take();
            let _ = std::fs::remove_dir_all(&base);
            let store = SqliteStore::open(&base).expect("store");
            if let Some(dir) = &model {
                store.load_recall_model(std::path::Path::new(dir)).expect("model");
            }
            let mut by_id = HashMap::new();
            for (_, turn, role, said, ts) in &case.turns {
                if let Ok(Some(id)) = store.add_message("chat", role, said, None, *ts) {
                    by_id.insert(id, turn.clone());
                }
            }
            loaded = Some((key, store, by_id));
        }
        let (_, store, by_id) = loaded.as_ref().unwrap();
        let found: Vec<String> = store
            .passages(&case.question, 20, 0)
            .expect("search")
            .iter()
            .filter_map(|p| by_id.get(&p.message_id).cloned())
            .collect();
        // For judging answers from outside: what the prompt would be given.
        if let Some(out) = dump.as_mut() {
            let line = serde_json::json!({
                "kind": case.kind, "question": case.question, "now": case.now,
                "answer": case.answer, "block": store.past(&case.question, 0, room).expect("past"),
            });
            writeln!(out, "{line}").expect("write");
        }

        // The session a turn belongs to is its name up to '#' or ':'.
        let session = |t: &str| t.split(['#', ':']).next().unwrap_or("").to_string();
        let mut ranked: Vec<String> = Vec::new();
        for t in &found {
            let s = session(t);
            if !ranked.contains(&s) {
                ranked.push(s);
            }
        }
        let score = scores.entry(case.kind.clone()).or_default();
        score.cases += 1;
        for (i, k) in KS.iter().enumerate() {
            let top: HashSet<&String> = ranked.iter().take(*k).collect();
            let hit = case.want_sessions.iter().filter(|s| top.contains(s)).count();
            score.any[i] += usize::from(hit > 0);
            score.all[i] += usize::from(hit == case.want_sessions.len());
        }
        if !case.want_turns.is_empty() {
            let got = found.iter().take(10).filter(|t| case.want_turns.contains(*t)).count();
            score.turns += got as f64 / case.want_turns.len() as f64;
        }
        if !case.want_turns.is_empty() {
            let flat = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
            let block = store.past(&case.question, 0, room).expect("past");
            score.block_chars += block.chars().count();
            let lines: Vec<String> = block
                .split("\n- [")
                .filter_map(|l| l.split_once("] ").map(|p| flat(p.1)))
                .collect();
            let all = case.turns.iter().filter(|t| case.want_turns.contains(&t.1)).all(|t| {
                let said = flat(&t.3);
                lines.iter().any(|l| !l.is_empty() && said.contains(l.as_str()))
            });
            score.told += usize::from(all);
        }
        if n % 100 == 99 {
            eprintln!("{} of {} ({:.0}s)", n + 1, cases.len(), started.elapsed().as_secs_f64());
        }
    }
    let _ = std::fs::remove_dir_all(&base);

    println!("{kind}: {} questions, % with an evidence session in the top k (any / all)", cases.len());
    println!("{:<28}{:>5}{:>13}{:>13}{:>13}{:>12}", "", "n", "k=1", "k=5", "k=10", "turns@10");
    println!("(last two columns: % with all the evidence in the prompt block, and its size in characters)");
    let mut total = Score::default();
    for (name, s) in &scores {
        row(name, s);
        total.cases += s.cases;
        total.turns += s.turns;
        total.told += s.told;
        total.block_chars += s.block_chars;
        for i in 0..3 {
            total.any[i] += s.any[i];
            total.all[i] += s.all[i];
        }
    }
    row("TOTAL", &total);
}

fn row(name: &str, s: &Score) {
    let pct = |n: usize| 100.0 * n as f64 / s.cases.max(1) as f64;
    print!("{name:<28}{:>5}", s.cases);
    for i in 0..3 {
        print!("{:>7.1}/{:<5.1}", pct(s.any[i]), pct(s.all[i]));
    }
    println!("{:>9.1}{:>8.1}{:>8}", 100.0 * s.turns / s.cases.max(1) as f64, pct(s.told), s.block_chars / s.cases.max(1));
}
