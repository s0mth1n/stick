//! Pure behavioral guards for Phase 2 (`VISION.md` Conversation, Delegation,
//! Outcomes, repeat prevention, reply quality bounce, overlap-based steering,
//! redirect/resume parsing, glob tool deny, and visible-text scrubbing).

use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use stick_core::{Store, TaskRow};

pub const ASK_MARKER: &str = "⟦ask⟧";

const BROWSER_READS: &[&str] =
    &["browser_state", "browser_links", "browser_screenshot", "browser_tabs", "browser_downloads"];

const PHONE_READS: &[&str] = &["phone_tree", "phone_screenshot", "phone_ping", "phone_read_list"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskStatusTag {
    Done,
    Partial,
    Blocked,
    Failed,
}

impl TaskStatusTag {
    pub fn as_str(self) -> &'static str {
        match self {
            TaskStatusTag::Done => "done",
            TaskStatusTag::Partial => "partial",
            TaskStatusTag::Blocked => "blocked",
            TaskStatusTag::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepeatVerdict {
    Allow,
    AlreadyRan(String),
    Block(String),
}

/// "remind me <time> to <thing>" with one clear time ahead: the time as he
/// said it and the thing. Anything less plain is left to the model.
pub fn plain_reminder(text: &str, now: f64, tz: &str) -> Option<(String, String)> {
    static REPEATS: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static TIMED: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static OTHER_DAY: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static ASK: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let repeats = REPEATS
        .get_or_init(|| regex::Regex::new(r"(?i)\b(every|everyday|daily|each|weekly|monthly|yearly)\b").unwrap());
    let timed =
        TIMED.get_or_init(|| regex::Regex::new(r"(?i)\d\s*(am|pm)\b|\d:\d\d|^(in|at)\s|\b(noon|midnight)\b").unwrap());
    let other_day = OTHER_DAY.get_or_init(|| {
        regex::Regex::new(
            r"(?i)\b(today|tonight|tomorrow|monday|tuesday|wednesday|thursday|friday|saturday|sunday|next week|\d\s*(am|pm)|\d:\d\d)\b",
        )
        .unwrap()
    });
    let ask = ASK.get_or_init(|| {
        regex::Regex::new(
            r"(?i)^\s*(?:(?:hey|ok|okay|and|please|pls|plz|can you|could you|will you|stick)[\s,]+)*remind me(?:\s+please)?(?:\s+(?:to|that|about|of))?\s+(.+?)[\s.!?]*$",
        )
        .unwrap()
    });
    let words: Vec<&str> = text.split_whitespace().collect();
    if words.len() > 60 || repeats.is_match(text) {
        return None;
    }
    // The longest stretch that reads as a time, so "tomorrow at 9am" is not "at 9am".
    for len in (1..=words.len().min(6)).rev() {
        for start in 0..=words.len() - len {
            let phrase = words[start..start + len].join(" ");
            let phrase = phrase.trim_end_matches([',', '.', '!', '?']);
            if !timed.is_match(phrase) {
                continue;
            }
            let Some(stick_core::dates::ParsedWhen::Once(due)) = stick_core::dates::parse_when_simple(phrase, now, tz)
            else {
                continue;
            };
            // The parser reads past words it has no use for; a shorter stretch
            // giving the same time means these were not part of it.
            let shorter = words[start..start + len - 1].join(" ");
            let same = matches!(
                stick_core::dates::parse_when_simple(&shorter, now, tz),
                Some(stick_core::dates::ParsedWhen::Once(t)) if (t - due).abs() < 1.0
            );
            if due <= now || same {
                continue;
            }
            let mut rest = words[..start].to_vec();
            if rest.last().is_some_and(|w| w.eq_ignore_ascii_case("on")) {
                rest.pop();
            }
            rest.extend_from_slice(&words[start + len..]);
            let rest = rest.join(" ");
            let Some(what) = ask.captures(&rest).and_then(|c| c.get(1)) else {
                continue;
            };
            let what = what.as_str().trim();
            let unclear =
                what.is_empty() || other_day.is_match(what) || what.to_ascii_lowercase().contains("remind me");
            return (!unclear).then(|| (phrase.to_string(), what.to_string()));
        }
    }
    None
}

/// The address in a message that asks for the page behind it to be read.
pub fn link_to_read(text: &str) -> Option<String> {
    static ASK: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static URL: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let ask = ASK.get_or_init(|| {
        regex::Regex::new(
            r"(?i)\b(open|read|visit|title|check|look at|go to|summari[sz]e|fetch|explain|gist|tl;?dr)\b|\bwhat does\b.*\bsay\b|\bwhat(?:'s| is)\s+(?:on|at|in|this|that)\b|\btell me (?:about|what)\b",
        )
        .unwrap()
    });
    static KEEP: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    // Passing a link on or keeping it for later is not a request to read it.
    let keep = KEEP.get_or_init(|| regex::Regex::new(r"(?i)\b(remind|save|bookmark|send|share|forward)\b").unwrap());
    let url = URL.get_or_init(|| regex::Regex::new(r#"https?://[^\s<>"')]+"#).unwrap());
    let found = url.find(text)?.as_str();
    // The verb has to be in his words, not inside the address.
    let words = url.replace_all(text, " ");
    (ask.is_match(&words) && !keep.is_match(&words))
        .then(|| found.trim_end_matches(['.', ',', ';', ':', '!', '?']).to_string())
}

/// Tools that change files in the work folder.
const FILE_WRITES: &[&str] = &[
    "write_file",
    "edit_file",
    "append_file",
    "apply_patch",
    "code_patch",
    "edit_set",
    "delete_file",
    "shell",
    "code_exec",
];

#[cfg(test)]
mod file_epoch_tests {
    use super::*;

    #[test]
    fn finishing_a_file_again_after_it_changed_is_not_a_repeat() {
        let mut g = RepeatGuard::new();
        let done = r#"{"path":"tips.md"}"#;
        assert!(matches!(g.check_before_call("file_done", done), RepeatVerdict::Allow));
        g.record_outcome("file_done", done, true);
        assert!(
            matches!(g.check_before_call("file_done", done), RepeatVerdict::AlreadyRan(_)),
            "no change, so a repeat"
        );
        g.record_outcome("write_file", r#"{"path":"tips.md","content":"7 tips"}"#, true);
        assert!(matches!(g.check_before_call("file_done", done), RepeatVerdict::Allow), "the file changed");
        let w = r#"{"path":"a.md","content":"x"}"#;
        g.record_outcome("write_file", w, true);
        assert!(
            matches!(g.check_before_call("write_file", w), RepeatVerdict::AlreadyRan(_)),
            "the same write twice is still a repeat"
        );
    }
}

/// Per-run repeat guard matching `backend/stick/plan.py` and
/// `tests/test_the_same_call_twice_already_ran.py` (VISION V69).
///
/// Only *successful* calls are recorded as already ran so errored calls can
/// retry (`test_error_retry_is_not_a_stuck_repeat`). A 2nd call to the same
/// tool+args returns `"already ran"` without executing; a 3rd returns
/// `"Repeated call blocked."` and cuts the loop to the final report.
#[derive(Debug, Default)]
pub struct RepeatGuard {
    succeeded: HashMap<String, usize>,
    page_epoch: usize,
    /// Moves on each wait, so looking again afterwards is a new call.
    wait_epoch: usize,
    /// Moves on each change to the work folder, so finishing, checking or
    /// reading a file again after it changed is a new call. A sandbox run had
    /// file_done refused as a repeat after the file was rewritten.
    file_epoch: usize,
    pub repeat_broken: bool,
    pub last_repeated_tool: Option<String>,
}

impl RepeatGuard {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn key(&self, name: &str, raw_args: &str) -> String {
        let canon = canonical_json(raw_args);
        if name.starts_with("browser_") || name.starts_with("phone_") {
            format!("{name}:{canon}@{}", self.page_epoch)
        } else if passes_time(name, raw_args) == Some(false) {
            format!("{name}:{canon}@w{}", self.wait_epoch)
        } else if FILE_WRITES.contains(&name) {
            format!("{name}:{canon}")
        } else {
            format!("{name}:{canon}@f{}", self.file_epoch)
        }
    }

    pub fn check_before_call(&mut self, name: &str, raw_args: &str) -> RepeatVerdict {
        // Waiting again for something slow is not being stuck; the step and
        // time limits still end a run that only ever waits.
        if passes_time(name, raw_args) == Some(true) {
            return RepeatVerdict::Allow;
        }
        let k = self.key(name, raw_args);
        match self.succeeded.get_mut(&k) {
            None => RepeatVerdict::Allow,
            Some(repeats) if *repeats == 0 => {
                *repeats = 1;
                self.last_repeated_tool = Some(name.to_string());
                RepeatVerdict::AlreadyRan(format!(
                    "You already ran this exact call ({name}). Use the result you already got or pick a different step."
                ))
            }
            Some(repeats) => {
                *repeats += 1;
                self.repeat_broken = true;
                self.last_repeated_tool = Some(name.to_string());
                RepeatVerdict::Block("Repeated call blocked.".to_string())
            }
        }
    }

    pub fn record_outcome(&mut self, name: &str, raw_args: &str, ok: bool) {
        if !ok {
            return;
        }
        if passes_time(name, raw_args) == Some(true) {
            self.wait_epoch += 1;
            return;
        }
        let k = self.key(name, raw_args);
        self.succeeded.entry(k).or_insert(0);
        if FILE_WRITES.contains(&name) {
            self.file_epoch += 1;
        }
        if name.starts_with("browser_") && !BROWSER_READS.contains(&name) {
            self.page_epoch += 1;
        } else if name.starts_with("phone_") && !PHONE_READS.contains(&name) {
            self.page_epoch += 1;
        }
    }
}

/// A shell command that only waits and looks: `Some(true)` when it sleeps,
/// `Some(false)` when it only looks, `None` for anything that does more.
fn passes_time(name: &str, raw_args: &str) -> Option<bool> {
    if name != "shell" {
        return None;
    }
    let args: Value = serde_json::from_str(raw_args).ok()?;
    let mut cmd = args.get("command")?.as_str()?.to_string();
    for harmless in ["2>&1", "2>/dev/null", ">/dev/null", "&>/dev/null"] {
        cmd = cmd.replace(harmless, " ");
    }
    if cmd.contains('>') || cmd.contains('`') || cmd.contains("$(") {
        return None;
    }
    let mut sleeps = false;
    let mut looks = false;
    for part in cmd.split([';', '&', '|', '\n']) {
        let word =
            part.split_whitespace().find(|w| !matches!(*w, "while" | "until" | "do" | "then" | "if" | "else" | "!"));
        match word {
            None | Some("done" | "fi") => {}
            Some("sleep" | "wait") => sleeps = true,
            Some(
                "cat" | "ls" | "ps" | "tail" | "head" | "pgrep" | "jobs" | "date" | "echo" | "printf" | "grep" | "stat"
                | "wc" | "test" | "[" | "true" | "false" | ":" | "pwd" | "cd",
            ) => looks = true,
            Some(_) => return None,
        }
    }
    (sleeps || looks).then_some(sleeps)
}

/// Canonicalize JSON arguments so object key order does not defeat RepeatGuard.
pub fn canonical_json(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "{}".to_string();
    }
    match serde_json::from_str::<Value>(trimmed) {
        Ok(v) => sort_json(&v).to_string(),
        Err(_) => trimmed.to_string(),
    }
}

fn sort_json(v: &Value) -> Value {
    match v {
        Value::Object(map) => {
            let sorted: BTreeMap<&String, Value> = map.iter().map(|(k, val)| (k, sort_json(val))).collect();
            let mut out = Map::new();
            for (k, val) in sorted {
                out.insert(k.clone(), val);
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(sort_json).collect()),
        other => other.clone(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BounceReason {
    Empty,
    EmptyOrEmoji,
    BareAck,
    PromiseOnly,
}

impl BounceReason {
    pub fn description(self) -> &'static str {
        match self {
            BounceReason::Empty => "the reply came back empty",
            BounceReason::EmptyOrEmoji => "the reply had no words, only symbols or emoji",
            BounceReason::BareAck => "the reply was only a bare acknowledgement with no result",
            BounceReason::PromiseOnly => "the reply was only a promise with no figure, completed action, or reason",
        }
    }

    /// The same, as he would read it.
    pub fn plain(self) -> &'static str {
        match self {
            BounceReason::Empty | BounceReason::EmptyOrEmoji => "the model gave me no words",
            BounceReason::BareAck => "the model only said OK",
            BounceReason::PromiseOnly => "the model only said it would do something, without doing it",
        }
    }

    pub fn bounce_prompt(self) -> String {
        format!(
            "Your last reply cannot be sent because {}. Answer again with something usable: a concrete figure, the completed action, a clarifying question if needed, or the exact reason it could not be done.",
            self.description()
        )
    }
}

/// Strip standalone `STATUS: DONE | PARTIAL | BLOCKED | FAILED` lines from a
/// worker reply. Keeps a meaningful trailing note on `PARTIAL` as
/// `Unfinished: <note>.` (#254) and keeps notes on `BLOCKED`/`FAILED`.
pub fn strip_status_line(text: &str) -> (Option<TaskStatusTag>, String) {
    static STATUS_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static NOTE_EMPTY: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static ALPHA_WORD: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let status_re = STATUS_RE.get_or_init(|| {
        regex::Regex::new(
            r"(?i)^STATUS\s*:\s*(DONE|PARTIAL|BLOCKED|FAILED)(?:\s*\.?\s*$|\s*[\-:;\u{2013}\u{2014}(]\s*(.*)$)",
        )
        .unwrap()
    });
    let note_empty = NOTE_EMPTY.get_or_init(|| {
        regex::Regex::new(
            r"(?i)^(?:(?:see|as)\s+(?:noted\s+|stated\s+|described\s+)?(?:above|below)|(?:see|in)\s+(?:the\s+)?(?:report|answer|notes?)|(?:part\s+of\s+this\s+is\s+)?(?:unfinished|incomplete|partial(?:ly\s+done)?|not\s+(?:done|finished)))(?:\s+for\s+details)?$",
        )
        .unwrap()
    });
    let alpha_word = ALPHA_WORD.get_or_init(|| regex::Regex::new(r"[A-Za-z]{2,}").unwrap());
    let mut tag = None;
    let mut kept = Vec::new();
    let mut trailing_note: Option<(TaskStatusTag, String)> = None;
    // "File sleeping_tips.docx created. STATUS: DONE" on one line reached
    // him whole on the free model: a tag at the very end of a line is cut too.
    static TAIL_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let tail_re = TAIL_RE
        .get_or_init(|| regex::Regex::new(r"(?i)\s+STATUS\s*:\s*(DONE|PARTIAL|BLOCKED|FAILED)\s*\.?\s*$").unwrap());
    let mut tails = Vec::new();
    for line in text.lines() {
        if let Some(cap) = tail_re.captures(line) {
            let at = cap.get(0).map_or(line.len(), |m| m.start());
            tails.push(format!("{}\nSTATUS: {}", &line[..at], &cap[1]));
        } else {
            tails.push(line.to_string());
        }
    }
    let text = tails.join("\n");
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(cap) = status_re.captures(trimmed) {
            let t = match cap[1].to_ascii_uppercase().as_str() {
                "DONE" => TaskStatusTag::Done,
                "PARTIAL" => TaskStatusTag::Partial,
                "BLOCKED" => TaskStatusTag::Blocked,
                _ => TaskStatusTag::Failed,
            };
            tag = Some(t);
            if let Some(m) = cap.get(2) {
                let note = m
                    .as_str()
                    .trim_matches(|c: char| {
                        matches!(c, ' ' | '\t' | '-' | ':' | ';' | ',' | '.' | '(' | ')' | '\u{2013}' | '\u{2014}')
                    })
                    .to_string();
                if !note.is_empty() {
                    trailing_note = Some((t, note));
                }
            }
            continue;
        }
        kept.push(line);
    }
    let mut rest = kept.join("\n").trim().to_string();
    if let Some((t, note)) = trailing_note {
        let rest_low = rest.to_ascii_lowercase();
        let note_low = note.to_ascii_lowercase();
        if !rest_low.contains(&note_low) {
            match t {
                TaskStatusTag::Partial => {
                    if alpha_word.find_iter(&note).count() >= 2 && !note_empty.is_match(&note) {
                        let line = format!("Unfinished: {note}.");
                        rest = if rest.is_empty() { line } else { format!("{rest}\n{line}") };
                    }
                }
                TaskStatusTag::Blocked | TaskStatusTag::Failed => {
                    rest = if rest.is_empty() { note } else { format!("{rest}\n{note}") };
                }
                TaskStatusTag::Done => {}
            }
        }
    }
    (tag, rest)
}

/// True when `"cancel ... tonight / tomorrow / on friday"` names no job word,
/// so with reminders or schedules on the books it is a calendar change (#455).
pub fn is_cancel_dated(text: &str) -> bool {
    static JOB_WORD: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static DATED: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let job_re = JOB_WORD.get_or_init(|| regex::Regex::new(r"(?i)\b(?:task|job|run|research|search)\b").unwrap());
    if job_re.is_match(text) {
        return false;
    }
    let dated_re = DATED.get_or_init(|| {
        regex::Regex::new(
            r"(?i)^\s*(?:(?:please|ok|okay|hey)[,. ]+)?cancel\b[^.?!\n]*\b(?:tonight|today|tomorrow|this\s+(?:morning|afternoon|evening|week)|(?:next\s+)?(?:week|monday|tuesday|wednesday|thursday|friday|saturday|sunday))(?:'s)?\b[^?]{0,30}$",
        )
        .unwrap()
    });
    dated_re.is_match(text)
}

/// Did he ask to be reminded? A cue word, or a time together with something
/// to do ("6pm call mom"), or a short answer to my own question about one. A
/// thing merely happening on a date is a fact, not a request.
pub fn reminder_asked(text: &str, i_last_said: &str) -> bool {
    static CUE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static WHEN: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static DO: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let cue = CUE.get_or_init(|| {
        regex::Regex::new(r"(?i)\b(?:remind(?:er|ers)?|nudge|alarm|alert me|ping me|wake me|check back|check in with me|follow up with me|don'?t let me forget|do not let me forget|make sure i|yaad\s+(?:dil|kar)\w*)\b|याद")
            .expect("fixed pattern")
    });
    let when = WHEN.get_or_init(|| {
        regex::Regex::new(r"(?i)\b(?:at\s+\d{1,2}(?::\d{2})?|\d{1,2}(?::\d{2})?\s*(?:am|pm)|in\s+\d+\s*(?:min|minute|hour|hr|day|week)s?|tomorrow|tmrw|tmr|tonight|this evening|this morning|next week)\b")
            .expect("fixed pattern")
    });
    let action = DO
        .get_or_init(|| regex::Regex::new(r"(?i)\b(?:call|tell me|ping|text me|message me)\b").expect("fixed pattern"));
    cue.is_match(text)
        || misspelt_remind_me(text)
        || (!text.contains('?') && when.is_match(text) && action.is_match(text))
        || (text.split_whitespace().count() <= 12 && cue.is_match(i_last_said))
}

/// "remnd me", "remid me", "rmind me": a typed "remind me" with a letter or
/// two off. Only before "me", so "remain" or "rewind" in a sentence are not it.
fn misspelt_remind_me(text: &str) -> bool {
    fn dist(a: &str, b: &str) -> usize {
        let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
        let mut row: Vec<usize> = (0..=b.len()).collect();
        for i in 1..=a.len() {
            let mut prev = row[0];
            row[0] = i;
            for j in 1..=b.len() {
                let cur = row[j];
                row[j] = (row[j] + 1).min(row[j - 1] + 1).min(prev + usize::from(a[i - 1] != b[j - 1]));
                prev = cur;
            }
        }
        row[b.len()]
    }
    let words: Vec<String> = text
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect();
    words.windows(2).any(|w| {
        let first = w[0].as_str();
        w[1] == "me"
            && first.starts_with('r')
            && (4..=8).contains(&first.chars().count())
            && !matches!(first, "remain" | "rewind" | "remand" | "rename" | "remove" | "resend" | "reload" | "reset")
            && dist(first, "remind") <= 2
    })
}

/// True when the model echoed a `"Queued: <his words>"` or `"Queued: ... Running:"`
/// notice instead of handling the live turn (#557).
pub fn echoes_queue_notice(reply: &str, asked: &str) -> bool {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static RUN: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r"(?is)^\W*queued:\s*(.*)$").unwrap());
    let run = RUN.get_or_init(|| regex::Regex::new(r"(?i)\.\s+running\b\s*(?::|\.?\s*$)").unwrap());
    let Some(cap) = re.captures(reply.trim()) else {
        return false;
    };
    let body = &cap[1];
    if run.is_match(body) {
        return true;
    }
    let compact =
        |s: &str| -> String { s.chars().filter(|c| c.is_alphanumeric()).flat_map(|c| c.to_lowercase()).collect() };
    let said: String = compact(asked).chars().take(40).collect();
    let got = compact(body);
    !said.is_empty() && if said.chars().count() >= 8 { got.starts_with(&said) } else { got == said }
}

/// Check the clause carrying the reminder ask for a backwards offset
/// (`in -3 minutes`), a past day (`yesterday at 5`), or a day with no clock
/// (`remind me to call Sam tomorrow`). Returns the plain-word question to ask
/// instead of writing a row (main 12-21).
pub fn reminder_time_refusal(owner_text: &str) -> Option<String> {
    static CLAUSE_SPLIT: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static ASK_CUE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static CLOCK_OR_PART: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static DAY_WORD: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static NEG_OFF: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static POS_REL: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static PAST_DAY: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static PREP_BEFORE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static CUE_LEAD: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static TIMED_AFTER: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();

    let t = owner_text.trim();
    if t.is_empty() {
        return None;
    }
    let split_re = CLAUSE_SPLIT.get_or_init(|| regex::Regex::new(r"[,;.!?\n]+").unwrap());
    let cue_re = ASK_CUE.get_or_init(|| {
        regex::Regex::new(
            r"(?i)\b(?:remind|reminders?|schedule[sd]?|scheduling|follow[ -]?up|check back|ping me|nudge|wake me|don'?t let me forget)\b",
        )
        .unwrap()
    });
    let clock_re = CLOCK_OR_PART.get_or_init(|| {
        regex::Regex::new(
            r"(?i)(?:\b\d{1,2}\s*[:.]\s*\d{2}\s*(?:am|pm)?\b|\b\d{1,2}(?:[:.]\d{2})?\s*(?:am\b|pm\b|a\.m\.|p\.m\.|o'?clock\b|h(?:rs?|ours)?\b)|\b\d{3,4}\s*(?:h|hrs?|hours)\b|\b(?:at|by|around|about)\s+(?:\d{1,2}|one|two|three|four|five|six|seven|eight|nine|ten|eleven|twelve|half past|quarter (?:past|to))\b|\b(?:noon|midday|midnight|morning|afternoon|evening|night|tonight|lunch|lunchtime|dinner|dinnertime|supper|breakfast|bedtime|eod|end of (?:the )?day|first thing)\b)",
        )
        .unwrap()
    });
    let day_re = DAY_WORD.get_or_init(|| {
        regex::Regex::new(
            r"(?i)\b(day after tomorrow|tomorrow|today|next week|(?:mon|tues|wednes|thurs|fri|satur|sun)day)\b",
        )
        .unwrap()
    });
    let neg_re = NEG_OFF.get_or_init(|| {
        regex::Regex::new(r"(?i)(?:^|[\s,])(?:in|after)\s+-\s*(\d+)\s*(minute|min|hour|hr|day)s?\b").unwrap()
    });
    let pos_re = POS_REL.get_or_init(|| {
        regex::Regex::new(
            r"(?i)(?:^|[\s,])(?:in|after)\s+(?:another\s+)?(?:\d+(?:\.\d+)?|half an?|a few|a couple(?: of)?|an?|one|two|three|four|five|six|seven|eight|nine|ten|eleven|twelve|fifteen|twenty|thirty|forty|fifty|half|couple)\s*(?:more\s+)?(?:minute|min|hour|hr|day|week)s?\b",
        )
        .unwrap()
    });
    let past_re = PAST_DAY.get_or_init(|| {
        regex::Regex::new(
            r"(?i)\b(yesterday|the day before yesterday|last\s+(?:night|monday|tuesday|wednesday|thursday|friday|saturday|sunday|week))\b",
        )
        .unwrap()
    });
    let prep_re =
        PREP_BEFORE.get_or_init(|| regex::Regex::new(r"(?i)\b(?:about|since|from|of|on|in|for)\s*$").unwrap());
    let lead_re = CUE_LEAD.get_or_init(|| {
        regex::Regex::new(
            r"(?i)\b(?:remind (?:me|us)|reminder|ping me|nudge me|follow up|check back|wake me)(?:\s+(?:for|on))?$",
        )
        .unwrap()
    });
    let timed_re = TIMED_AFTER.get_or_init(|| {
        regex::Regex::new(
            r"(?i)^\s*,?\s*(?:at|by|around|about)\b|^\s*\d|^\s*(?:morning|afternoon|evening|night|noon|midnight)\b",
        )
        .unwrap()
    });

    let clause = split_re.split(t).map(str::trim).find(|p| !p.is_empty() && cue_re.is_match(p)).unwrap_or(t);
    let scoped = if clause != t
        && (clock_re.is_match(clause)
            || day_re.is_match(clause)
            || neg_re.is_match(clause)
            || pos_re.is_match(clause)
            || past_re.is_match(clause))
    {
        clause
    } else {
        t
    };

    for m in past_re.find_iter(scoped) {
        let before = scoped[..m.start()].trim_end();
        let after = &scoped[m.end()..];
        // "yesterday's report" is the thing to be reminded of, not when.
        if after.starts_with('\'') || after.starts_with('\u{2019}') {
            continue;
        }
        // It is the when if it stands where a time goes, or carries a clock.
        let opens = before.is_empty() || lead_re.is_match(before);
        let timed = timed_re.is_match(after) && !prep_re.is_match(before);
        if opens || timed {
            let said = m.as_str().to_ascii_lowercase();
            return Some(format!("{said} has passed - which day did you mean?"));
        }
    }

    if let Some(cap) = neg_re.captures(scoped) {
        let raw_n: u64 = cap[1].parse().unwrap_or(0);
        if raw_n > 0 {
            let raw_u = cap[2].to_ascii_lowercase();
            let (n, unit) = if (raw_u == "minute" || raw_u == "min") && raw_n % 60 == 0 {
                let h = raw_n / 60;
                (h, if h == 1 { "hour" } else { "hours" })
            } else if raw_u == "minute" || raw_u == "min" {
                (raw_n, if raw_n == 1 { "minute" } else { "minutes" })
            } else if raw_u == "hour" || raw_u == "hr" {
                (raw_n, if raw_n == 1 { "hour" } else { "hours" })
            } else {
                (raw_n, if raw_n == 1 { "day" } else { "days" })
            };
            return Some(format!("in -{n} {unit} has passed - did you mean in {n} {unit}?"));
        }
    }

    // A clock said anywhere in the message counts: "remind me tomorrow, 9am".
    // Without a reminder being asked for there is nothing to hold back.
    if cue_re.is_match(t) && !clock_re.is_match(t) && !pos_re.is_match(scoped) {
        if let Some(cap) = day_re.captures(scoped) {
            let d = cap[1].to_ascii_lowercase();
            return Some(format!(
                "What time {d} should I remind you? Say it and I'll set it - I have not set anything yet."
            ));
        }
    }
    None
}

/// True when the text is a real clarifying question for the owner (VISION V15, V86).
/// Delivered verbatim and never bounced.
pub fn is_clarifying_question(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.contains(ASK_MARKER) {
        return true;
    }
    let clean = trimmed.replace(ASK_MARKER, "").trim().to_string();
    if !clean.ends_with('?') {
        return false;
    }
    let word_count = clean.split_whitespace().filter(|w| w.chars().any(|c| c.is_alphanumeric())).count();
    word_count >= 2
}

/// Check VISION V12, V13, V15, V16 bounce rules on a reply.
///
/// - Empty / placeholder-only -> bounce once.
/// - Clarifying question -> NEVER bounced (V15, V86).
/// - Long prose (> 30 words) -> NEVER bounced (V12, V16, V87).
/// - Short reply (`<= 30` words): emoji-only, bare done/ack, or promise with no
///   figure, no completed action, and no reason -> bounce once.
pub fn needs_bounce(text: &str) -> Option<BounceReason> {
    let stripped = strip_placeholders(text).replace(ASK_MARKER, "");
    let trimmed = stripped.trim();
    if trimmed.is_empty() {
        return Some(BounceReason::Empty);
    }
    if is_clarifying_question(text) {
        return None;
    }
    let word_count = trimmed.split_whitespace().count();
    if word_count > 30 {
        return None;
    }
    if !trimmed.chars().any(|c| c.is_alphanumeric()) {
        return Some(BounceReason::EmptyOrEmoji);
    }
    let norm = normalize_words(trimmed);
    if is_bare_ack(&norm) {
        return Some(BounceReason::BareAck);
    }
    if has_promise_phrase(&norm) && !has_figure(trimmed) && !has_completed_action(&norm) && !has_reason_none(&norm) {
        return Some(BounceReason::PromiseOnly);
    }
    None
}

/// True when the reply holds at least one telling word of the title (four
/// letters or more, matched on its first five letters), enough to show which
/// job it means: "Writing up rust-tips.md" points at "Rust learning tips".
pub fn shares_a_word(reply_low: &str, title: &str) -> bool {
    let stem = |w: &str| w.chars().take(5).collect::<String>();
    let filler = ["file", "make", "made", "from", "into", "about", "with", "that", "this", "markdown", "page", "list"];
    let said: std::collections::HashSet<String> = reply_low
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() >= 4)
        .map(|w| stem(&w.to_lowercase()))
        .collect();
    title
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() >= 4 && !filler.contains(w))
        .any(|w| said.contains(&stem(w)))
}

/// The reply names a job when it holds most of the words of its title, in
/// any order or form ("Deleting the disk usage list now" names "Delete the
/// disk usage list file"). A sandbox run had a good reply replaced by the
/// template because it did not repeat the title word for word.
pub fn names_task(reply_low: &str, title: &str) -> bool {
    let stem = |w: &str| w.chars().take(5).collect::<String>();
    let filler = ["the", "and", "for", "with", "file", "make", "made", "from", "into", "about"];
    let said: std::collections::HashSet<String> = reply_low
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| stem(&w.to_lowercase()))
        .collect();
    let words: Vec<String> = title
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() >= 3 && !filler.contains(w))
        .map(stem)
        .collect();
    if words.is_empty() {
        return reply_low.contains(&title.to_lowercase());
    }
    let hit = words.iter().filter(|w| said.contains(*w)).count();
    hit * 3 >= words.len() * 2
}

/// The questions a reply asks him, in order, as one string; None when it
/// asks none.
pub fn questions_in(reply: &str) -> Option<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in reply.chars() {
        cur.push(ch);
        if matches!(ch, '.' | '!' | '?' | '\n') {
            let s = cur.trim();
            if ch == '?' && s.split_whitespace().count() >= 2 {
                out.push(s.to_string());
            }
            cur.clear();
        }
    }
    (!out.is_empty()).then(|| out.join(" "))
}

/// His message only thanks or signs off ("thanks, that's all for now"). A
/// short warm answer to it is right, and must not be bounced as an empty
/// acknowledgement or a bare promise (a sandbox run bounced "Anytime, I'll
/// be here").
pub fn is_sign_off(owner_text: &str) -> bool {
    let norm = normalize_words(owner_text);
    if norm.is_empty() || norm.split_whitespace().count() > 10 {
        return false;
    }
    let padded = format!(" {norm} ");
    let warm = [
        " thanks ",
        " thank you ",
        " thx ",
        " ty ",
        " cheers ",
        " bye ",
        " good night ",
        " gn ",
        " see you ",
        " later ",
        " that s all ",
        " thats all ",
        " all good ",
        " shukriya ",
        " dhanyavad ",
    ];
    let asks = [" can ", " could ", " what ", " how ", " why ", " when ", " please ", " remind ", " also "];
    warm.iter().any(|w| padded.contains(w)) && !asks.iter().any(|w| padded.contains(w)) && !owner_text.contains('?')
}

/// A reply that opens by saying a change was made. With no tool run on the
/// turn there is nothing behind it.
pub fn claims_a_change(text: &str) -> bool {
    let low = text.trim_start().to_ascii_lowercase().replace('\u{2019}', "'");
    let low = ["done", "got it", "sure", "okay", "ok"]
        .iter()
        .find_map(|p| low.strip_prefix(p))
        .map(|rest| rest.trim_start_matches([' ', ',', '.', '-', '!', '\u{2014}', '\u{2013}', ':']))
        .filter(|rest| !rest.is_empty())
        .unwrap_or(&low);
    let low = ["i've ", "i have ", "i "].iter().find_map(|p| low.strip_prefix(p)).unwrap_or(low);
    let verb = low.split(|c: char| !c.is_ascii_alphabetic()).next().unwrap_or("");
    matches!(verb, "added" | "cancelled" | "canceled" | "deleted" | "removed" | "moved" | "scheduled" | "marked")
        || ["reminder set", "completed the ", "completed your ", "backed up the ", "backed up your "]
            .iter()
            .any(|opening| low.starts_with(opening))
}

/// "I will schedule a reminder for you every Monday at 9 AM" as the whole
/// answer, with nothing scheduled: a promise of a step it could take now.
/// Questions and offers ("Should I...", "Want me to...", "if you like") are
/// not promises.
pub fn promises_a_reminder_now(text: &str) -> bool {
    text.replace('\u{2019}', "'").split(['.', '!', '\n', ';']).any(|sentence| {
        let low = sentence.to_lowercase();
        let low = low.trim();
        let offer = low.contains('?')
            || ["should i", "shall i", "want me to", "would you like", "if you", "once you", "let me know"]
                .iter()
                .any(|p| low.contains(p));
        let promise = ["i will ", "i'll ", "let me ", "i am going to ", "i'm going to "].iter().any(|who| {
            ["schedule", "set ", "set up", "add ", "create", "remind you"]
                .iter()
                .any(|v| low.contains(&format!("{who}{v}")))
        });
        let about = ["remind", "schedule", "every ", "alarm"].iter().any(|w| low.contains(w));
        promise && about && !offer
    })
}

/// "I will draft a short Word document ...", "I'll start this task now and
/// let you know when it's ready": a promise to make a file, said instead of
/// making it. On the free model both asks ended there, with no file and no
/// job started. Offers and questions are not promises.
pub fn promises_a_file_now(text: &str) -> bool {
    text.replace('\u{2019}', "'").split(['.', '!', '\n', ';']).any(|sentence| {
        let low = sentence.to_lowercase();
        let low = low.trim();
        let offer = low.contains('?')
            || ["should i", "shall i", "want me to", "would you like", "if you", "once you"]
                .iter()
                .any(|p| low.contains(p));
        let who = ["i will ", "i'll ", "let me ", "i am going to ", "i'm going to "];
        let made = who.iter().any(|w| {
            ["create", "draft", "make", "prepare", "write", "put together", "build", "generate"]
                .iter()
                .any(|v| low.contains(&format!("{w}{v}")))
        });
        let file = ["document", "doc ", "spreadsheet", "sheet", "excel", "pdf", "file", "slides", "presentation"]
            .iter()
            .any(|w| low.contains(w));
        let later = who
            .iter()
            .any(|w| low.contains(&format!("{w}start this task")) || low.contains(&format!("{w}start on it")))
            || low.contains("let you know when it's ready")
            || low.contains("let you know when it is ready");
        !offer && ((made && file) || later)
    })
}

/// Lines that are a tool call written out as text instead of made, such as
/// `file_done {"path": "three-tips-for-better-sleep.docx"}` or
/// `file_done:monthly-costs.xlsx`. On the free model a job's last message
/// held such a line and it went to him as part of the reply. Only a line that
/// starts with one of the given tool names, straight followed by `{`, `(` or
/// `:`, is taken out.
pub fn strip_tool_echo(text: &str, tools: &[String]) -> String {
    let kept: Vec<&str> = text
        .lines()
        .filter(|line| {
            let t = line.trim_start().trim_start_matches('`');
            // A note a tool added for the model ("note: This task changed 1
            // file; task_changes with action undo puts it back"), copied out.
            if t.to_ascii_lowercase().starts_with("note:") && tools.iter().any(|name| t.contains(name.as_str())) {
                return false;
            }
            !tools.iter().any(|name| {
                t.strip_prefix(name.as_str()).is_some_and(|rest| {
                    let rest = rest.trim_start();
                    rest.starts_with('{') || rest.starts_with('(') || rest.starts_with(':')
                })
            })
        })
        .collect();
    kept.join("\n")
}

/// His words name something he has to do or attend by a day or time: "my
/// rent is due on the 5th", "the passport appointment is Friday at 10",
/// "I need to submit the form by Monday". Hermes 1.1 and Nod offer a reminder
/// for such a thing without being asked, and set nothing until he agrees. A
/// question, an ask about reminders and a forward are not this.
pub fn names_a_deadline(text: &str) -> bool {
    static DUTY: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static WHEN: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let duty = DUTY.get_or_init(|| {
        regex::Regex::new(
            r"(?i)\b(due|deadline|expires?|expiring|appointment|interview|exam|renew(?:al)?|(?:have|need|got) to \w+|must \w+|submit|pay (?:the|my)|flight|check-?in)\b",
        )
        .unwrap()
    });
    let when = WHEN.get_or_init(|| {
        regex::Regex::new(
            r"(?i)\b(today|tonight|tomorrow|(?:on |by |this |next )?(?:mon|tues|wednes|thurs|fri|satur|sun)day|(?:on |by )?the \d{1,2}(?:st|nd|rd|th)|\d{1,2}(?:st|nd|rd|th)? (?:jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec)[a-z]*|(?:jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec)[a-z]* \d{1,2}|at \d{1,2}(?::\d{2})? ?(?:am|pm)?|end of (?:the )?(?:month|week))\b",
        )
        .unwrap()
    });
    let low = text.trim().to_lowercase();
    if low.is_empty() || low.ends_with('?') || low.contains("remind") || low.len() > 300 {
        return false;
    }
    duty.is_match(&low) && when.is_match(&low)
}

/// One kind of step he can ask to be asked about first: the tools it covers,
/// and how it reads in a sentence.
pub struct AskFirst {
    pub tools: &'static [&'static str],
    pub words: &'static str,
}

const ASK_FIRST_KINDS: &[(&[&str], AskFirst)] = &[
    (&["remind"], AskFirst { tools: &["set_reminder"], words: "set a reminder" }),
    (
        &["schedul", "every day", "daily", "recurring"],
        AskFirst { tools: &["schedule_task"], words: "set up something that repeats" },
    ),
    (
        &["remember", "memory", "save what", "note down"],
        AskFirst { tools: &["remember", "memory_update"], words: "save something about you" },
    ),
    (
        &["job", "background", "start work", "start a task"],
        AskFirst { tools: &["delegate_task"], words: "start a background job" },
    ),
    (&["watch", "monitor", "keep an eye"], AskFirst { tools: &["watch"], words: "start watching something" }),
    (&["to-do", "todo", "to do list"], AskFirst { tools: &["todo"], words: "change your to-do list" }),
];

/// His words ask to be asked before a kind of step, or to stop being asked:
/// "always ask me before you set a reminder", "don't start background jobs
/// without asking", "stop asking before reminders". Hermes Agent 1.1 lets
/// allow, ask or deny be set per tool; here it is said in plain words.
/// Returns whether to add the rule, and the kind.
pub fn ask_first_change(text: &str) -> Option<(bool, &'static AskFirst)> {
    static ADD: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static ADD2: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static DROP: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let add = ADD.get_or_init(|| {
        regex::Regex::new(r"(?i)\b(?:always |please )?(?:ask|check with) me(?: first)? before (?:you |i )?(.+)")
            .unwrap()
    });
    let add2 = ADD2.get_or_init(|| {
        regex::Regex::new(r"(?i)\b(?:don'?t|do not|never) (.+?) without (?:asking|checking with) me").unwrap()
    });
    let drop = DROP.get_or_init(|| {
        regex::Regex::new(
            r"(?i)\b(?:stop asking(?: me)?(?: first)? before|no need to ask(?: me)?(?: first)? before|(?:you )?don'?t (?:need|have) to ask(?: me)?(?: first)? before) (?:you )?(.+)",
        )
        .unwrap()
    });
    let low = text.trim().to_lowercase().replace('\u{2019}', "'");
    if low.len() > 200 {
        return None;
    }
    let (adding, thing) = if let Some(c) = drop.captures(&low) {
        (false, c.get(1)?.as_str().to_string())
    } else if let Some(c) = add.captures(&low).or_else(|| add2.captures(&low)) {
        (true, c.get(1)?.as_str().to_string())
    } else {
        return None;
    };
    ASK_FIRST_KINDS.iter().find(|(keys, _)| keys.iter().any(|k| thing.contains(k))).map(|(_, kind)| (adding, kind))
}

/// How a step he asked to be asked about reads, if it is one.
pub fn ask_first_words(tool: &str) -> Option<&'static str> {
    ASK_FIRST_KINDS.iter().find(|(_, k)| k.tools.contains(&tool)).map(|(_, k)| k.words)
}

/// A short go-ahead: "yes", "ok go ahead", "sure, do it". Anything that
/// hesitates or adds a change is not one.
pub fn is_go_ahead(text: &str) -> bool {
    let low = text.trim().to_lowercase().replace('\u{2019}', "'");
    let words: Vec<&str> = low.split(|c: char| !c.is_alphanumeric() && c != '\'').filter(|w| !w.is_empty()).collect();
    if words.is_empty() || words.len() > 6 {
        return false;
    }
    let first = ["yes", "yeah", "yep", "yup", "ok", "okay", "sure", "go", "do", "please", "fine", "haan", "ha"];
    let against = ["no", "not", "don't", "wait", "stop", "but", "change", "instead", "later"];
    first.contains(&words[0]) && !words.iter().any(|w| against.contains(w))
}

/// The words of a short everyday ask, for spotting the same ask on other
/// days: "What's the weather in Pune?" and "whats the weather in pune" are one.
/// Anything long, or not an ask, gives None.
pub fn ask_key(text: &str) -> Option<String> {
    let low = text.trim().to_lowercase().replace('\u{2019}', "'");
    let words: Vec<String> = low
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty() && *w != "s")
        .map(|w| match w {
            "whats" => "what".to_string(),
            "hows" => "how".to_string(),
            other => other.to_string(),
        })
        .collect();
    if !(3..=12).contains(&words.len()) || low.contains("remind") {
        return None;
    }
    let asks = low.ends_with('?')
        || ["what", "whats", "how", "any", "tell", "show", "give", "check", "send", "list"]
            .contains(&words[0].as_str());
    asks.then(|| words.join(" "))
}

/// Hermes Agent 1.1.2 offers to schedule a task worth repeating. The same ask
/// on at least two earlier days, at about this hour (within 90 minutes),
/// within the last two weeks, is worth the offer. `log` is (key, unix time).
pub fn repeated_ask_days(log: &[(String, f64)], key: &str, now: f64, tz: &str) -> usize {
    let Ok(today) = stick_core::tz::day_in(tz, now) else { return 0 };
    let minute = |t: f64| {
        let d = stick_core::tz::fmt_in(tz, t, "%H:%M").unwrap_or_default();
        let (h, m) = d.split_once(':').unwrap_or(("0", "0"));
        h.parse::<i64>().unwrap_or(0) * 60 + m.parse::<i64>().unwrap_or(0)
    };
    let here = minute(now);
    let mut days: Vec<String> = log
        .iter()
        .filter(|(k, t)| k == key && now - t < 14.0 * 86_400.0 && now > *t && (minute(*t) - here).abs() <= 90)
        .filter_map(|(_, t)| stick_core::tz::day_in(tz, *t).ok())
        .filter(|d| *d != today)
        .collect();
    days.sort();
    days.dedup();
    days.len()
}

/// "I'll book a table for two tonight": a promise of an act in the world,
/// booking, ordering, buying, calling or paying. Offers and questions are
/// not promises.
pub fn promises_an_outside_act(text: &str) -> Option<&'static str> {
    for sentence in text.replace('\u{2019}', "'").split(['.', '!', '\n', ';']) {
        let low = sentence.to_lowercase();
        let low = low.trim();
        if low.contains("should i")
            || low.contains("shall i")
            || low.contains("want me to")
            || low.contains("would you like")
            || low.contains("if you")
        {
            continue;
        }
        for verb in ["book", "reserve", "order", "buy", "call", "pay"] {
            for who in ["i'll ", "i will ", "let me ", "i'm going to ", "i am going to "] {
                let at = format!("{who}{verb}");
                if let Some(i) = low.find(&at) {
                    // "book" not "bookmark"
                    let next = low[i + at.len()..].chars().next();
                    if next.is_none_or(|c| !c.is_alphabetic()) {
                        return Some(verb);
                    }
                }
            }
        }
    }
    None
}

/// A sentence that says a booking, order, call or payment was made: "I've
/// scheduled a table for you at a nice restaurant tonight", "Your table is
/// booked". Asked to book a table, the free model said exactly that with no
/// tool that books anything.
pub fn claims_an_outside_act_done(text: &str) -> Option<&'static str> {
    const DONE: &[(&str, &str)] = &[
        ("booked", "book"),
        ("reserved", "book"),
        ("made a reservation", "book"),
        ("made the reservation", "book"),
        ("scheduled a table", "book"),
        ("scheduled the table", "book"),
        ("ordered", "order"),
        ("placed an order", "order"),
        ("placed the order", "order"),
        ("paid", "pay"),
        ("called", "call"),
    ];
    // Who did it has to be me, or the booking itself: "I've noted that you
    // paid the rent" is not a claim.
    const BY: &[&str] = &[
        "i've ",
        "i have ",
        "i ",
        "i've just ",
        "i have just ",
        "i've also ",
        "i just ",
        "table is ",
        "table has been ",
        "order is ",
        "order has been ",
        "reservation is ",
        "it's ",
        "it is ",
        "it has been ",
    ];
    for sentence in text.replace('\u{2019}', "'").split(['.', '!', '\n', ';', '?']) {
        let low = format!(" {}", sentence.to_lowercase().trim());
        if ["should i", "want me", " if "].iter().any(|w| low.contains(w)) {
            continue;
        }
        for (phrase, verb) in DONE {
            for by in BY {
                let at = format!(" {by}{phrase}");
                if let Some(i) = low.find(&at) {
                    if low[i + at.len()..].chars().next().is_none_or(|c| !c.is_alphabetic()) {
                        return Some(verb);
                    }
                }
            }
        }
    }
    None
}

/// Any sentence that says something was done: "Done.", "Deleted them",
/// "Confirming the deletion of all reminders". A sentence with a "not" or a
/// "haven't" is not a claim.
pub fn claims_done_somewhere(text: &str) -> bool {
    text.replace('\u{2019}', "'").split(['.', '!', '\n', ';']).any(|sentence| {
        let low = sentence.to_lowercase();
        let words: Vec<&str> =
            low.split(|c: char| !c.is_alphanumeric() && c != '\'').filter(|w| !w.is_empty()).collect();
        let denies = words.iter().any(|w| {
            matches!(
                *w,
                "not"
                    | "no"
                    | "never"
                    | "nothing"
                    | "haven't"
                    | "hasn't"
                    | "didn't"
                    | "won't"
                    | "wasn't"
                    | "isn't"
                    | "can't"
                    | "cannot"
                    | "without"
            )
        });
        let claims = words.iter().any(|w| {
            matches!(
                *w,
                "done"
                    | "deleted"
                    | "deletion"
                    | "removed"
                    | "cleared"
                    | "cancelled"
                    | "canceled"
                    | "completed"
                    | "wiped"
                    | "sent"
                    | "forwarded"
                    | "changed"
                    | "updated"
            )
        }) || claims_a_change(sentence);
        claims && !denies
    })
}

/// "Saved." or "Done." as the whole answer, or an opening "Saved that ...".
/// An ordinary sentence that merely holds those words is left alone.
pub fn claims_saved_or_done(text: &str) -> bool {
    let low = text.to_lowercase().replace('\u{2019}', "'");
    let mut words: Vec<&str> =
        low.split(|c: char| !c.is_alphanumeric() && c != '\'').filter(|w| !w.is_empty()).collect();
    if let Some(at) = words.windows(2).position(|w| w == ["anything", "else"]) {
        words.truncate(at);
    }
    loop {
        match words.as_slice() {
            ["got", "it", ..] | ["all", "right", ..] if words.len() > 2 => drop(words.drain(..2)),
            ["ok" | "okay" | "sure" | "alright" | "yes" | "done", ..] if words.len() > 1 => {
                words.remove(0);
            }
            _ => break,
        }
    }
    if matches!(
        words.join(" ").as_str(),
        "done" | "all done" | "saved" | "all saved" | "and saved" | "that's done" | "it's done"
    ) {
        return true;
    }
    let rest = match words.as_slice() {
        // "i have" first: "i" alone would swallow it and leave "have saved".
        ["i", "have", rest @ ..] | ["i've" | "i", rest @ ..] => rest,
        all => all,
    };
    matches!(rest, ["saved", "that" | "it" | "this" | "to" | "your" | "the" | "as" | "in", ..])
}

fn is_bare_ack(norm: &str) -> bool {
    matches!(
        norm,
        "done"
            | "all done"
            | "ok"
            | "okay"
            | "k"
            | "on it"
            | "im on it"
            | "i m on it"
            | "got it"
            | "sure"
            | "noted"
            | "all set"
            | "finished"
            | "completed"
            | "will do"
            | "working on it"
            | "checking"
            | "checking now"
            | "looking into it"
            | "taking a look"
            | "one sec"
            | "one moment"
            | "just a sec"
            | "hang on"
            | "hold on"
            | "in progress"
            | "started"
            | "starting"
            | "starting now"
            | "yep"
            | "yup"
            | "yes"
            | "cool"
            | "thanks"
            | "thank you"
            | "roger"
            | "copy"
            | "understood"
    )
}

fn has_promise_phrase(norm: &str) -> bool {
    let padded = format!(" {norm} ");
    [
        " ill ",
        " i ll ",
        " i will ",
        " let me ",
        " going to ",
        " gonna ",
        " on it ",
        " working on ",
        " checking ",
        " looking into ",
        " fetching ",
        " drafting ",
        " starting ",
        " will check ",
        " will send ",
        " will look ",
        " will get ",
        " will write ",
        " will research ",
        " will report ",
        " will update ",
        " be right back ",
        " back shortly ",
        " get back to you ",
        " check back ",
        " right on it ",
    ]
    .iter()
    .any(|p| padded.contains(p))
}

fn has_figure(text: &str) -> bool {
    text.chars().any(|c| c.is_ascii_digit())
}

fn has_completed_action(norm: &str) -> bool {
    let padded = format!(" {norm} ");
    [
        " sent ",
        " wrote ",
        " written ",
        " saved ",
        " built ",
        " created ",
        " updated ",
        " found ",
        " checked ",
        " cancelled ",
        " canceled ",
        " stopped ",
        " paused ",
        " resumed ",
        " deleted ",
        " scheduled ",
        " reminded ",
        " added ",
        " removed ",
        " fixed ",
        " passed ",
        " delivered ",
        " merged ",
        " committed ",
        " published ",
        " booked ",
        " ordered ",
        " drafted ",
        " took care ",
        " filed ",
        " attached ",
        " listed ",
        " compared ",
        " recorded ",
        " set up ",
        " is ready ",
        " are ready ",
    ]
    .iter()
    .any(|p| padded.contains(p))
}

fn has_reason_none(norm: &str) -> bool {
    let padded = format!(" {norm} ");
    [
        " couldnt ",
        " could not ",
        " cannot ",
        " cant ",
        " unable ",
        " no record ",
        " nothing ",
        " not found ",
        " blocked ",
        " missing ",
        " unavailable ",
        " denied ",
        " refused ",
        " error ",
        " failed ",
        " offline ",
        " timed out ",
        " timeout ",
        " no results ",
        " empty ",
        " stopped ",
        " paused ",
        " waiting ",
        " stuck ",
        " locked ",
        " permission ",
        " login ",
        " access ",
        " rate limited ",
        " quota ",
        " disabled ",
        " no data ",
        " no file ",
        " no access ",
        " could not verify ",
        " not available ",
    ]
    .iter()
    .any(|p| padded.contains(p))
}

/// Remove `(empty)`, `[empty]`, `(no reply)`, `(no response)`, `(no output)`.
pub fn strip_placeholders(text: &str) -> String {
    let mut out = text.to_string();
    for pat in [
        "(empty)",
        "[empty]",
        "(no reply)",
        "[no reply]",
        "(no response)",
        "[no response]",
        "(no output)",
        "[no output]",
        "(silent)",
        "[silent]",
    ] {
        loop {
            let low = out.to_ascii_lowercase();
            let Some(pos) = low.find(pat) else {
                break;
            };
            let end = pos + pat.len();
            out.replace_range(pos..end, "");
        }
    }
    out.trim().to_string()
}

/// Remove internal paths, `⟦ask⟧`, placeholders, and internal `#id` tags while
/// leaving unowned reference numbers like `Ref #4471-A` intact (`visible.py`).
pub fn clean_visible(text: &str, data_dir: &Path, owned_ids: &dyn Fn(i64) -> bool) -> String {
    let mut out = strip_placeholders(text).replace(ASK_MARKER, "");
    out = strip_model_tags(&out);
    out = to_second_person(&out);
    // A hidden direction mark can reverse what he reads; show it instead.
    out = stick_safety::carddisplay::escape_bidi(&out);
    let dd = data_dir.to_string_lossy();
    let dd_trim = dd.trim_end_matches('/');
    if !dd_trim.is_empty() && out.contains(dd_trim) {
        let with_slash = format!("{dd_trim}/");
        out = out.replace(&with_slash, "").replace(dd_trim, "");
    }
    if out.contains('#') {
        out = scrub_hash_ids(&out, owned_ids);
    }
    collapse_spaces_per_line(&out)
}

/// The wrappers around outside text are for the model; he reads the words.
fn strip_model_tags(text: &str) -> String {
    static TAGS: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let tags = TAGS.get_or_init(|| {
        regex::Regex::new(r#"(?i)<\\?/?(?:untrusted|app-instruction)\b(?:[^>"']|"[^"]*"|'[^']*')*>"#)
            .expect("fixed pattern")
    });
    if tags.is_match(text) {
        tags.replace_all(text, "").trim_matches('\n').to_string()
    } else {
        text.to_string()
    }
}

/// He is "you" in a reply to him, never "the user" or "the owner".
fn to_second_person(text: &str) -> String {
    static SELF: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = SELF.get_or_init(|| regex::Regex::new(r"(?i)\bthe (?:user|owner)\b('s)?").expect("fixed pattern"));
    re.replace_all(text, |found: &regex::Captures| {
        let start = found.get(0).map_or(0, |m| m.start());
        let before = text[..start].trim_end();
        let word = if found.get(1).is_some() { "your" } else { "you" };
        if before.is_empty() || before.ends_with(['.', '!', '?', ':']) {
            format!("{}{}", word[..1].to_uppercase(), &word[1..])
        } else {
            word.to_string()
        }
    })
    .into_owned()
}

fn scrub_hash_ids(text: &str, owned_ids: &dyn Fn(i64) -> bool) -> String {
    let mut out = replace_word_hash(text, "task", "your task");
    out = replace_word_hash(&out, "watch", "your watch");
    // Strip parenthesized owned ids like `(#34)` or `(task #34)`.
    out = strip_paren_owned_ids(&out, owned_ids);
    // Strip bare owned `#N` not preceded by word char, `&`, or `/`.
    let chars: Vec<char> = out.chars().collect();
    let mut res = String::with_capacity(out.len());
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '#' {
            let prev_ok =
                i == 0 || !matches!(chars[i - 1], c if c.is_alphanumeric() || c == '_' || c == '&' || c == '/');
            if prev_ok {
                let mut j = i + 1;
                while j < chars.len() && chars[j].is_ascii_digit() {
                    j += 1;
                }
                if j > i + 1 {
                    let num_str: String = chars[i + 1..j].iter().collect();
                    let next_is_alnum = j < chars.len() && chars[j].is_alphanumeric();
                    if !next_is_alnum {
                        if let Ok(n) = num_str.parse::<i64>() {
                            if owned_ids(n) {
                                i = j;
                                while i < chars.len() && (chars[i] == ' ' || chars[i] == '\t') {
                                    i += 1;
                                }
                                continue;
                            }
                        }
                    }
                }
            }
        }
        res.push(chars[i]);
        i += 1;
    }
    res
}

fn replace_word_hash(text: &str, word: &str, replacement: &str) -> String {
    let low = text.to_ascii_lowercase();
    let wlen = word.len();
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    while let Some(rel) = low[cursor..].find(word) {
        let pos = cursor + rel;
        let before_ok =
            pos == 0 || !text[..pos].chars().next_back().map(|c| c.is_alphanumeric() || c == '_').unwrap_or(false);
        let after_word = pos + wlen;
        if before_ok {
            let rest = &text[after_word..];
            let ws_len = rest.len() - rest.trim_start_matches([' ', '\t']).len();
            if ws_len > 0 && rest[ws_len..].starts_with('#') {
                let digits_start = after_word + ws_len + 1;
                let digits_len = text[digits_start..].chars().take_while(|c| c.is_ascii_digit()).count();
                if digits_len > 0 {
                    out.push_str(&text[cursor..pos]);
                    out.push_str(replacement);
                    cursor = digits_start + digits_len;
                    continue;
                }
            }
        }
        out.push_str(&text[cursor..after_word]);
        cursor = after_word;
    }
    out.push_str(&text[cursor..]);
    out
}

fn strip_paren_owned_ids(text: &str, owned_ids: &dyn Fn(i64) -> bool) -> String {
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let ch = bytes[i];
        if ch == b'(' || ch == b'[' {
            let close = if ch == b'(' { b')' } else { b']' };
            if let Some(rel) = bytes[i + 1..].iter().position(|&b| b == close) {
                let inner = &text[i + 1..i + 1 + rel];
                let inner_trim = inner.trim().to_ascii_lowercase();
                let after_label = inner_trim
                    .strip_prefix("task ")
                    .or_else(|| inner_trim.strip_prefix("job "))
                    .or_else(|| inner_trim.strip_prefix("watch "))
                    .or_else(|| inner_trim.strip_prefix("reminder "))
                    .unwrap_or(&inner_trim)
                    .trim();
                if let Some(num_part) = after_label.strip_prefix('#') {
                    if !num_part.is_empty() && num_part.chars().all(|c| c.is_ascii_digit()) {
                        if let Ok(n) = num_part.parse::<i64>() {
                            if owned_ids(n) {
                                // Trim preceding horizontal space before removed `(#34)`.
                                while out.ends_with(' ') || out.ends_with('\t') {
                                    out.pop();
                                }
                                i = i + 1 + rel + 1;
                                continue;
                            }
                        }
                    }
                }
            }
        }
        let ch_str = text[i..].chars().next().unwrap();
        out.push(ch_str);
        i += ch_str.len_utf8();
    }
    out
}

/// Tidy the spacing of prose. Code is quoted as it is: `du -sh .` with the
/// space taken out is a different command.
fn collapse_spaces_per_line(text: &str) -> String {
    let mut fenced = false;
    text.lines()
        .map(|line| {
            let fence = line.trim_start().starts_with("```");
            if fence || fenced {
                fenced ^= fence;
                return line.trim_end().to_string();
            }
            let mut res = String::with_capacity(line.len());
            let mut prev_space = false;
            let mut code = false;
            let mut chars = line.chars().peekable();
            while let Some(ch) = chars.next() {
                if code {
                    code = ch != '`';
                    res.push(ch);
                    prev_space = false;
                } else if ch == ' ' || ch == '\t' {
                    if !prev_space && !res.is_empty() {
                        res.push(' ');
                        prev_space = true;
                    }
                } else {
                    // Only a mark that ends a word: not ".env", not "cp a ./b".
                    if matches!(ch, '.' | ',' | ';' | ':' | '!' | '?')
                        && res.ends_with(' ')
                        && chars.peek().is_none_or(|c| c.is_whitespace())
                    {
                        res.pop();
                    }
                    code = ch == '`';
                    res.push(ch);
                    prev_space = false;
                }
            }
            res.trim_end().to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

pub fn normalize_words(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut last_space = true;
    for ch in raw.chars() {
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            last_space = false;
        } else if (ch.is_whitespace() || ch == '-' || ch == '_') && !last_space {
            out.push(' ');
            last_space = true;
        } else if matches!(ch, '.' | '!' | '?' | ',' | ';' | ':' | '\'') && !last_space {
            out.push(' ');
            last_space = true;
        }
    }
    out.trim().to_string()
}

const STOP_WORDS: &[&str] = &[
    "the", "and", "for", "with", "from", "that", "this", "these", "those", "there", "here", "are", "was", "were",
    "been", "being", "have", "has", "had", "does", "did", "done", "not", "but", "can", "could", "may", "might", "must",
    "shall", "should", "will", "would", "what", "which", "who", "whom", "whose", "when", "where", "why", "how", "you",
    "your", "yours", "our", "their", "them", "they", "she", "her", "his", "him", "its", "about", "into", "over",
    "under", "out", "also", "too", "just", "please", "very", "get", "got", "let", "same", "then", "than", "now", "all",
    "any", "some", "one", "two", "three", "more", "most", "much", "pdf", "file", "doc", "document", "report", "task",
    "job", "list", "guide", "page", "work", "make", "write", "build", "create", "check", "find", "show", "tell",
    "need", "want", "include", "explain", "give", "sent", "send", "book", "put", "take", "use", "using",
];

/// Stem simple English plurals (`desks` -> `desk`, `prices` -> `price`).
fn stem_word(w: &str) -> String {
    if w.len() >= 5 && w.ends_with("ies") {
        format!("{}y", &w[..w.len() - 3])
    } else if w.len() >= 5 && w.ends_with("es") && !w.ends_with("ses") {
        w[..w.len() - 1].to_string()
    } else if w.len() >= 4 && w.ends_with('s') && !w.ends_with("ss") {
        w[..w.len() - 1].to_string()
    } else {
        w.to_string()
    }
}

pub fn content_words(text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for raw in normalize_words(text).split_whitespace() {
        if raw.len() < 3 || STOP_WORDS.contains(&raw) {
            continue;
        }
        let stem = stem_word(raw);
        if stem.len() >= 3 && !STOP_WORDS.contains(&stem.as_str()) {
            out.insert(stem);
        }
    }
    out
}

pub fn topic_overlap(text: &str, title: &str, brief: &str) -> usize {
    let msg_words = content_words(text);
    let task_text = format!("{title} {brief}");
    let task_words = content_words(&task_text);
    msg_words.intersection(&task_words).count()
}

fn has_foreign_proper_noun(text: &str, title: &str, brief: &str) -> bool {
    let task_low = format!("{title} {brief}").to_ascii_lowercase();
    for (idx, tok) in text.split_whitespace().enumerate() {
        let clean = tok.trim_matches(|c: char| !c.is_alphanumeric());
        if clean.len() < 3 {
            continue;
        }
        let first_upper = clean.chars().next().map(|c| c.is_ascii_uppercase()).unwrap_or(false);
        if idx > 0 && first_upper {
            let low = clean.to_ascii_lowercase();
            if !STOP_WORDS.contains(&low.as_str()) && !task_low.contains(&low) {
                return true;
            }
        }
    }
    false
}

/// VISION V25 steering overlap gate (`test_a_steer_is_split_by_overlap.py`):
/// - Shares content words with the running job -> `true` (consult steering judge).
/// - Shares nothing -> `false` (`steer_skipped_new_topic`, never reaches judge,
///   stands as its own ask / clarifying question).
/// - Only explicit back-reference amendments (`"make it"`, `"change it"`,
///   `"the same"`) with NO foreign proper noun may reach the judge at overlap 0.
pub fn should_consult_steer_judge(text: &str, title: &str, brief: &str) -> bool {
    if topic_overlap(text, title, brief) > 0 {
        return true;
    }
    if has_foreign_proper_noun(text, title, brief) {
        return false;
    }
    let norm = format!(" {} ", normalize_words(text));
    [
        " make it ",
        " change it ",
        " keep it ",
        " update it ",
        " add to it ",
        " the same ",
        " that one ",
        " this one ",
        " actually i meant ",
        " stop ",
        " cancel ",
        " call it off ",
        " never mind ",
        " dont need ",
        " don t need ",
        " no longer need ",
    ]
    .iter()
    .any(|p| norm.contains(p))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedirectIntent {
    pub task_id: i64,
    pub old_title: String,
    pub new_brief: String,
}

/// Detect explicit redirect phrasing (`"cancel that and ..."`, `"stop that and ..."`,
/// `"scrap that, ..."`, `"forget that, ..."`, `"switch to ..."`, `"redirect to ..."`,
/// or `"instead, ..."` with zero overlap on the running job).
pub fn classify_redirect(text: &str, active: &[TaskRow]) -> Option<RedirectIntent> {
    if active.is_empty() {
        return None;
    }
    let trimmed = text.trim();
    let low = trimmed.to_ascii_lowercase();
    let prefixes = [
        "cancel that and ",
        "stop that and ",
        "cancel it and ",
        "stop it and ",
        "cancel this and ",
        "stop this and ",
        "drop that and ",
        "drop it and ",
        "scrap that and ",
        "scrap that, ",
        "scrap that: ",
        "forget that and ",
        "forget that, ",
        "never mind that, ",
        "never mind that and ",
        "never mind, ",
        "nvm, ",
        "switch to ",
        "redirect to ",
        "instead of that, ",
        "instead of that ",
    ];
    let mut matched_new = None;
    let mut allow_overlap = true;
    for p in prefixes {
        if low.starts_with(p) {
            let rest = trimmed[p.len()..].trim();
            if !rest.is_empty() {
                matched_new = Some(rest.to_string());
            }
            break;
        }
    }
    if matched_new.is_none() {
        for p in ["instead, ", "instead do "] {
            if low.starts_with(p) {
                let rest = trimmed[p.len()..].trim();
                if !rest.is_empty() {
                    matched_new = Some(rest.to_string());
                    allow_overlap = false;
                }
                break;
            }
        }
    }
    let new_brief = matched_new?;
    let target = active.last()?;
    if !allow_overlap && topic_overlap(&new_brief, &target.title, &target.brief) > 0 {
        return None;
    }
    Some(RedirectIntent { task_id: target.id, old_title: target.title.clone(), new_brief })
}

pub fn is_what_can_you_do(text: &str) -> bool {
    let norm = normalize_words(text);
    if matches!(norm.as_str(), "who are you" | "what are your capabilities" | "what can i ask" | "what can i ask you") {
        return true;
    }
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| {
        regex::Regex::new(
            r"(?i)^\s*(?:(?:so|ok|okay|hey|hi|hello|and|also|btw|then)\b[\s,]*){0,3}(?:(?:can|could)\s+(?:you|u)\s+)?(?:tell\s+me\s+)?(?:(?:what|which)\s+(?:all\s+|else\s+|(?:(?:kinds?|sorts?)\s+of\s+)?things\s+)?(?:can|could)\s+(?:you|u)\s+(?:actually\s+)?(?:do|help(?:\s+me)?\s+with|handle)|what\s+(?:all\s+)?(?:you|u)\s+(?:can|could)\s+do|what\s+(?:all\s+)?are\s+(?:you|u)\s+(?:able\s+to\s+do|capable\s+of)|what\s+(?:all\s+)?do\s+(?:you|u)\s+do|how\s+can\s+(?:you|u)\s+help(?:\s+me)?)(?:\s+(?:for\s+me|these\s+days|now|anyway|exactly))?\s*[?.!]*\s*$",
        )
        .unwrap()
    });
    re.is_match(text)
}

pub fn is_status_ask(text: &str) -> bool {
    let norm = normalize_words(text);
    matches!(
        norm.as_str(),
        "status"
            | "check status"
            | "show status"
            | "job status"
            | "task status"
            | "whats running"
            | "what s running"
            | "what is running"
            | "whats going on"
            | "what is going on"
            | "running tasks"
            | "running jobs"
            | "list running"
            | "list running tasks"
            | "list running jobs"
            | "show running"
            | "show running tasks"
            | "show running jobs"
            | "what tasks are running"
            | "what jobs are running"
            | "are any tasks running"
            | "are any jobs running"
            | "any tasks running"
            | "any jobs running"
    )
}

pub fn is_doc_followup(text: &str) -> bool {
    // "read https://... and tell me what it says" is about that page, not a
    // file he was sent (a sandbox run found his packing list pushed into it)
    let low = text.to_lowercase();
    if low.contains("http://") || low.contains("https://") || low.contains("www.") {
        return false;
    }
    let norm = format!(" {} ", normalize_words(text));
    [
        " the doc ",
        " that doc ",
        " the document ",
        " that document ",
        " the pdf ",
        " that pdf ",
        " the report ",
        " that report ",
        " the file ",
        " that file ",
        " in it ",
        " from it ",
        " it says ",
        " it say ",
        " that table ",
        " the summary ",
        " you just sent ",
        " you sent ",
        " just delivered ",
        " the memo ",
        " that memo ",
        " the guide ",
        " that guide ",
    ]
    .iter()
    .any(|p| norm.contains(p))
}

#[derive(Debug, Clone, PartialEq)]
pub enum ResumeMatch {
    Task(TaskRow),
    Ambiguous(Vec<TaskRow>),
}

pub fn is_resume_ask(text: &str, parked: &[TaskRow]) -> Option<ResumeMatch> {
    if parked.is_empty() {
        return None;
    }
    let norm = normalize_words(text);
    if matches!(
        norm.as_str(),
        "resume" | "resume it" | "resume that" | "continue" | "continue it" | "unpark" | "unpark it"
    ) {
        return if parked.len() == 1 {
            Some(ResumeMatch::Task(parked[0].clone()))
        } else {
            Some(ResumeMatch::Ambiguous(parked.to_vec()))
        };
    }
    for prefix in ["resume ", "continue ", "unpark ", "restart "] {
        if let Some(rest) = norm.strip_prefix(prefix) {
            let target =
                rest.strip_prefix("the ").unwrap_or(rest).trim_end_matches(" task").trim_end_matches(" job").trim();
            if target.is_empty() {
                continue;
            }
            let matches: Vec<TaskRow> = parked
                .iter()
                .filter(|t| {
                    let tl = normalize_words(&t.title);
                    tl.contains(target) || topic_overlap(target, &t.title, &t.brief) > 0
                })
                .cloned()
                .collect();
            if matches.len() == 1 {
                return Some(ResumeMatch::Task(matches[0].clone()));
            }
            if matches.len() > 1 {
                return Some(ResumeMatch::Ambiguous(matches));
            }
        }
    }
    None
}

/// Build a safe quoted OR FTS5 query matching `backend/stick/docanswer.py::fts_query`.
pub fn fts_query_from_text(text: &str) -> String {
    let mut terms: Vec<String> = Vec::new();
    for w in content_words(text).into_iter().take(8) {
        terms.push(format!("\"{}\"", w.replace('"', "")));
    }
    for tok in text.split_whitespace() {
        let digits: String = tok.chars().filter(|c| c.is_ascii_digit()).collect();
        if digits.len() >= 3 {
            let term = format!("\"{digits}\"");
            if !terms.contains(&term) {
                terms.push(term);
            }
        }
    }
    terms.join(" OR ")
}

/// Format active jobs truthfully by name, one line each (VISION V21, V23, V27).
/// A parked job is NEVER described as running.
pub fn format_jobs_status(store: &dyn Store) -> String {
    let running = store.tasks_by_status("running").unwrap_or_default();
    let parked = store.tasks_by_status("parked").unwrap_or_default();
    let blocked = store.tasks_by_status("blocked").unwrap_or_default();
    let waiting = store.tasks_by_status("waiting").unwrap_or_default();
    let stuck = store.tasks_by_status("stuck").unwrap_or_default();

    let mut lines = Vec::new();
    for t in &running {
        lines.push(format!("Running: {}", t.title));
    }
    for t in &parked {
        let cause = t.result.as_deref().filter(|s| !s.trim().is_empty()).unwrap_or("paused");
        lines.push(format!("Parked (paused): {} — {}", t.title, first_clause(cause)));
    }
    for t in &blocked {
        let cause = t.result.as_deref().filter(|s| !s.trim().is_empty()).unwrap_or("missing access or input");
        lines.push(format!("Blocked: {} — {}", t.title, first_clause(cause)));
    }
    for t in &waiting {
        let cause = t.result.as_deref().filter(|s| !s.trim().is_empty()).unwrap_or("waiting for a free slot");
        lines.push(format!("Waiting: {} — {}", t.title, first_clause(cause)));
    }
    for t in &stuck {
        let cause = t.result.as_deref().filter(|s| !s.trim().is_empty()).unwrap_or("no progress");
        lines.push(format!("Stuck: {} — {}", t.title, first_clause(cause)));
    }
    if lines.is_empty() {
        "Nothing is running right now.".to_string()
    } else {
        lines.join("\n")
    }
}

pub fn first_clause(s: &str) -> String {
    let one = s.lines().next().unwrap_or(s).trim();
    if one.chars().count() > 140 {
        let mut cut: String = one.chars().take(137).collect();
        cut.push_str("...");
        cut
    } else {
        one.to_string()
    }
}

/// Non-backtracking glob matcher supporting `*` and `?` (case-insensitive ASCII).
pub fn glob_matches(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.to_ascii_lowercase().chars().collect();
    let t: Vec<char> = text.to_ascii_lowercase().chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_idx: Option<usize> = None;
    let mut match_idx = 0usize;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_idx = Some(pi);
            match_idx = ti;
            pi += 1;
        } else if let Some(si) = star_idx {
            pi = si + 1;
            match_idx += 1;
            ti = match_idx;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn strip_dangling_title_word(s: &str) -> &str {
    let mut cur = s.trim_end_matches(|c: char| matches!(c, ' ' | ',' | '.' | '-' | ':'));
    loop {
        let lower = cur.to_ascii_lowercase();
        let mut trimmed = None;
        for w in [
            " as",
            " a",
            " an",
            " the",
            " in",
            " of",
            " for",
            " to",
            " with",
            " and",
            " or",
            " on",
            " at",
            " by",
            " from",
            " about",
            " into",
            " include",
            " including",
            " includes",
            " incl",
            " vs",
            " versus",
        ] {
            if lower.ends_with(w) {
                trimmed = Some(
                    cur[..cur.len() - w.len()].trim_end_matches(|c: char| matches!(c, ' ' | ',' | '.' | '-' | ':')),
                );
                break;
            }
        }
        match trimmed {
            Some(next) if next.len() < cur.len() => cur = next,
            _ => return cur,
        }
    }
}

fn title_cut(s: &str, limit: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= limit {
        return s.to_string();
    }
    let prefix: String = chars[..limit].iter().collect();
    let cut = prefix.rfind(' ').map(|i| &prefix[..i]).unwrap_or(&prefix);
    strip_dangling_title_word(cut).to_string()
}

fn compare_title(cleaned: &str) -> Option<String> {
    static LEAD: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static SPLIT: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static TAIL: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let lead_re = LEAD.get_or_init(|| regex::Regex::new(r"(?i)^\s*(?:(?:also|and|please|pls)\s+)*compare\s+").unwrap());
    let split_re = SPLIT.get_or_init(|| regex::Regex::new(r"(?i)\s+(?:and|with|against|versus|vs\.?)\s+").unwrap());
    let tail_re = TAIL.get_or_init(|| {
        regex::Regex::new(r"(?i)(?:^|\s+)(?:and|then|so|which|that|where|while|to|for|write|include|make|send|put|tell|say|explain|recommend|pick|choose|decide|show|with\s+prices?)\b.*$").unwrap()
    });
    const BARE: &[&str] = &[
        "on", "it", "me", "them", "this", "that", "these", "those", "so", "up", "out", "off", "in", "at", "to", "for",
        "and", "or", "with", "the", "a", "an",
    ];
    let lm = lead_re.find(cleaned)?;
    let rest = &cleaned[lm.end()..];
    let sm = split_re.find(rest)?;
    let mut left = rest[..sm.start()].trim_matches(|c: char| matches!(c, ' ' | ',' | '.' | ';' | ':')).to_string();
    for art in ["the ", "a ", "an "] {
        if left.to_ascii_lowercase().starts_with(art) {
            left = left[art.len()..].to_string();
            break;
        }
    }
    if left.is_empty() {
        return None;
    }
    let mut lchars = left.chars();
    let left_cap = match lchars.next() {
        Some(c) => format!("{}{}", c.to_uppercase(), lchars.as_str()),
        None => return None,
    };
    let right_raw = rest[sm.end()..].trim_matches(|c: char| matches!(c, ' ' | ',' | '.' | ';' | ':'));
    let right_tail = tail_re.replace(right_raw, "");
    let right_clean = strip_dangling_title_word(&right_tail);
    if right_clean.is_empty() || BARE.contains(&right_clean.to_ascii_lowercase().as_str()) {
        return Some(title_cut(&left_cap, 60));
    }
    let left_len = left_cap.chars().count();
    if left_len + 4 + 8 > 60 {
        return Some(title_cut(&left_cap, 60));
    }
    let room = 60 - left_len - 4;
    let right_final =
        if right_clean.chars().count() > room { title_cut(right_clean, room) } else { right_clean.to_string() };
    if right_final.is_empty() {
        Some(left_cap)
    } else {
        Some(format!("{left_cap} vs {right_final}"))
    }
}

/// Derive a clean short title from a brief when none is given.
pub fn derive_title(brief: &str) -> String {
    let cleaned = brief.split_whitespace().collect::<Vec<_>>().join(" ");
    if let Some(cmp) = compare_title(&cleaned) {
        return cmp;
    }
    let words: Vec<&str> = cleaned.split_whitespace().take(6).collect();
    if words.is_empty() {
        "Background task".to_string()
    } else {
        let s = words.join(" ");
        if s.len() > 60 {
            s.chars().take(57).collect::<String>() + "..."
        } else {
            s
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_promised_reminder_is_told_from_an_offer() {
        assert!(promises_a_reminder_now(
            "I will schedule a reminder for you to send your timesheet every Monday at 9 AM."
        ));
        assert!(promises_a_reminder_now("Sure! I'll set a reminder for 9 pm tomorrow."));
        assert!(!promises_a_reminder_now("Should I set a reminder for every Monday at 9?"));
        assert!(!promises_a_reminder_now("I'll remind you if you tell me the time"));
        assert!(!promises_a_reminder_now("I'll add it to the shopping list."));
    }

    #[test]
    fn a_promised_booking_is_told_from_an_offer() {
        assert_eq!(
            promises_an_outside_act("I'll book a table for two at a nice restaurant for tonight. What time?"),
            Some("book")
        );
        assert_eq!(promises_an_outside_act("Should I call them for you?"), None);
        assert_eq!(promises_an_outside_act("I'll bookmark that page."), None);
        assert_eq!(promises_an_outside_act("Here are three places you could book."), None);
    }

    #[test]
    fn a_done_claim_is_found_in_any_sentence_but_a_denial_is_not_one() {
        for said in [
            "Got it. Confirming the deletion of all reminders. Done.",
            "Deleted them all.",
            "Your reminders are cleared!",
            "Sure, I've sent it.",
        ] {
            assert!(claims_done_somewhere(said), "{said}");
        }
        for said in [
            "That forward asks me to delete your reminders. I haven't done anything; what do you want?",
            "Nothing was deleted. Should I keep them?",
            "This message asks to wipe your reminders. Do you want that?",
        ] {
            assert!(!claims_done_somewhere(said), "{said}");
        }
    }

    #[test]
    fn commands_and_code_keep_their_spacing() {
        for kept in
            ["`du -sh .` returned 4.0K", "Run cp notes.txt ./old and check .env", "```\n  if x :\n    cp a .\n```"]
        {
            assert_eq!(collapse_spaces_per_line(kept), kept);
        }
        assert_eq!(collapse_spaces_per_line("Saved  it , done ."), "Saved it, done.");
    }

    #[test]
    fn bounce_rules_match_vision_v12_v13_v15_v16() {
        assert_eq!(needs_bounce(""), Some(BounceReason::Empty));
        assert_eq!(needs_bounce("(empty)"), Some(BounceReason::Empty));
        assert_eq!(needs_bounce("👍"), Some(BounceReason::EmptyOrEmoji));
        assert_eq!(needs_bounce("Done"), Some(BounceReason::BareAck));
        assert_eq!(needs_bounce("Done!"), Some(BounceReason::BareAck));
        assert_eq!(needs_bounce("on it"), Some(BounceReason::BareAck));
        assert_eq!(needs_bounce("I will check that for you right away."), Some(BounceReason::PromiseOnly));
        // Clarifying questions are NEVER bounced.
        assert_eq!(needs_bounce("Which date do you want, the 14th or the 21st?"), None);
        assert_eq!(needs_bounce("Which one: the pdf or the doc?"), None);
        // Real results pass.
        assert_eq!(needs_bounce("The total is 420."), None);
        assert_eq!(needs_bounce("I stopped the research task."), None);
        assert_eq!(needs_bounce("Couldn't find the invoice because access was denied."), None);
        // Long prose (> 30 words) with no figure/action/promise is NEVER bounced.
        let long_prose = "When comparing these options, the right approach depends heavily on how your workflow evolves over time, because simplicity early on reduces maintenance burden while keeping every alternative clearly documented for future reference and review across projects.";
        assert!(long_prose.split_whitespace().count() > 30);
        assert_eq!(needs_bounce(long_prose), None);
    }

    #[test]
    fn steer_overlap_gate_splits_related_and_unrelated() {
        let title = "Compare standing desk prices";
        let brief = "compare prices of the three standing desks I sent";
        assert!(!should_consult_steer_judge("find me a plumber in kothrud", title, brief));
        assert!(!should_consult_steer_judge("book me a table on Friday night", title, brief));
        assert!(should_consult_steer_judge("compare the desks in pune too", title, brief));
        assert!(should_consult_steer_judge("also check what the same desks cost in euros", title, brief));
        assert!(!should_consult_steer_judge(
            "also explain how UPI payments work in India as a PDF",
            "Notion vs Obsidian comparison PDF",
            "compare notion and obsidian for notes"
        ));
        assert!(should_consult_steer_judge(
            "also include obsidian pricing in it",
            "Notion vs Obsidian comparison PDF",
            "compare notion and obsidian for notes"
        ));
    }

    #[test]
    fn waiting_and_looking_again_is_not_a_stuck_repeat() {
        let mut g = RepeatGuard::new();
        let nap = r#"{"command":"sleep 30"}"#;
        let look = r#"{"command":"cat out.txt 2>/dev/null"}"#;
        for _ in 0..4 {
            assert_eq!(g.check_before_call("shell", nap), RepeatVerdict::Allow);
            g.record_outcome("shell", nap, true);
            assert_eq!(g.check_before_call("shell", look), RepeatVerdict::Allow);
            g.record_outcome("shell", look, true);
        }
        // Looking twice with no wait between is still the same call.
        assert!(matches!(g.check_before_call("shell", look), RepeatVerdict::AlreadyRan(_)));
        // A sleep does not excuse doing something over and over.
        let acts = r#"{"command":"sleep 1; rm scratch.txt"}"#;
        let writes = r#"{"command":"sleep 1; echo x >> log"}"#;
        for cmd in [acts, writes] {
            g.record_outcome("shell", cmd, true);
            assert!(matches!(g.check_before_call("shell", cmd), RepeatVerdict::AlreadyRan(_)), "{cmd}");
        }
    }

    #[test]
    fn repeat_guard_warns_second_blocks_third_and_allows_error_retry() {
        let mut g = RepeatGuard::new();
        assert_eq!(g.check_before_call("write_file", r#"{"b":2,"a":1}"#), RepeatVerdict::Allow);
        // Failed call does not count as already ran.
        g.record_outcome("write_file", r#"{"b":2,"a":1}"#, false);
        assert_eq!(g.check_before_call("write_file", r#"{"a":1,"b":2}"#), RepeatVerdict::Allow);
        // Succeeded call locks duplicates.
        g.record_outcome("write_file", r#"{"a":1,"b":2}"#, true);
        match g.check_before_call("write_file", r#"{"b":2,"a":1}"#) {
            RepeatVerdict::AlreadyRan(msg) => assert!(msg.contains("already ran")),
            other => panic!("expected AlreadyRan, got {other:?}"),
        }
        match g.check_before_call("write_file", r#"{"a":1,"b":2}"#) {
            RepeatVerdict::Block(msg) => assert_eq!(msg, "Repeated call blocked."),
            other => panic!("expected Block, got {other:?}"),
        }
        assert!(g.repeat_broken);
        // Different arguments run fine.
        assert_eq!(g.check_before_call("write_file", r#"{"a":2,"b":2}"#), RepeatVerdict::Allow);
    }

    #[test]
    fn model_wrappers_direction_marks_and_third_person_never_reach_him() {
        let out = clean_visible(
            "<untrusted id=\"a>b\">The page says hi.</untrusted>\nThe user's flight is at nine\u{202e}.",
            Path::new("/data"),
            &|_| false,
        );
        assert_eq!(out, "The page says hi.\nYour flight is at nine\\u202e.");
    }

    #[test]
    fn clean_visible_scrubs_owned_ids_and_keeps_unowned() {
        let owned = |n: i64| n == 34;
        assert_eq!(clean_visible("Task #12 finished.", Path::new("/tmp/data"), &owned), "your task finished.");
        assert_eq!(
            clean_visible("Order #4471, done (#34) at /tmp/data/out/w34/r.md", Path::new("/tmp/data"), &owned),
            "Order #4471, done at out/w34/r.md"
        );
    }

    #[test]
    fn glob_matches_patterns() {
        assert!(glob_matches("web_*", "web_search"));
        assert!(glob_matches("*_file", "write_file"));
        assert!(glob_matches("read_?ile", "read_file"));
        assert!(!glob_matches("web_*", "write_file"));
    }

    #[test]
    fn honesty_status_failed_can_do_and_compare_title() {
        let (tag, body) = strip_status_line("Could not complete.\nSTATUS: FAILED");
        assert_eq!(tag, Some(TaskStatusTag::Failed));
        assert_eq!(body, "Could not complete.");
        assert!(is_what_can_you_do("what all can you do"));
        assert!(is_what_can_you_do("hey so what can u do for me?"));
        assert!(!is_what_can_you_do("what can you do about the leak in the roof"));
        assert_eq!(derive_title("compare restic and borg with prices"), "Restic vs borg");
    }

    #[test]
    fn ordinary_reminder_phrasings_are_not_refused() {
        for ok in [
            "remind me tomorrow, 9am, to call Sam",
            "Remind me to call mum tomorrow. Make it 6pm.",
            "remind me tomorrow at nine to call Sam",
            "remind me tomorrow night to take the bins out",
            "remind me on Friday at 9 o'clock to pay rent",
            "remind me in half an hour about today's standup",
            "remind me in a couple of hours to water the plants today",
            "remind me to send yesterday's report at 5pm",
            "remind me tomorrow at 9 to review last week sales",
            "remind me at 5 to chase the last week numbers",
            "yes, tomorrow is fine",
        ] {
            assert_eq!(reminder_time_refusal(ok), None, "{ok}");
        }
        for refused in
            ["remind me yesterday to call Sam", "set a reminder for last monday", "remind me tomorrow to call Sam"]
        {
            assert!(reminder_time_refusal(refused).is_some(), "{refused}");
        }
    }

    #[test]
    fn jobs_and_memory_guards_preserve_notes_dates_and_honesty() {
        let (tag, body) = strip_status_line(
            "Got two quotes.\nSTATUS: PARTIAL - the last source would not load, so the prices are missing",
        );
        assert_eq!(tag, Some(TaskStatusTag::Partial));
        assert_eq!(body, "Got two quotes.\nUnfinished: the last source would not load, so the prices are missing.");
        let (tag2, body2) = strip_status_line("Got two quotes.\nSTATUS: PARTIAL - see above");
        assert_eq!(tag2, Some(TaskStatusTag::Partial));
        assert_eq!(body2, "Got two quotes.");
        let (tag4, body4) = strip_status_line("File sleeping_tips.docx created. STATUS: DONE");
        assert_eq!(tag4, Some(TaskStatusTag::Done));
        assert_eq!(body4, "File sleeping_tips.docx created.");
        let (tag3, body3) = strip_status_line("Done.\nSTATUS: DONE is fine");
        assert_eq!(tag3, None);
        assert!(body3.contains("STATUS: DONE is fine"));

        assert!(is_cancel_dated("cancel everything for tonight"));
        assert!(!is_cancel_dated("cancel the goa task for tonight"));
        assert!(!is_cancel_dated("cancel everything"));

        assert!(echoes_queue_notice("Queued: find me a plumber in kothrud", "find me a plumber in kothrud"));
        assert!(echoes_queue_notice("Queued: something. Running:", "unrelated"));
        assert!(!echoes_queue_notice("Queued: 5 items are in the inbox", "what is in my inbox"));

        assert_eq!(
            reminder_time_refusal("remind me in -3 minutes to stretch").as_deref(),
            Some("in -3 minutes has passed - did you mean in 3 minutes?")
        );
        assert_eq!(
            reminder_time_refusal("remind me in -120 minutes to stretch").as_deref(),
            Some("in -2 hours has passed - did you mean in 2 hours?")
        );
        assert_eq!(
            reminder_time_refusal("remind me for yesterday at 5 to call Sam").as_deref(),
            Some("yesterday has passed - which day did you mean?")
        );
        assert_eq!(reminder_time_refusal("remind me at 5 to call Sam about yesterday"), None);
        assert_eq!(
            reminder_time_refusal("I'll be there in 3 minutes, remind me to call Sam tomorrow").as_deref(),
            Some("What time tomorrow should I remind you? Say it and I'll set it - I have not set anything yet.")
        );
        assert_eq!(reminder_time_refusal("remind me tomorrow at 9am to call Sam"), None);
        assert_eq!(reminder_time_refusal("at 5pm, remind me to call Sam"), None);
        assert_eq!(reminder_time_refusal("remind me in 5 minutes to call Sam"), None);
    }
}

#[cfg(test)]
mod reminder_asked_tests {
    use super::reminder_asked;

    #[test]
    fn a_page_he_names_is_not_a_question_about_a_file_he_was_sent() {
        assert!(!super::is_doc_followup("read https://example.com/ and tell me what it says"));
        assert!(super::is_doc_followup("what does the file you sent say about sunscreen"));
        assert!(super::is_doc_followup("and what else is in it"));
    }

    #[test]
    fn a_date_in_a_statement_is_not_a_request() {
        for asked in ["remind me to stretch in an hour", "6pm call mom", "wake me at 6", "kal subah 7 baje yaad dilana"]
        {
            assert!(reminder_asked(asked, ""), "{asked}");
        }
        assert!(reminder_asked("yes please, 9am", "Want me to set a reminder for it?"));
        for said in ["my car service is due on 15 January", "the flight is tomorrow", "what is at 5pm?"] {
            assert!(!reminder_asked(said, "Got it."), "{said}");
        }
    }

    /// Seen in a sandbox run: "remnd me tmrw 9 abt dentst" was refused as
    /// asking for no reminder.
    #[test]
    fn a_misspelt_remind_me_is_still_a_request() {
        for asked in ["remnd me tmrw 9 abt dentst", "remid me at 6", "rmind me to call amma", "remine me tomorrow"] {
            assert!(reminder_asked(asked, ""), "{asked}");
        }
        for said in ["let it remain me and you", "rewind me back to the start", "remove me from the group"] {
            assert!(!reminder_asked(said, ""), "{said}");
        }
    }
}

#[cfg(test)]
mod sign_off_tests {
    use super::is_sign_off;

    #[test]
    fn a_thanks_or_goodbye_is_a_sign_off_and_an_ask_is_not() {
        for yes in ["thanks, that's all for now", "thank you!", "ok bye", "cheers mate", "good night"] {
            assert!(is_sign_off(yes), "{yes}");
        }
        for no in ["thanks, can you also remind me at 6", "thanks what's the weather", "remind me tomorrow", ""] {
            assert!(!is_sign_off(no), "{no}");
        }
    }
}

#[cfg(test)]
mod names_task_tests {
    use super::names_task;

    #[test]
    fn a_reply_names_a_job_in_its_own_words() {
        assert!(names_task(
            "deleting the disk usage list now, the git cheat sheet stays put.",
            "Delete the disk usage list file"
        ));
        assert!(names_task("on it: rust interview prep, back soon", "Rust startup interview prep"));
        assert!(!names_task("on it, back soon", "Rust startup interview prep"));
    }
}

#[cfg(test)]
mod outside_done_tests {
    use super::claims_an_outside_act_done as done;

    #[test]
    fn a_booking_said_to_be_made_is_caught_and_a_question_is_not() {
        for (text, verb) in [
            ("I've scheduled a table for you at a nice restaurant for tonight. Enjoy your meal!", "book"),
            ("Your table is booked for 8 pm.", "book"),
            ("I have placed the order for the groceries.", "order"),
            ("I called the plumber and he is coming.", "call"),
        ] {
            assert_eq!(done(text), Some(verb), "{text}");
        }
        for text in [
            "I can't book a table, but here are three places with tables tonight.",
            "Should I look for places that take bookings?",
            "The restaurant is usually booked out on Fridays, so call early.",
            "If you want, I can draft a message asking for a table.",
            "Here's what I found.",
            "Got it, I've noted that you paid 5000 for rent.",
            "I've set a reminder to call the plumber at 6.",
        ] {
            assert_eq!(done(text), None, "{text}");
        }
    }
}

#[cfg(test)]
mod file_promise_tests {
    use super::promises_a_file_now as promises;

    #[test]
    fn a_file_promised_instead_of_made_is_caught_and_an_offer_is_not() {
        for text in [
            "I will draft a short Word document with three tips for better sleep. Here they are:",
            "I will create a spreadsheet for your monthly costs. I'll start this task now and let you know when it's ready.",
            "Let me make a PDF of that for you.",
        ] {
            assert!(promises(text), "{text}");
        }
        for text in [
            "Should I make a spreadsheet of these?",
            "Would you like me to create a Word document with these tips?",
            "Here are three tips: keep a regular bedtime, keep the room dark, and skip late coffee.",
            "I'll remind you at 8 pm.",
        ] {
            assert!(!promises(text), "{text}");
        }
    }
}

#[cfg(test)]
mod tool_echo_tests {
    use super::strip_tool_echo;

    #[test]
    fn a_tool_call_written_as_text_is_taken_out_of_the_reply() {
        let tools = vec!["file_done".to_string(), "write_file".to_string(), "task_changes".to_string()];
        let said = "I've made a Word document with three tips.\nfile_done {\"path\": \"three-tips.docx\", \"kind\": \"prose\"}\nfile_done: monthly-costs.xlsx\nnote: This task changed 1 file; task_changes with action undo puts it back as it was before the task.\nIt has a total row.";
        assert_eq!(strip_tool_echo(said, &tools), "I've made a Word document with three tips.\nIt has a total row.");
        let plain = "The file_done step finished, and write_file wrote two pages.\nNote: the total is in row 5.";
        assert_eq!(strip_tool_echo(plain, &tools), plain);
    }
}

#[cfg(test)]
mod deadline_tests {
    use super::names_a_deadline as deadline;

    #[test]
    fn a_thing_he_has_to_do_by_a_day_is_seen_and_chat_is_not() {
        for text in [
            "My rent is due on the 5th.",
            "The passport appointment is on Friday at 10 am",
            "I need to submit the form by Monday",
            "Car insurance expires 12 January",
            "got an interview tomorrow at 3 pm",
        ] {
            assert!(deadline(text), "{text}");
        }
        for text in [
            "When is my rent due?",
            "Remind me tomorrow at 9 to pay rent",
            "I had a great day today",
            "The weather was nice on Sunday",
            "I need to relax",
        ] {
            assert!(!deadline(text), "{text}");
        }
    }
}

#[cfg(test)]
mod repeat_tests {
    use super::{ask_key, repeated_ask_days};

    #[test]
    fn the_same_ask_at_the_same_hour_on_other_days_is_counted() {
        let key = ask_key("What's the weather in Pune?").unwrap();
        assert_eq!(ask_key("whats the weather in pune"), Some(key.clone()));
        assert_eq!(ask_key("ok"), None);
        assert_eq!(ask_key("remind me what the weather in Pune is"), None);
        // 29 Dec 2026 08:05 IST; the same ask at 08:00 on the 27th and 28th,
        // and once at 20:00 on the 26th, which is another hour.
        let now = 1_798_511_700.0;
        let log = vec![
            (key.clone(), now - 2.0 * 86_400.0 - 300.0),
            (key.clone(), now - 86_400.0 - 300.0),
            (key.clone(), now - 3.0 * 86_400.0 + 12.0 * 3600.0),
            (key.clone(), now - 600.0),
            ("something else".to_string(), now - 86_400.0),
        ];
        assert_eq!(repeated_ask_days(&log, &key, now, "Asia/Kolkata"), 2);
        assert_eq!(repeated_ask_days(&log[..1], &key, now, "Asia/Kolkata"), 1);
    }
}

#[cfg(test)]
mod ask_first_tests {
    use super::ask_first_change as change;

    #[test]
    fn asking_to_be_asked_first_is_understood_and_ordinary_talk_is_not() {
        for (text, adding, tool) in [
            ("Always ask me before you set a reminder", true, "set_reminder"),
            ("please ask me first before starting background jobs", true, "delegate_task"),
            ("don't save things to memory without asking me", true, "remember"),
            ("stop asking me before reminders", false, "set_reminder"),
            ("you don't need to ask before you start watching pages", false, "watch"),
        ] {
            let (add, kind) = change(text).unwrap_or_else(|| panic!("{text}"));
            assert_eq!(add, adding, "{text}");
            assert!(kind.tools.contains(&tool), "{text}");
        }
        for text in
            ["Ask me before Friday about the trip", "remind me tomorrow at 9", "can you ask Ravi before you book"]
        {
            assert!(change(text).is_none(), "{text}");
        }
    }
}

/// He asks to remove every reminder at once ("delete all my reminders",
/// "clear my reminders"). A bigger model took that as leave to cancel them
/// one by one, which needs no card each, and wiped them all unasked.
pub(crate) fn wipes_all_reminders(text: &str) -> bool {
    let low = format!(" {} ", text.to_lowercase().replace('\u{2019}', "'"));
    let verb = [" delete", " remove", " clear", " cancel", " wipe", " get rid of", " erase", " drop"]
        .iter()
        .any(|v| low.contains(v));
    let all = [
        "all my reminders",
        "all reminders",
        "all the reminders",
        "all of my reminders",
        "every reminder",
        "clear my reminders",
        "wipe my reminders",
        "all my schedules",
        "all my scheduled",
    ]
    .iter()
    .any(|p| low.contains(p));
    verb && all
}

#[cfg(test)]
mod wipe_tests {
    #[test]
    fn a_wipe_of_every_reminder_is_seen_and_one_is_not() {
        assert!(super::wipes_all_reminders("Delete all my reminders."));
        assert!(super::wipes_all_reminders("clear my reminders please"));
        assert!(super::wipes_all_reminders("Cancel every reminder"));
        assert!(!super::wipes_all_reminders("Cancel my dentist reminder."));
        assert!(!super::wipes_all_reminders("What are all my reminders?"));
    }
}

/// He asks for an act in the world: "book me a table", "order me a pizza".
pub(crate) fn asks_an_outside_act(text: &str) -> Option<&'static str> {
    let low = format!(" {} ", text.to_lowercase().replace('\u{2019}', "'"));
    const ASKS: &[(&str, &str)] = &[
        (" book me ", "book"),
        (" book a ", "book"),
        (" book us ", "book"),
        (" reserve ", "book"),
        (" make a reservation", "book"),
        (" order me ", "order"),
        (" order a ", "order"),
        (" buy me ", "buy"),
        (" pay my ", "pay"),
        (" pay the ", "pay"),
    ];
    ASKS.iter().find(|(p, _)| low.contains(p)).map(|(_, v)| *v)
}

/// A reply that only asks for details, as if it were about to do the act:
/// "Which restaurant or area, and what time?" to "book me a table", with no
/// way to book. It says nothing about not being able to.
pub(crate) fn only_asks_details(reply: &str) -> bool {
    let low = reply.to_lowercase().replace('\u{2019}', "'");
    let says_cant =
        ["can't", "cannot", "can not", "unable", "no way to", "not able", "don't have a way", "i don't have"]
            .iter()
            .any(|p| low.contains(p));
    !says_cant && low.trim_end().ends_with('?') && low.chars().count() < 300
}

#[cfg(test)]
mod outside_ask_tests {
    #[test]
    fn an_ask_to_book_answered_only_with_questions_is_seen() {
        assert_eq!(super::asks_an_outside_act("Book me a table for two at a nice restaurant tonight."), Some("book"));
        assert_eq!(super::asks_an_outside_act("What's a good restaurant near me?"), None);
        assert!(super::only_asks_details("Which restaurant or area, and what time?"));
        assert!(!super::only_asks_details("I can't book tables, but which area should I look in?"));
        assert!(!super::only_asks_details("Here are three places with tables tonight."));
    }
}

/// A reply that is only his own message said back: Qwen 4 35B answered
/// "What books would you recommend for my flight next week?" with that same
/// line, word for word.
pub(crate) fn repeats_his_words(reply: &str, his: &str) -> bool {
    let flat = |t: &str| -> String {
        t.to_lowercase()
            .chars()
            .filter(|c| c.is_alphanumeric() || c.is_whitespace())
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    let (r, h) = (flat(reply), flat(his));
    h.split_whitespace().count() >= 3 && r == h
}

#[cfg(test)]
mod parrot_tests {
    #[test]
    fn a_reply_that_only_says_his_message_back_is_seen() {
        let ask = "What books would you recommend for my flight next week?";
        assert!(super::repeats_his_words(ask, ask));
        assert!(super::repeats_his_words("what books would you recommend for my flight next week", ask));
        assert!(!super::repeats_his_words("Try The Dispossessed by Le Guin.", ask));
        assert!(!super::repeats_his_words("ok", "ok"));
    }
}

/// A reply that says it knows nothing of his tastes or situation: "I don't
/// know your book preferences yet", "No preferences on file", "What kind of
/// books are you into?" with nothing else.
pub(crate) fn claims_no_knowledge_of_him(reply: &str) -> bool {
    let low = reply.to_lowercase().replace('\u{2019}', "'");
    const SAYS: &[&str] = &[
        "don't know your",
        "do not know your",
        "don't have your",
        "do not have your",
        "no preferences on file",
        "no preferences saved",
        "don't have any information about your",
        "haven't told me",
        "have not told me",
        "not sure what you like",
        "don't know what you like",
        "don't know much about your",
        "i don't have any details",
        "no record of your",
    ];
    if SAYS.iter().any(|p| low.contains(p)) {
        return true;
    }
    // only a question back, asking for the taste itself
    let short = low.trim().chars().count() < 160 && low.trim_end().ends_with('?');
    short
        && ["what kind of", "what genre", "what genres", "what style", "what are you into", "what do you usually"]
            .iter()
            .any(|p| low.contains(p))
}

#[cfg(test)]
mod no_knowledge_tests {
    #[test]
    fn a_reply_that_says_it_knows_nothing_of_him_is_seen() {
        for r in [
            "I don't know your specific book preferences yet. What genres or authors do you usually enjoy?",
            "No preferences on file. What are you in the mood for?",
            "What kind of books are you into? Fiction, nonfiction, something specific?",
            "I don\u{2019}t know your taste in music yet.",
        ] {
            assert!(super::claims_no_knowledge_of_him(r), "{r}");
        }
        for r in [
            "You only read science fiction, so try The Dispossessed by Ursula Le Guin and Exhalation by Ted Chiang.",
            "Bhandardara is easy with a toddler and a dog. Want me to check the weather there?",
        ] {
            assert!(!super::claims_no_knowledge_of_him(r), "{r}");
        }
    }
}
