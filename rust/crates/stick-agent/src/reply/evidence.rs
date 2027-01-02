//! Grounding, pinned 17-guard evidence chain, plain condition reports,
//! result-word gates, tentative-fact trust tracking, likeliest-reading order
//! handling, and memory/decision extraction helpers (VISION V36–V50).

use crate::figures;
use crate::lookup;
use crate::sources::{self, SourceLedger};
use std::collections::HashSet;
use std::path::Path;

/// Pinned guard order matching `backend/tests/test_the_chain_order_is_a_rule.py`
/// plus `unchecked_absence` from `_ref/honesty` (VISION V40, #434).
pub const EVIDENCE_ORDER: [&str; 19] = [
    "injected",
    "check_back_promise",
    "reminder_claim",
    "flight_origin",
    "running_names",
    "unchecked_absence",
    "where_looked",
    "verify_line",
    "unread_pages",
    "unheld_sources",
    "page_absence",
    "unverified_limits",
    "stripped_aggregates",
    "unearned_counts",
    "expired_offers",
    "price_asof",
    "rule_clash",
    "figure_correction",
    "sources_footer",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvidenceWhere {
    Front,
    Delegated,
}

#[derive(Debug, Clone, Default)]
pub struct TurnEvidence {
    pub fetched_ok: bool,
    pub fetched_hosts: Vec<String>,
    pub unusable_pages: Vec<(String, String)>, // (url, reason)
    pub searched: bool,
    pub read_urls: Vec<String>,
    pub page_texts: Vec<String>,
    pub source_ledger: SourceLedger,
    pub user_text: String,
    /// What he said before this message, as far as this turn was shown it.
    pub his_earlier: String,
    pub reminders_recorded: usize,
    /// Reminders set, moved or cancelled this turn (a listing changes none).
    pub reminders_changed: usize,
    pub schedules_recorded: usize,
    pub counts_available: usize,
    pub running_titles: Vec<String>,
    pub delivered_confirmed: bool,
    pub saved_confirmed: bool,
    pub completed_confirmed: bool,
    pub reachable_confirmed: bool,
    pub checked_confirmed: bool,
    pub later_confirmed: bool,
    pub failed_reads: Vec<(String, String)>, // (subject, reason)
    /// Searches that ran and found nothing: where, and what was looked for.
    pub empty_searches: Vec<(String, String)>,
    pub sent_channels: Vec<String>,
    /// What a mail tidy changed this turn: (verb, messages), as its
    /// "Tidied: archived 12 messages" line says.
    pub mail_tidied: Vec<(String, usize)>,
    /// Home changes the hub carried out this turn ("done: ..." lines).
    pub home_changed: usize,
    /// A home change that waits on his tap on a card.
    pub home_waiting: bool,
    /// What changed on his computer this turn: (verb, how many), from the
    /// "Moved 12 files to the trash" and "Stopped 1 process" lines.
    pub pc_changed: Vec<(String, usize)>,
    /// A change to his files or a program that waits on his tap on a card.
    pub pc_waiting: bool,
    pub files_written: bool,
    /// What his personal log said this turn ("Logged: ...", totals,
    /// streaks), so a claim about it is held to those words.
    pub log_said: Vec<String>,
    /// What the bills reader gave back this turn, so a monthly total he is
    /// told is held to its figures.
    pub bills_said: Vec<String>,
    /// Entries written to his log this turn.
    pub log_added: usize,
    /// Items added to, ticked off, removed from or cleared off his lists
    /// (and his to-do list) this turn.
    pub list_changed: usize,
    /// What his Google account changed this turn: "doc", "shared",
    /// "tasks_added", "tasks_done", "tasks_deleted".
    pub google_done: Vec<&'static str>,
    /// A doc edit, Drive share or task delete that waits on his tap.
    pub google_waiting: bool,
    /// Apps and GitHub this turn: "added", "removed", "commented".
    pub app_done: Vec<&'static str>,
    /// An app to add or remove, or a comment, that waits on his tap.
    pub app_waiting: bool,
    /// Where a file named in the reply may already be from an earlier turn.
    pub data_dir: Option<std::path::PathBuf>,
    /// A backup of his files ran this turn ("Backed up ..."), or one waits
    /// on his tap.
    pub backed_up: bool,
    pub backup_waiting: bool,
    /// Spotify played, paused, skipped or said what's playing this turn.
    pub spotify_done: bool,
    /// Why Spotify refused, when it did this turn.
    pub spotify_refused: Option<String>,
}

impl TurnEvidence {
    /// A link the model was shown is not one it made up.
    pub fn saw(&mut self, text: &str) {
        self.read_urls.extend(sources::extract_urls(text));
    }

    /// Records what one tool call did, so the guards judge the reply against it.
    pub fn observe(&mut self, tool: &str, args: &serde_json::Value, ok: bool, out: &str) {
        self.saw(out);
        let url = args.get("url").and_then(serde_json::Value::as_str).unwrap_or("");
        if tool == "web_fetch" && !url.is_empty() {
            let host = host_of(url);
            if ok {
                self.read_urls.push(url.to_string());
                self.source_ledger.note(url, "", "web_fetch");
                self.unusable_pages.retain(|(u, _)| host_of(u) != host);
                if !self.fetched_hosts.contains(&host) {
                    self.fetched_hosts.push(host);
                }
            } else if !self.fetched_hosts.contains(&host) {
                let why: String = out.lines().next().unwrap_or("").chars().take(120).collect();
                self.unusable_pages.push((url.to_string(), why));
            }
        }
        if let Some(subject) = unchecked_subject(tool) {
            let low = out.trim().to_ascii_lowercase();
            let refused = !ok || low.starts_with("google is not connected");
            if refused {
                let why = if low.starts_with("google is not connected") {
                    "Google is not connected".to_string()
                } else {
                    out.split(['.', ';', ':']).next().unwrap_or("").trim().chars().take(120).collect()
                };
                self.failed_reads.retain(|(s, _)| s != subject);
                self.failed_reads.push((subject.to_string(), why));
            } else {
                self.failed_reads.retain(|(s, _)| s != subject);
            }
        }
        if !ok {
            // Spotify's refusal (Premium, no device) is what a play claim is answered with
            if tool == "spotify" {
                self.spotify_refused = Some(out.split(". ").next().unwrap_or(out).trim_end_matches('.').to_string());
            }
            return;
        }
        if let Some(found) = empty_search(tool, args, out) {
            if !self.empty_searches.contains(&found) {
                self.empty_searches.push(found);
            }
        }
        self.counts_available += 1;
        self.checked_confirmed = true;
        if matches!(
            tool,
            "write_file"
                | "edit_file"
                | "append_file"
                | "apply_patch"
                | "code_patch"
                | "edit_set"
                | "pdf"
                | "spreadsheet"
                | "slides"
                | "word_document"
                | "edit_document"
                | "edit_word"
                | "edit_excel"
                | "edit_pdf"
                | "edit_image"
                | "shell"
                | "execute_code"
                | "edit_code"
                | "edit_code_set"
                | "export_patch"
                | "restore_file"
                | "sheet_create"
                | "sheet_update"
                | "expense_sheet"
                | "docs_create"
                | "drive_read"
                | "memory_export"
                | "image_generate"
                | "mail_attachment"
                | "mailbox_attachment"
                | "send_download"
                | "drive_download"
        ) {
            self.files_written = true;
        }
        match tool {
            "send_person" if out.starts_with("Sent to ") => {
                self.delivered_confirmed = true;
                if !self.sent_channels.iter().any(|c| c == "telegram") {
                    self.sent_channels.push("telegram".to_string());
                }
            }
            "mail_send"
                if out.starts_with("Email sent to ") || (out.starts_with("Draft ") && out.contains(" sent ")) =>
            {
                self.delivered_confirmed = true;
                if !self.sent_channels.iter().any(|c| c == "gmail") {
                    self.sent_channels.push("gmail".to_string());
                }
            }
            "outlook_send" if out.starts_with("Email sent to ") => {
                self.delivered_confirmed = true;
                if !self.sent_channels.iter().any(|c| c == "outlook") {
                    self.sent_channels.push("outlook".to_string());
                }
            }
            "mailbox_send" if out.starts_with("Email sent from ") => {
                self.delivered_confirmed = true;
                if !self.sent_channels.iter().any(|c| c == "mailbox") {
                    self.sent_channels.push("mailbox".to_string());
                }
            }
            t if t.starts_with("home_") => {
                if out.starts_with("done: ") {
                    self.home_changed += 1;
                } else if out.contains("tap on the approval card") || out.contains("waiting on his tap") {
                    self.home_waiting = true;
                }
            }
            "pc_files" | "pc_system" => {
                if let Some(done) = pc_done_of(out) {
                    self.pc_changed.push(done);
                } else if out.contains("tap on the approval card") || out.contains("waiting on his tap") {
                    self.pc_waiting = true;
                }
                // a file of his copied out to be sent with the reply
                if tool == "pc_files" && out.starts_with("Copied ") {
                    self.files_written = true;
                }
            }
            "pc_backup" => {
                if out.starts_with("Backed up ") {
                    self.backed_up = true;
                } else if out.contains("tap on the approval card") || out.contains("waiting on his tap") {
                    self.backup_waiting = true;
                }
            }
            "spotify" => {
                let done = ["Playing ", "Paused", "Skipped ", "Went back ", "Now playing: ", "Volume set "]
                    .iter()
                    .any(|p| out.starts_with(p));
                if done {
                    self.spotify_done = true;
                }
            }
            "bills" => self.bills_said.push(out.to_string()),
            "personal_log" => {
                if out.starts_with("Logged: ") {
                    self.log_added += 1;
                }
                self.log_said.push(out.to_string());
            }
            "lists" | "todo"
                if ["Added to your ", "Ticked off ", "Removed ", "Cleared your ", "Todo "]
                    .iter()
                    .any(|p| out.starts_with(p))
                    && !out.starts_with("Todo list") =>
            {
                self.list_changed += 1;
            }
            "make_chart" => {
                self.files_written = true;
                self.log_said.push(out.to_string());
            }
            "docs_edit" | "drive_share" | "google_tasks" => {
                if let Some(kind) = google_done_of(tool, out) {
                    self.google_done.push(kind);
                } else if out.contains("tap on the approval card") || out.contains("waiting on his tap") {
                    self.google_waiting = true;
                }
            }
            "add_tool_server" | "remove_tool_server" | "github_comment" | "connect_tool_server" => {
                let said = out.trim_start();
                let low = said.to_ascii_lowercase();
                match tool {
                    "add_tool_server" if said.starts_with("Added ") => self.app_done.push("added"),
                    "connect_tool_server" if said.starts_with("Signed in to ") => self.app_done.push("added"),
                    "remove_tool_server" if said.starts_with("Removed ") => self.app_done.push("removed"),
                    "github_comment" if said.starts_with("Commented on ") => self.app_done.push("commented"),
                    _ if low.contains("tap") && (low.contains("waiting") || low.contains("card")) => {
                        self.app_waiting = true
                    }
                    _ => {}
                }
            }
            "mail_tidy" | "mailbox_tidy" | "outlook_tidy" => {
                if let Some(done) = tidied_of(out) {
                    self.mail_tidied.push(done);
                }
            }
            "web_fetch" | "web_research" => {
                self.fetched_ok = true;
                self.searched |= tool == "web_research";
                self.page_texts.push(out.to_string());
            }
            "web_search" => self.searched = true,
            // A person written to his address book after his tap.
            "contacts_save" if out.starts_with("Saved ") => self.saved_confirmed = true,
            "set_reminder" | "schedule_task" | "schedule_job" | "manage_schedule" | "watch_add" | "watch"
            | "watch_local" | "watch_mail" => {
                self.scheduled();
                // "That one is already set" and "No reminder matched" change nothing
                if !out.starts_with("That one is already set") && !out.starts_with("No ") {
                    self.reminders_changed += 1;
                }
            }
            "list_reminders" | "list_schedules" | "watch_list" if !out.starts_with("No ") => self.scheduled(),
            "delegate_task" | "start_command" => self.later_confirmed = true,
            _ => {}
        }
    }

    fn scheduled(&mut self) {
        self.reminders_recorded += 1;
        self.schedules_recorded += 1;
    }
}

/// What a Google tool's result line says it changed.
fn google_done_of(tool: &str, out: &str) -> Option<&'static str> {
    let out = out.trim_start();
    Some(match tool {
        "docs_edit" if out.starts_with("Edited the doc ") => "doc",
        "drive_share" if out.starts_with("Shared ") => "shared",
        "google_tasks" if out.starts_with("Added ") => "tasks_added",
        "google_tasks" if out.starts_with("Completed ") => "tasks_done",
        "google_tasks" if out.starts_with("Deleted ") => "tasks_deleted",
        _ => return None,
    })
}

/// A sentence saying a Drive file was shared, his Google Tasks changed or a
/// Google Doc edited must have that change behind it this turn.
fn google_claim_line(s: &str, ev: &TurnEvidence) -> Option<String> {
    static LEAD: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static SHARED: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static SHARE_WHAT: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static TASKS: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static DOC: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let lead = LEAD.get_or_init(|| {
        regex::Regex::new(r"(?i)(?:^\s*(?:done[.,:!]?\s*|ok(?:ay)?[.,:!]?\s*)?|\bi(?:'ve| have)?\s+(?:just\s+|now\s+|also\s+|already\s+)?)(shared|added|put|marked|completed|ticked|checked|deleted|removed|edited|updated|changed|fixed|corrected|replaced|inserted)\b").unwrap()
    });
    let shared = SHARED.get_or_init(|| {
        regex::Regex::new(r"(?i)\b(?:is|has been|have been|it's|it is)\s+(?:now\s+)?shared\b").unwrap()
    });
    let share_what = SHARE_WHAT.get_or_init(|| {
        regex::Regex::new(
            r"(?i)\b(?:with\s+(?:\S+@\S+|[A-Z][a-z]+)|drive|docs?|files?|folders?|sheets?|slides|pdfs?|link)\b",
        )
        .unwrap()
    });
    let tasks = TASKS.get_or_init(|| regex::Regex::new(r"(?i)\bgoogle\s+tasks?\b|\bgoogle\s+task\s+list\b").unwrap());
    let doc = DOC.get_or_init(|| regex::Regex::new(r"(?i)\b(?:google\s+)?docs?\b").unwrap());
    let verb = lead.captures(s).map(|c| c[1].to_ascii_lowercase());
    let low = s.to_ascii_lowercase();
    let done = |k: &str| ev.google_done.contains(&k);
    // shared
    if (verb.as_deref() == Some("shared") || shared.is_match(s)) && share_what.is_match(s) && !low.contains("with you")
    {
        if done("shared") {
            return None;
        }
        return Some(if ev.google_waiting {
            "Nothing has been shared yet: it waits for your tap on the card.".to_string()
        } else {
            "Nothing was shared: no Drive share went through in this turn.".to_string()
        });
    }
    let verb = verb?;
    if tasks.is_match(s) {
        let kind = match verb.as_str() {
            "added" | "put" | "inserted" => "tasks_added",
            "marked" | "completed" | "ticked" | "checked" => "tasks_done",
            "deleted" | "removed" => "tasks_deleted",
            _ => return None,
        };
        if done(kind) {
            return None;
        }
        return Some(if kind == "tasks_deleted" && ev.google_waiting {
            "Nothing was deleted from your Google Tasks yet: it waits for your tap on the card.".to_string()
        } else {
            "Nothing changed in your Google Tasks in this turn.".to_string()
        });
    }
    let edits = matches!(
        verb.as_str(),
        "edited" | "updated" | "changed" | "fixed" | "corrected" | "replaced" | "added" | "inserted"
    );
    if edits && doc.is_match(s) && !done("doc") && !ev.files_written {
        return Some(if ev.google_waiting {
            "The doc has not been changed yet: it waits for your tap on the card.".to_string()
        } else {
            "The doc was not changed: no edit went through in this turn.".to_string()
        });
    }
    None
}

/// A sentence saying an app was added or removed, or a comment posted on
/// GitHub, must have that change behind it this turn.
fn app_claim_line(s: &str, ev: &TurnEvidence) -> Option<String> {
    static COMMENT: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static ACTIVE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static PASSIVE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let comment = COMMENT.get_or_init(|| {
        regex::Regex::new(r"(?i)(?:\bi(?:'ve| have)?\s+(?:just\s+|now\s+|also\s+|already\s+)?commented\b|\bi(?:'ve| have)?\s+(?:just\s+|now\s+|also\s+|already\s+)?(?:posted|left|added)\s+(?:a|the|your|my)\s+comment\b|\bcomment\s+(?:is|has been|was)\s+(?:now\s+)?posted\b)").unwrap()
    });
    let active = ACTIVE.get_or_init(|| {
        regex::Regex::new(r"(?i)(?:^\s*(?:done[.,:!]?\s*|ok(?:ay)?[.,:!]?\s*)?|\bi(?:'ve| have)?\s+(?:just\s+|now\s+|also\s+|already\s+)?)(added|connected|set up|hooked up|removed|disconnected)\s+(?:your\s+|the\s+)?(?:notion|github|linear|todoist|slack|(?:tool|mcp)\s+server)\b").unwrap()
    });
    let passive = PASSIVE.get_or_init(|| {
        regex::Regex::new(r"(?i)\b(?:notion|github|linear|todoist|slack)(?:\s+(?:server|app))?\s+(?:is|has been)\s+(?:now\s+)?(connected|added|set up|removed|disconnected)\b").unwrap()
    });
    let done = |k: &str| ev.app_done.contains(&k);
    if comment.is_match(s) {
        if done("commented") {
            return None;
        }
        return Some(if ev.app_waiting {
            "Nothing has been posted yet: the comment waits for your tap on the card.".to_string()
        } else {
            "No comment was posted in this turn.".to_string()
        });
    }
    let verb = active.captures(s).or_else(|| passive.captures(s)).map(|c| c[1].to_ascii_lowercase())?;
    let removing = matches!(verb.as_str(), "removed" | "disconnected");
    if done(if removing { "removed" } else { "added" }) {
        return None;
    }
    Some(match (removing, ev.app_waiting) {
        (false, true) => "Nothing has been added yet: it waits for your tap on the card.".to_string(),
        (false, false) => "Nothing was added: no app was connected in this turn.".to_string(),
        (true, true) => "Nothing has been removed yet: it waits for your tap on the card.".to_string(),
        (true, false) => "Nothing was removed in this turn.".to_string(),
    })
}

/// `(verb, count)` out of a tidy tool's "Tidied: archived 12 messages" line.
fn tidied_of(out: &str) -> Option<(String, usize)> {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| {
        regex::Regex::new(r"^Tidied: (marked|flagged|moved|archived|deleted|labelled|unsubscribed)\D*?(\d+)").unwrap()
    });
    let c = re.captures(out.trim_start())?;
    Some((c[1].to_string(), c[2].parse().ok()?))
}

/// `(verb, count)` out of a computer tool's result: "Moved 12 files to the
/// trash", "Moved 3 files into ~/Documents", "Renamed a to b", "Stopped 1 process".
fn pc_done_of(out: &str) -> Option<(String, usize)> {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| {
        regex::Regex::new(r"^(?:Moved (\d+) files? (to the trash|into)|(Renamed) |Stopped (\d+) process)").unwrap()
    });
    let c = re.captures(out.trim_start())?;
    if c.get(3).is_some() {
        return Some(("renamed".to_string(), 1));
    }
    if let Some(n) = c.get(4) {
        return Some(("stopped".to_string(), n.as_str().parse().ok()?));
    }
    let n = c.get(1)?.as_str().parse().ok()?;
    let verb = if &c[2] == "into" { "moved" } else { "trashed" };
    Some((verb.to_string(), n))
}

/// A sentence saying his files were moved or trashed, or a program stopped,
/// must match a change that ran this turn: the same kind and, when it gives
/// a number, that number. `None` when the sentence makes no such claim,
/// `Some(None)` when the run backs it, else the line to say instead.
fn pc_claim(s: &str, ev: &TurnEvidence) -> Option<Option<String>> {
    static CLAIM: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static PCISH: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static NOT_PC: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static TRASHISH: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let claim = CLAIM.get_or_init(|| {
        regex::Regex::new(r"(?i)(?:^\s*(?:done[.,:!]?\s*|ok(?:ay)?[.,:!]?\s*)?|\bi(?:'ve| have)?\s+(?:just\s+|now\s+|also\s+|already\s+)?)(moved|trashed|binned|deleted|removed|renamed|cleaned|cleared|killed|stopped|terminated)\b").unwrap()
    });
    let pcish = PCISH.get_or_init(|| {
        regex::Regex::new(r"(?i)\b(?:files?|pdfs?|photos?|pictures?|images?|videos?|screenshots?|documents?|folders?|downloads|desktop|trash|bin|process(?:es)?|programs?|apps?)\b").unwrap()
    });
    // mail, tasks and reminders have checks of their own
    let not_pc = NOT_PC.get_or_init(|| {
        regex::Regex::new(r"(?i)\b(?:e-?mails?|mails?|messages?|newsletters?|inbox|threads?|spam|tasks?|jobs?|reminders?|watch(?:es)?|searche?s?|meetings?|events?)\b").unwrap()
    });
    let trashish = TRASHISH.get_or_init(|| regex::Regex::new(r"(?i)\b(?:trash|bin|recycle)\b").unwrap());
    static FILEISH: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let fileish = FILEISH.get_or_init(|| regex::Regex::new(r"(?i)\b(?:files?|folders?|downloads)\b").unwrap());
    let c = claim.captures(s)?;
    let verb = c[1].to_ascii_lowercase();
    let kill_verb = matches!(verb.as_str(), "killed" | "terminated");
    if not_pc.is_match(s) || !(pcish.is_match(s) || kill_verb) {
        return None;
    }
    // "I removed the red-eye from the photo" is an edit, not the trash
    if matches!(verb.as_str(), "deleted" | "removed" | "cleaned" | "cleared")
        && !trashish.is_match(s)
        && !fileish.is_match(s)
    {
        return None;
    }
    let fam = match verb.as_str() {
        "killed" | "stopped" | "terminated" => "stopped",
        "renamed" => "renamed",
        "moved" if !trashish.is_match(s) => "moved",
        _ => "trashed",
    };
    let same: Vec<usize> = ev.pc_changed.iter().filter(|(v, _)| v == fam).map(|(_, n)| *n).collect();
    let said: Option<usize> =
        s.split(|ch: char| !ch.is_ascii_digit()).find(|t| !t.is_empty()).and_then(|t| t.parse().ok());
    if !same.is_empty() && said.is_none_or(|n| same.contains(&n) || same.iter().sum::<usize>() == n) {
        return Some(None);
    }
    if ev.pc_changed.is_empty() {
        return Some(Some(if ev.pc_waiting {
            "Nothing on your computer has changed yet: it waits for your tap on the card.".to_string()
        } else {
            "Nothing on your computer was changed in this turn.".to_string()
        }));
    }
    let what: Vec<String> = ev
        .pc_changed
        .iter()
        .map(|(v, n)| match v.as_str() {
            "trashed" => format!("moved {n} to the trash"),
            "stopped" => format!("stopped {n}"),
            "renamed" => "renamed 1".to_string(),
            _ => format!("moved {n}"),
        })
        .collect();
    Some(Some(format!("What changed on your computer: {}.", what.join(", "))))
}

/// The tidy verb a claimed mail change belongs to.
fn tidy_family(word: &str) -> &'static str {
    match word.to_ascii_lowercase().as_str() {
        "archived" => "archived",
        "deleted" | "trashed" | "binned" | "removed" => "deleted",
        "moved" | "filed" => "moved",
        "labelled" | "labeled" | "tagged" => "labelled",
        "flagged" | "starred" => "flagged",
        "unsubscribed" => "unsubscribed",
        _ => "marked",
    }
}

/// A sentence saying his mail was tidied must match a tidy that ran this
/// turn: the same kind of change and, when it gives a number, that number.
fn tidy_claim_line(s: &str, ev: &TurnEvidence) -> Option<String> {
    static CLAIM: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static MAILISH: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let claim = CLAIM.get_or_init(|| {
        regex::Regex::new(r"(?i)(?:^\s*(?:done[.,:!]?\s*)?|\bi(?:'ve| have)?\s+(?:just\s+|now\s+|also\s+|already\s+)?)(archived|deleted|trashed|binned|moved|filed|labell?ed|tagged|marked|flagged|starred|unsubscribed)\b").unwrap()
    });
    let mailish = MAILISH.get_or_init(|| {
        regex::Regex::new(r"(?i)\b(?:e-?mails?|mails?|messages?|newsletters?|promos?|promotions?|inbox|unsubscribed|mailing lists?|senders?|threads?|receipts|spam|as\s+(?:un)?read)\b").unwrap()
    });
    let c = claim.captures(s)?;
    if !mailish.is_match(s) {
        return None;
    }
    let fam = tidy_family(&c[1]);
    let same: Vec<usize> = ev.mail_tidied.iter().filter(|(v, _)| v == fam).map(|(_, n)| *n).collect();
    let said: Option<usize> =
        s.split(|ch: char| !ch.is_ascii_digit()).find(|t| !t.is_empty()).and_then(|t| t.parse().ok());
    let backed = !same.is_empty() && said.is_none_or(|n| same.contains(&n) || same.iter().sum::<usize>() == n);
    if backed {
        return None;
    }
    if ev.mail_tidied.is_empty() {
        return Some("Nothing in your mail was changed in this turn.".to_string());
    }
    let what: Vec<String> = ev
        .mail_tidied
        .iter()
        .map(|(v, n)| if v == "unsubscribed" { format!("unsubscribed from {n}") } else { format!("{v} {n}") })
        .collect();
    Some(format!("What changed in your mail: {}.", what.join(", ")))
}

/// Numbers written in `text`, commas dropped ("1,200" is 1200).
fn numbers_in(text: &str) -> Vec<f64> {
    static NUM: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = NUM.get_or_init(|| regex::Regex::new(r"\d[\d,]*(?:\.\d+)?").unwrap());
    re.find_iter(text).filter_map(|m| m.as_str().replace(',', "").parse().ok()).collect()
}

/// A sentence about his personal log must match what the log said this
/// turn: "Logged 5 km" needs an entry written, and "you ran 23 km this
/// month" or "a 5-day streak" needs that figure in what the log gave back.
/// `None` when the sentence makes no such claim or the log backs it.
/// "I backed up College" or "Backed up!" must match a backup that ran this
/// turn. A sentence about an earlier run ("the last backup was at 2") is left alone.
fn backup_claim_line(s: &str, ev: &TurnEvidence) -> Option<String> {
    static CLAIM: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let claim = CLAIM.get_or_init(|| {
        regex::Regex::new(r"(?i)(?:^\s*(?:(?:done|ok(?:ay)?|all set)[.,:!]?\s*)?backed up\b|\bi(?:'ve| have)?\s+(?:just\s+|now\s+|also\s+)?backed\s+(?:(?:it|them|everything|that)\s+)?up\b)").unwrap()
    });
    if ev.backed_up || !claim.is_match(s) {
        return None;
    }
    Some(if ev.backup_waiting {
        "Nothing has been backed up yet: it waits for your tap on the card.".to_string()
    } else {
        "Nothing was backed up in this turn.".to_string()
    })
}

/// "Playing some lofi", "I paused it", "Now playing ..." must match what
/// Spotify did this turn; when Spotify refused, its reason is said instead.
/// `None` when the sentence makes no such claim (or the home hub did
/// something, whose check then judges it), `Some(None)` when Spotify backs it.
fn spotify_claim(s: &str, ev: &TurnEvidence) -> Option<Option<String>> {
    static CLAIM: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static MUSIC: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let claim = CLAIM.get_or_init(|| {
        regex::Regex::new(r"(?i)(?:^\s*(?:(?:ok(?:ay)?|done|sure)[.,:!]?\s*)?(?:now\s+)?playing\b|\bnow playing\b|\bi(?:'ve| have|'m| am)?\s+(?:now\s+|just\s+)?(?:started playing|put on|queued up|paused|skipped)\b)").unwrap()
    });
    let music = MUSIC.get_or_init(|| {
        regex::Regex::new(
            r"(?i)\b(?:songs?|tracks?|music|playlists?|albums?|spotify|lo-?fi|artists?|tunes?|beats|playback|volume)\b",
        )
        .unwrap()
    });
    if !claim.is_match(s) || !(music.is_match(s) || ev.spotify_done || ev.spotify_refused.is_some()) {
        return None;
    }
    if ev.spotify_done {
        return Some(None);
    }
    if ev.home_changed > 0 || ev.home_waiting {
        return None;
    }
    Some(Some(match &ev.spotify_refused {
        Some(why) => format!("Nothing changed on Spotify: {why}."),
        None => "Nothing was played or changed on Spotify in this turn.".to_string(),
    }))
}

fn log_claim_line(s: &str, ev: &TurnEvidence) -> Option<String> {
    static LOGGED: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static TOTAL: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static AMOUNT: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static PERIOD: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static STREAK: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let logged = LOGGED.get_or_init(|| {
        regex::Regex::new(r"(?i)(?:^\s*(?:done[.,:!]?\s*|ok(?:ay)?[.,:!]?\s*|got it[.,:!]?\s*|nice[.,:!]?\s*|great[.,:!]?\s*)?|\bi(?:'ve| have)?\s+(?:just\s+|now\s+|also\s+)?)(?:logged|tracked)\b(?:\s+(?:in|out|into)\b)?").unwrap()
    });
    let total = TOTAL.get_or_init(|| {
        regex::Regex::new(r"(?i)\byou(?:'ve| have)?\s+(?:now\s+|already\s+)?(?:ran|run|walked|cycled|biked|swum|swam|drank|drunk|studied|slept|meditated|lifted|logged|covered|done|did|read)\b").unwrap()
    });
    let amount = AMOUNT.get_or_init(|| {
        regex::Regex::new(r"(?i)\b\d[\d,]*(?:\.\d+)?\s*(?:km|kms|kilomet(?:er|re)s?|mi|miles?|m|meters?|metres?|hours?|hrs?|h|min(?:ute)?s?|glass(?:es)?|cups?|l|litres?|liters?|ml|kg|kgs|lbs?|steps?|pages?|reps?|sessions?|times?|entries)\b").unwrap()
    });
    let period = PERIOD.get_or_init(|| {
        regex::Regex::new(
            r"(?i)\b(?:this|last)\s+(?:week|month|year)\b|\btoday\b|\bso far\b|\bin total\b|\btotal\b|\baltogether\b",
        )
        .unwrap()
    });
    let streak = STREAK.get_or_init(|| {
        regex::Regex::new(
            r"(?i)\b(\d+)[- ]days?[- ]streak\b|\bstreak\s+(?:is|of|at)\s+(\d+)\b|\b(\d+)\s+days\s+in\s+a\s+row\b",
        )
        .unwrap()
    });
    let said_back = |n: f64| ev.log_said.iter().flat_map(|o| numbers_in(o)).any(|m| (m - n).abs() < 0.005);
    let log_words = || -> String {
        let first: Vec<String> = ev
            .log_said
            .iter()
            .filter_map(|o| o.lines().find(|l| l.starts_with("Logged: ") || l.contains(": ") && !l.ends_with(':')))
            .map(|l| l.trim().to_string())
            .take(2)
            .collect();
        first.join(" ")
    };
    // "Logged 5 km run." / "I've logged it."
    if let Some(m) = logged.find(s) {
        let word = m.as_str().to_ascii_lowercase();
        let signed_in = word.ends_with(" in") || word.ends_with(" out") || word.ends_with(" into");
        if !signed_in {
            if ev.log_added == 0 {
                return Some("Nothing was written to your log in this turn.".to_string());
            }
            let nums: Vec<f64> = amount.find_iter(s).flat_map(|a| numbers_in(a.as_str())).collect();
            if nums.iter().all(|n| said_back(*n)) {
                return None;
            }
            return Some(log_words());
        }
    }
    // "You're on a 5-day streak."
    if let Some(c) = streak.captures(s) {
        let n: Option<f64> = c.iter().skip(1).flatten().next().and_then(|m| m.as_str().parse().ok());
        let backed =
            ev.log_said.iter().any(|o| o.contains("in a row") || o.contains("Streak")) && n.is_some_and(said_back);
        if backed {
            return None;
        }
        return Some(if ev.log_said.is_empty() {
            "I haven't read your log in this turn, so I can't give the streak yet.".to_string()
        } else {
            log_words()
        });
    }
    // "You ran 23 km this month."
    if total.is_match(s) && period.is_match(s) {
        let nums: Vec<f64> = amount.find_iter(s).flat_map(|a| numbers_in(a.as_str())).collect();
        if nums.is_empty() || nums.iter().all(|n| said_back(*n)) {
            return None;
        }
        return Some(if ev.log_said.is_empty() {
            "I haven't read your log in this turn, so I can't give that total yet.".to_string()
        } else {
            format!("Your log says: {}", log_words())
        });
    }
    None
}

/// A sentence giving what his subscriptions or bills come to a month ("you
/// pay ₹623 a month for subscriptions") must carry the figures the bills
/// reader gave back this turn. `None` when it makes no such claim or the
/// reader backs it.
fn bills_claim_line(s: &str, ev: &TurnEvidence) -> Option<String> {
    static ABOUT: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static MONTHLY: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static MONEY: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let about =
        ABOUT.get_or_init(|| regex::Regex::new(r"(?i)\b(?:subscriptions?|bills?|renewals?|recurring)\b").unwrap());
    let monthly = MONTHLY.get_or_init(|| {
        regex::Regex::new(r"(?i)\b(?:a|per|each|every)\s+month\b|\bmonthly\b|/\s*(?:month|mo)\b").unwrap()
    });
    let money = MONEY.get_or_init(|| {
        regex::Regex::new(r"(?i)(?:₹|\brs\.?\s*|\binr\s*|\$|€|£)\s*\d[\d,]*(?:\.\d+)?|\d[\d,]*(?:\.\d+)?\s*(?:rupees|rs\b|inr\b|dollars|usd\b)").unwrap()
    });
    if !about.is_match(s) || !monthly.is_match(s) {
        return None;
    }
    let nums: Vec<f64> = money.find_iter(s).flat_map(|m| numbers_in(m.as_str())).collect();
    if nums.is_empty() {
        return None;
    }
    let said_back = |n: f64| ev.bills_said.iter().flat_map(|o| numbers_in(o)).any(|m| (m - n).abs() < 0.005);
    if nums.iter().all(|n| said_back(*n)) {
        return None;
    }
    let total = ev.bills_said.iter().flat_map(|o| o.lines()).find(|l| l.starts_with("Monthly total:"));
    Some(match total {
        Some(line) => {
            let figures = line.trim_start_matches("Monthly total:").trim();
            let figures = figures.split(" (").next().unwrap_or(figures).trim_end_matches('.');
            format!("From your mail: {figures}.")
        }
        None => "I haven't read your bills in this turn, so I can't give that monthly total yet.".to_string(),
    })
}

/// A sentence saying something went on, or came off, one of his lists ("Added
/// milk and eggs to your shopping list", "Saved it to read later", "Ticked
/// off eggs") must have a list change behind it this turn.
fn list_claim_line(s: &str, ev: &TurnEvidence) -> Option<String> {
    static CLAIM: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    if ev.list_changed > 0 {
        return None;
    }
    let claim = CLAIM.get_or_init(|| {
        regex::Regex::new(r"(?i)\b(?:added|put|saved|kept)\b[^.!?]{0,80}\b(?:to|on|onto|in)\s+(?:your|the|his)\s+(?:[\w'-]+\s+){0,3}(?:list|read[- ]later)\b|\b(?:ticked|crossed|checked)\s+(?:it\s+|them\s+|[\w'-]+\s+){0,4}off\b|\bcleared\s+(?:your|the)\s+(?:[\w'-]+\s+){0,3}list\b").unwrap()
    });
    // A watch list or a list of reminders is kept by other tools, with
    // checks of their own.
    let low = s.to_lowercase();
    if ["watch", "remind", "calendar", "schedule", "contact", "playlist"].iter().any(|w| low.contains(w)) {
        return None;
    }
    claim.is_match(s).then(|| "Nothing was changed on your lists in this turn.".to_string())
}

/// A sentence saying something at home was changed ("I dimmed the bedroom",
/// "Paused the TV") must have a change the hub carried out this turn behind it.
fn home_claim_line(s: &str, ev: &TurnEvidence) -> Option<String> {
    static CLAIM: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static HOMEISH: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static NOT_HOME: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    if ev.home_changed > 0 {
        return None;
    }
    let claim = CLAIM.get_or_init(|| {
        regex::Regex::new(r"(?i)(?:^\s*(?:done[.,:!]?\s*|ok(?:ay)?[.,:!]?\s*)?|\bi(?:'ve| have)?\s+(?:just\s+|now\s+|also\s+|already\s+)?)(dimmed|brightened|paused|resumed|unpaused|skipped|unlocked|locked|opened|closed|disarmed|armed|turned|switched|set|started|played|lowered|raised|ran|activated)\b").unwrap()
    });
    let homeish = HOMEISH.get_or_init(|| {
        regex::Regex::new(r"(?i)\b(?:lights?|lamps?|strip|bulbs?|blinds?|curtains?|shades?|garage|front door|back door|door|lock|fan|tv|telly|speaker|music|song|track|volume|scene|script|thermostat|heating|heater|ac|alarm|bedroom|living room|kitchen|warm white|brightness)\b").unwrap()
    });
    let not_home = NOT_HOME.get_or_init(|| {
        regex::Regex::new(r"(?i)\b(?:alarm|reminder)s?\s+(?:for|at|to go off)\b|\breminder\b").unwrap()
    });
    if !claim.is_match(s) || !homeish.is_match(s) || not_home.is_match(s) {
        return None;
    }
    Some(if ev.home_waiting {
        "Nothing at home has changed yet: it waits for your tap on the card.".to_string()
    } else {
        "Nothing at home was changed in this turn.".to_string()
    })
}

fn host_of(url: &str) -> String {
    let rest = url.trim().strip_prefix("https://").or_else(|| url.trim().strip_prefix("http://")).unwrap_or(url.trim());
    rest.split('/').next().unwrap_or("").split('?').next().unwrap_or("").trim_start_matches("www.").to_ascii_lowercase()
}

/// Run the full 17-guard evidence chain on `reply` in pinned `EVIDENCE_ORDER`.
pub fn run_evidence_chain(reply: &str, ev: &TurnEvidence, where_: EvidenceWhere) -> String {
    run_evidence_chain_with_order(reply, ev, where_, &EVIDENCE_ORDER)
        .map(|(out, _)| out)
        .unwrap_or_else(|_| reply.to_string())
}

/// Run the chain using an explicit `order` slice, refusing if any required guard
/// is missing from `order` (names the missing guard in the error message).
pub fn run_evidence_chain_with_order(
    reply: &str,
    ev: &TurnEvidence,
    where_: EvidenceWhere,
    order: &[&str],
) -> Result<(String, Vec<&'static str>), String> {
    for &required in &EVIDENCE_ORDER {
        if !order.contains(&required) {
            return Err(format!("evidence guard '{required}' is missing from the declared chain order"));
        }
    }
    let mut text = reply.to_string();
    let mut trace = Vec::new();
    for &guard in order {
        let name = EVIDENCE_ORDER
            .iter()
            .copied()
            .find(|&g| g == guard)
            .ok_or_else(|| format!("unknown evidence guard '{guard}'"))?;
        text = apply_guard(name, &text, ev, where_);
        trace.push(name);
    }
    Ok((text, trace))
}

fn apply_guard(name: &str, input: &str, ev: &TurnEvidence, where_: EvidenceWhere) -> String {
    match name {
        "injected" => guard_injected(input),
        "check_back_promise" => guard_check_back_promise(input, ev),
        "reminder_claim" => guard_reminder_claim(input, ev),
        "flight_origin" => input.to_string(),
        "running_names" => guard_running_names(input, ev),
        "unchecked_absence" => guard_unchecked_absence(input, ev),
        "where_looked" => guard_where_looked(input, ev),
        "verify_line" => guard_verify_line(input, ev, where_),
        "unread_pages" => guard_unread_pages(input, ev),
        "unheld_sources" => guard_unheld_sources(input, ev),
        "page_absence" => guard_page_absence(input, ev),
        "unverified_limits" => guard_unverified_limits(input, ev),
        "stripped_aggregates" => input.to_string(),
        "unearned_counts" => guard_unearned_counts(input, ev),
        "expired_offers" => input.to_string(),
        "price_asof" => input.to_string(),
        "rule_clash" => guard_rule_clash(input, ev, where_),
        "figure_correction" => guard_figure_correction(input, ev),
        "sources_footer" => sources::apply(input, &ev.source_ledger),
        _ => input.to_string(),
    }
}

/// A live figure needs a page behind it. What he said earlier is not a live
/// figure: asked about his own past, no page could carry it.
fn guard_unverified_limits(text: &str, ev: &TurnEvidence) -> String {
    if ev.his_earlier.is_empty() || lookup::asks_about_now(&ev.user_text) {
        return lookup::back_claims(text, ev.fetched_ok, ev.searched, &ev.user_text);
    }
    if lookup::asks_about_his_past(&ev.user_text) {
        return text.to_string();
    }
    let said = format!("{}\n{}", ev.user_text, ev.his_earlier);
    lookup::back_claims(text, ev.fetched_ok, ev.searched, &said)
}

fn guard_injected(text: &str) -> String {
    let mut out = text.to_string();
    for tag in ["<system>", "</system>", "<|im_start|>", "<|im_end|>", "[INST]", "[/INST]"] {
        out = out.replace(tag, "");
    }
    out.trim().to_string()
}

fn guard_check_back_promise(text: &str, ev: &TurnEvidence) -> String {
    if ev.schedules_recorded > 0 || ev.later_confirmed {
        return text.to_string();
    }
    let low = text.to_ascii_lowercase();
    if low.contains("i'll check back later") || low.contains("i will check back later") {
        return format!("{} (No recurring check was scheduled for this.)", text.trim_end_matches('.'));
    }
    text.to_string()
}

/// "I've updated the reminder to 8 PM" with nothing moved: seen on a free
/// model, where the reminder stayed at 7 while the reply said 8.
fn claims_a_reminder_change(low: &str) -> bool {
    let low = low.replace('\u{2019}', "'");
    ["updated", "changed", "moved", "rescheduled", "shifted", "pushed", "cancelled", "canceled", "deleted", "removed"]
        .iter()
        .any(|v| {
            ["i've ", "i have ", "i ", "it's been ", "it has been ", "has been ", "have been "]
                .iter()
                .any(|who| low.contains(&format!("{who}{v}")))
        })
        && (low.contains("reminder") || low.contains(" it to ") || low.contains(" it for "))
        && !low.contains("not ")
        && !low.contains("n't")
}

fn guard_reminder_claim(text: &str, ev: &TurnEvidence) -> String {
    if ev.reminders_changed > 0 {
        return text.to_string();
    }
    let mut out = Vec::new();
    for (s, sep) in lookup::split_sentences_with_seps(text) {
        let low = s.to_ascii_lowercase();
        let changed = claims_a_reminder_change(&low);
        if changed {
            out.push(("I haven't changed that reminder yet: nothing moved it in this turn.".to_string(), sep));
            continue;
        }
        if ev.reminders_recorded > 0 {
            out.push((s, sep));
            continue;
        }
        let falsely_claims = [
            "i've set a reminder",
            "i have set a reminder",
            "i've scheduled a reminder",
            "i have scheduled a reminder",
            "i scheduled a reminder",
            "i've set up a reminder",
            "reminder is set",
            "reminder has been set",
            "reminder has been scheduled",
        ]
        .iter()
        .any(|p| low.contains(p));
        if falsely_claims {
            out.push(("No reminder was set: nothing saved one in this turn.".to_string(), sep));
        } else {
            out.push((s, sep));
        }
    }
    out.into_iter().map(|(s, sp)| format!("{s}{sp}")).collect::<String>().trim().to_string()
}

fn guard_running_names(text: &str, ev: &TurnEvidence) -> String {
    if ev.running_titles.is_empty() {
        let low = text.to_ascii_lowercase();
        if low.contains("is still running") && !low.contains("nothing is still running") {
            return format!("{} (No job is currently marked running.)", text.trim_end());
        }
    }
    text.to_string()
}

pub fn unchecked_subject(tool: &str) -> Option<&'static str> {
    match tool {
        "calendar_list" | "calendar_freebusy" | "caldav_list" | "outlook_calendar" | "outlook_free_time"
        | "caldav_free_time" => Some("calendar"),
        "mail_search" | "mail_read" | "mail_list" | "mailbox_search" | "mailbox_read" | "outlook_search"
        | "outlook_read" => Some("mail"),
        "drive_list" | "drive_search" | "drive_read" | "docs_read" | "docs_structure" | "sheet_read" => Some("drive"),
        "trips" | "parcels" => Some("bookings"),
        "bills" => Some("bills"),
        _ => None,
    }
}

fn claims_empty_subject(subject: &str, sentence: &str) -> bool {
    static CAL: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static MAIL: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static DRIVE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static BOOKINGS: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static BILLS: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = match subject {
        "bills" => BILLS.get_or_init(|| {
            regex::Regex::new(
                r"(?i)\b(?:no|not\s+any|zero)\s+(?:[\w'-]+\s+){0,2}(?:subscriptions?|bills?|renewals?|dues?)\b|\bnothing\s+(?:is\s+)?(?:due|renewing)\b",
            )
            .unwrap()
        }),
        "bookings" => BOOKINGS.get_or_init(|| {
            regex::Regex::new(
                r"(?i)\b(?:no|not\s+any|zero)\s+(?:[\w'-]+\s+){0,2}(?:trips?|bookings?|flights?|trains?|parcels?|orders?|packages?|deliveries)\b|\bnothing\s+(?:is\s+)?(?:booked|on\s+the\s+way|arriving)\b",
            )
            .unwrap()
        }),
        "calendar" => CAL.get_or_init(|| {
            regex::Regex::new(
                r"(?i)\b(?:no|not\s+any|zero)\s+(?:[\w'-]+\s+){0,2}(?:events?|meetings?|appointments?|entry|entries|bookings?)\b|\bnone\s+of\s+(?:the\s+|your\s+|my\s+)?(?:events?|meetings?|appointments?)\b|\b(?:don'?t|do\s+not|doesn'?t|does\s+not|didn'?t|did\s+not|couldn'?t|could\s+not|can'?t|cannot)\s+(?:currently\s+)?(?:have|find|see|show|spot)\s+any\s+(?:[\w'-]+\s+){0,2}(?:events?|meetings?|appointments?)\b|\bnothing\s+(?:[\w'-]+\s+){0,2}(?:in|on|from)\s+(?:your\s+|the\s+|my\s+)?(?:calendar|schedule|diary|agenda)\b|\b(?:calendar|schedule|diary|agenda)(?:'s|\s+is|\s+looks|\s+seems|\s+appears(?:\s+to\s+be)?)\s+(?:\w+ly\s+|all\s+|wide\s+)?(?:clear|empty|free|open|blank)\b|\bnothing\s+(?:is\s+|else\s+)?(?:scheduled|planned|booked)\b|\byou(?:'re|\s+are)\s+(?:\w+ly\s+|all\s+|wide\s+)?free\b",
            )
            .unwrap()
        }),
        "mail" => MAIL.get_or_init(|| {
            regex::Regex::new(
                r"(?i)\b(?:no|not\s+any|zero)\s+(?:[\w'-]+\s+){0,2}(?:e-?mails?|mails?|messages?)\b|\b(?:don'?t|do\s+not|doesn'?t|does\s+not|didn'?t|did\s+not|couldn'?t|could\s+not|can'?t|cannot)\s+(?:currently\s+)?(?:have|find|see|show|spot)\s+any\s+(?:[\w'-]+\s+){0,2}(?:e-?mails?|mails?|messages?)\b|\bnothing\s+(?:[\w'-]+\s+){0,2}(?:in|on|from)\s+(?:your\s+|the\s+|my\s+)?(?:inbox|mail|mailbox|e-?mail)\b|\b(?:inbox|mail|mailbox|e-?mail)(?:'s|\s+is|\s+looks|\s+seems|\s+appears(?:\s+to\s+be)?)\s+(?:\w+ly\s+|all\s+|wide\s+)?(?:clear|empty|blank)\b",
            )
            .unwrap()
        }),
        "drive" => DRIVE.get_or_init(|| {
            regex::Regex::new(
                r"(?i)\b(?:no|not\s+any|zero)\s+(?:[\w'-]+\s+){0,2}(?:files?|documents?|docs?|folders?|spreadsheets?|sheets?)\b|\b(?:don'?t|do\s+not|doesn'?t|does\s+not|didn'?t|did\s+not|couldn'?t|could\s+not|can'?t|cannot)\s+(?:currently\s+)?(?:have|find|see|show|spot)\s+any\s+(?:[\w'-]+\s+){0,2}(?:files?|documents?|docs?|folders?|spreadsheets?|sheets?)\b|\bnothing\s+(?:[\w'-]+\s+){0,2}(?:in|on|from)\s+(?:your\s+|the\s+|my\s+)?drive\b|\bdrive(?:'s|\s+is|\s+looks|\s+seems|\s+appears(?:\s+to\s+be)?)\s+(?:\w+ly\s+|all\s+|wide\s+)?(?:clear|empty|blank)\b",
            )
            .unwrap()
        }),
        _ => return false,
    };
    if !re.is_match(sentence) {
        return false;
    }
    // Avoid withdrawing "you are free to ask" (not a calendar emptiness claim).
    if subject == "calendar" {
        let low = sentence.to_ascii_lowercase();
        if (low.contains("you are free to ") || low.contains("you're free to "))
            && !low.contains("calendar")
            && !low.contains("event")
            && !low.contains("meeting")
            && !low.contains("scheduled")
        {
            return false;
        }
    }
    true
}

/// A search that ran and found nothing, as (where, what was looked for).
fn empty_search(tool: &str, args: &serde_json::Value, out: &str) -> Option<(String, String)> {
    let arg = |k: &str| args.get(k).and_then(serde_json::Value::as_str).unwrap_or("").trim().to_string();
    let quoted = |q: String| if q.is_empty() { String::new() } else { format!("\"{q}\"") };
    match tool {
        "mail_search" if out.starts_with("No matching messages") => Some(("your Gmail".into(), quoted(arg("query")))),
        "mailbox_search" if out.starts_with("No matching messages") => {
            Some(("your mailbox".into(), quoted(arg("query"))))
        }
        "outlook_search" if out.starts_with("No matching messages") => {
            Some(("your Outlook mail".into(), quoted(arg("query"))))
        }
        "trips" if out.starts_with("No upcoming trips") => Some(("your booking mails".into(), quoted(arg("query")))),
        "parcels" if out.starts_with("No open parcels") => Some(("your order mails".into(), quoted(arg("query")))),
        "bills" if out.starts_with("No bills or subscriptions") => {
            Some(("your bill mails".into(), quoted(arg("query"))))
        }
        "calendar_list" | "caldav_list" | "outlook_calendar" if out.starts_with("No calendar events") => {
            let (from, to) = (arg("time_min"), arg("time_max"));
            let span = match (from.is_empty(), to.is_empty()) {
                (false, false) => format!("from {from} to {to}"),
                (false, true) => format!("from {from}"),
                _ => String::new(),
            };
            Some(("your calendar".into(), span))
        }
        _ => None,
    }
}

fn says_nothing_there(sentence: &str) -> bool {
    static R: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    R.get_or_init(|| {
        regex::Regex::new(
            r"(?i)\b(?:no (?:new |recent |such |upcoming |open )?(?:e-?mails?|mails?|messages?|events?|meetings?|repl(?:y|ies)|sign|trips?|bookings?|parcels?|orders?|packages?|subscriptions?|bills?)|nothing (?:from|in|on|about|yet|new)|(?:haven't|have not|hasn't|has not) (?:got|gotten|received|had|sent|written|replied)|(?:didn't|did not|couldn't|could not|can't) find|not (?:found|seen) any|there(?:'s| is) nothing|isn't anything|is not anything)\b",
        )
        .expect("fixed pattern")
    })
    .is_match(sentence)
}

/// "Nothing from Priya" says where it looked and for what, so he can tell
/// a search that missed from one that found nothing.
fn guard_where_looked(text: &str, ev: &TurnEvidence) -> String {
    if ev.empty_searches.is_empty() || !says_nothing_there(text) {
        return text.to_string();
    }
    let low = text.to_ascii_lowercase();
    if ["search", "looked", "checked"].iter().any(|w| low.contains(w)) {
        return text.to_string();
    }
    let mut parts: Vec<String> = Vec::new();
    for (place, what) in &ev.empty_searches {
        let line = if what.is_empty() {
            place.clone()
        } else if place == "your calendar" {
            format!("{place} {what}")
        } else {
            format!("{place} for {what}")
        };
        if !parts.contains(&line) {
            parts.push(line);
        }
    }
    let verb = if ev.empty_searches.iter().all(|(p, _)| p == "your calendar") { "checked" } else { "searched" };
    format!("{}\n\nI {verb} {}.", text.trim_end(), parts.join(" and "))
}

/// Withdraw sentences claiming calendar/mail/drive is empty when that subject's
/// read failed on this turn (#434).
fn guard_unchecked_absence(text: &str, ev: &TurnEvidence) -> String {
    if ev.failed_reads.is_empty() {
        return text.to_string();
    }
    let mut cur = text.to_string();
    for (subject, why) in &ev.failed_reads {
        let mut kept = Vec::new();
        let mut dropped = false;
        for (s, sep) in lookup::split_sentences_with_seps(&cur) {
            if !s.trim().is_empty() && claims_empty_subject(subject, &s) {
                dropped = true;
            } else {
                kept.push((s, sep));
            }
        }
        if !dropped {
            continue;
        }
        let what = match subject.as_str() {
            "calendar" => "your calendar",
            "mail" => "your mail",
            "drive" => "your drive",
            "bookings" => "your booking and order mails",
            "bills" => "your bill mails",
            other => other,
        };
        let why_clean = why.trim().trim_end_matches(['.', ';', ':']);
        let note = if why_clean.is_empty() {
            format!("I couldn't check {what}.")
        } else {
            format!("I couldn't check {what}; {why_clean}.")
        };
        let mut rest = kept.into_iter().map(|(s, sp)| format!("{s}{sp}")).collect::<String>().trim().to_string();
        if !rest.contains(&note) {
            rest = if rest.is_empty() { note } else { format!("{rest}\n\n{note}") };
        }
        cur = rest;
    }
    cur
}

/// Channels named via verb (`emailed`, `texted`) or preposition (`on WhatsApp`, `by email`).
/// Bare nouns like `"sent Ana the text"` return empty.
pub fn channels_named(sentence: &str) -> Vec<&'static str> {
    static AFTER: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static VERB: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let after_re = AFTER.get_or_init(|| {
        regex::Regex::new(
            r"(?i)\b(?:on|by|via|through)\s+(?:the\s+)?(whatsapp|telegram|gmail|outlook|e-?mail|mail|sms|texts?)\b",
        )
        .unwrap()
    });
    let verb_re = VERB.get_or_init(|| {
        // "emailed", or a send of "an email" / "a text message": the thing
        // sent names its channel ("the text" alone may be an email's text)
        regex::Regex::new(r"(?i)\b(e-?mailed|mailed|texted)\b|\bsent\s+(?:\w+\s+){0,3}?(?:an?|the)\s+(e-?mail|sms|text\s+message|whatsapp)\b").unwrap()
    });
    let mut out = Vec::new();
    let mut push_fam = |raw: &str| {
        let low = raw.to_ascii_lowercase().replace('-', "");
        let fam: &[&'static str] = match low.as_str() {
            "whatsapp" => &["whatsapp"],
            "telegram" => &["telegram"],
            "gmail" => &["gmail"],
            "outlook" => &["outlook"],
            "email" | "emailed" | "emails" | "mail" | "mailed" | "mails" => &["gmail", "mailbox", "outlook"],
            "sms" | "text" | "texts" | "texted" => &["sms"],
            _ => &[],
        };
        for &c in fam {
            if !out.contains(&c) {
                out.push(c);
            }
        }
    };
    for cap in verb_re.captures_iter(sentence) {
        let word = cap.get(1).or_else(|| cap.get(2)).map_or("", |m| m.as_str());
        push_fam(word.split_whitespace().next().unwrap_or(""));
    }
    for cap in after_re.captures_iter(sentence) {
        push_fam(&cap[1]);
    }
    out
}

pub fn channel_backs(sentence: &str, channels: &[String]) -> bool {
    let named = channels_named(sentence);
    if named.is_empty() {
        return true;
    }
    named.iter().any(|n| channels.iter().any(|c| c == n))
}

/// Whether the file a claim ends on is in his folder already.
fn file_is_there(claim: &str, data_dir: Option<&Path>) -> bool {
    let Some(dir) = data_dir else { return false };
    let name = claim.rsplit([' ', '`', '"', '\'', '\n']).next().unwrap_or("");
    !name.is_empty() && ["", "out", "downloads"].iter().any(|sub| dir.join(sub).join(name).is_file())
}

/// Withdraw unbacked "I put it in foo.pdf" claims (#62) and wrong-channel send claims (#301).
pub fn verify_file_and_channel_claims(text: &str, ev: &TurnEvidence) -> String {
    static FILE_PUT: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static MSG_CLAIM: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static EDIT_CLAIM: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    // "I've fixed the date in resume.docx": his file already exists, so only
    // an edit made in this run backs it
    let edit_claim_re = EDIT_CLAIM.get_or_init(|| {
        regex::Regex::new(
            r#"(?i)\bi(?:'ve| have)?\s+(?:just\s+|now\s+|also\s+)?(?:edited|updated|changed|fixed|corrected|replaced|merged|split|rotated|filled(?:\s+in|\s+out)?|removed|deleted|added)\b[^.!?]{0,80}?[\w-]\.(?:docx?|xlsx?|pdf|pptx?)\b"#,
        )
        .unwrap()
    });
    // "I've cropped the photo": a photo he sent is changed only by an edit
    static PHOTO_EDIT_CLAIM: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let photo_claim_re = PHOTO_EDIT_CLAIM.get_or_init(|| {
        regex::Regex::new(
            r#"(?i)\bi(?:'ve| have)?\s+(?:just\s+|now\s+|also\s+)?(?:cropped|resized|rotated|flipped|blurred|pixelated|brightened|darkened|compressed|shrunk|shrank|edited|combined)\b[^.!?]{0,60}?(?:\b(?:photos?|pictures?|pics?|images?|screenshots?|collage)\b|[\w-]\.(?:jpe?g|png|webp)\b)"#,
        )
        .unwrap()
    });
    let file_put_re = FILE_PUT.get_or_init(|| {
        regex::Regex::new(
            r#"(?i)\b(?:i(?:'ve| have)\s+(?:just\s+|now\s+|also\s+)?(?:put|saved|written|compiled|exported|packaged|gathered|collected)|i\s+(?:just\s+|also\s+)?(?:saved|wrote|compiled|exported|packaged))\b[^.!?]{0,60}\b(?:in|into|to|as)\s+(?:a\s+file\s+(?:called|named)\s+)?[`"']?[\w./-]*[\w-]\.(?:pdf|docx?|xlsx?|pptx?|csv|zip|txt|md|png|jpe?g|html|json)\b"#,
        )
        .unwrap()
    });
    let msg_claim_re = MSG_CLAIM.get_or_init(|| {
        regex::Regex::new(r"(?i)\b(?:i(?:'ve| have)\s+(?:just\s+|already\s+)?(?:sent|e-?mailed|mailed|texted|messaged)|(?:sent|e-?mailed|mailed|texted|messaged)\s+(?:it|that|them|him|her|a\s+message))\b").unwrap()
    });
    let mut out = Vec::new();
    for (s, sep) in lookup::split_sentences_with_seps(text) {
        let unbacked_file = !ev.files_written
            && file_put_re.find(&s).is_some_and(|m| !file_is_there(m.as_str(), ev.data_dir.as_deref()));
        if unbacked_file {
            out.push((
                "No file was written: nothing in this run saved one. Say the word and I will build it.".to_string(),
                sep,
            ));
            continue;
        }
        match pc_claim(&s, ev) {
            Some(Some(line)) => {
                out.push((line, sep));
                continue;
            }
            Some(None) => {
                out.push((s, sep));
                continue;
            }
            None => {}
        }
        if !ev.files_written && (edit_claim_re.is_match(&s) || photo_claim_re.is_match(&s)) {
            out.push((
                "No file was changed: nothing in this run edited one. Say the word and I will make the change."
                    .to_string(),
                sep,
            ));
            continue;
        }
        if let Some(line) = google_claim_line(&s, ev) {
            out.push((line, sep));
            continue;
        }
        if let Some(line) = app_claim_line(&s, ev) {
            out.push((line, sep));
            continue;
        }
        if let Some(line) = tidy_claim_line(&s, ev) {
            out.push((line, sep));
            continue;
        }
        match spotify_claim(&s, ev) {
            Some(Some(line)) => {
                out.push((line, sep));
                continue;
            }
            Some(None) => {
                out.push((s, sep));
                continue;
            }
            None => {}
        }
        if let Some(line) = home_claim_line(&s, ev) {
            out.push((line, sep));
            continue;
        }
        if let Some(line) = log_claim_line(&s, ev) {
            out.push((line, sep));
            continue;
        }
        if let Some(line) = bills_claim_line(&s, ev) {
            out.push((line, sep));
            continue;
        }
        if let Some(line) = list_claim_line(&s, ev) {
            out.push((line, sep));
            continue;
        }
        if let Some(line) = backup_claim_line(&s, ev) {
            out.push((line, sep));
            continue;
        }
        if msg_claim_re.is_match(&s) {
            let named = channels_named(&s);
            if !named.is_empty() && !channel_backs(&s, &ev.sent_channels) {
                let line = if ev.sent_channels.is_empty() {
                    "Nothing was sent: no message went out in this turn."
                } else {
                    "Nothing was sent on that channel - the send did not go through."
                };
                out.push((line.to_string(), sep));
                continue;
            }
        }
        out.push((s, sep));
    }
    out.into_iter().map(|(s, sp)| format!("{s}{sp}")).collect::<String>().trim().to_string()
}

fn guard_verify_line(text: &str, ev: &TurnEvidence, where_: EvidenceWhere) -> String {
    match where_ {
        EvidenceWhere::Delegated => {
            // VISION V45: delegated answers carry NO "I checked" / "Checked against:" marker.
            let mut kept = Vec::new();
            for line in text.lines() {
                let low = line.trim().to_ascii_lowercase();
                if low.starts_with("checked against:") {
                    continue;
                }
                let cleaned = line.replace("I checked: ", "").replace("I checked and ", "").replace("I checked ", "");
                kept.push(cleaned);
            }
            kept.join("\n").trim().to_string()
        }
        EvidenceWhere::Front => {
            if !ev.fetched_ok || ev.fetched_hosts.is_empty() {
                return text.to_string();
            }
            let marker = format!("Checked against: {} (read this turn).", ev.fetched_hosts.join(", "));
            if text.contains("Checked against:") {
                text.to_string()
            } else {
                format!("{}\n\n{marker}", text.trim_end())
            }
        }
    }
}

/// VISION V41: a sentence crediting a page whose fetch came back unusable is
/// removed, and the address + reason are named instead.
fn guard_unread_pages(text: &str, ev: &TurnEvidence) -> String {
    if ev.unusable_pages.is_empty() {
        return text.to_string();
    }
    let bad_hosts: Vec<(String, String, String)> =
        ev.unusable_pages.iter().map(|(u, r)| (u.clone(), host_of(u), r.clone())).collect();
    let mut kept = Vec::new();
    let mut notes = Vec::new();
    for (s, sep) in lookup::split_sentences_with_seps(text) {
        if s.trim_start().starts_with("Checked against:") {
            kept.push((s, sep));
            continue;
        }
        let low = s.to_ascii_lowercase();
        let hit = bad_hosts
            .iter()
            .find(|(url, host, _)| low.contains(&url.to_ascii_lowercase()) || (!host.is_empty() && low.contains(host)));
        if let Some((url, _, reason)) = hit {
            let r = if reason.is_empty() { "the fetch came back unusable" } else { reason.as_str() };
            let note = format!("Could not read {url} ({r}).");
            if !notes.contains(&note) {
                notes.push(note);
            }
        } else {
            kept.push((s, sep));
        }
    }
    let mut out = kept.into_iter().map(|(s, sp)| format!("{s}{sp}")).collect::<String>().trim().to_string();
    for n in notes {
        if out.is_empty() {
            out = n;
        } else {
            out.push(' ');
            out.push_str(&n);
        }
    }
    out
}

fn guard_unheld_sources(text: &str, ev: &TurnEvidence) -> String {
    let read_hosts: HashSet<String> = ev
        .read_urls
        .iter()
        .chain(ev.source_ledger.pages.iter().map(|e| &e.url))
        .map(|u| host_of(u))
        .filter(|h| !h.is_empty())
        .collect();
    let mut out = Vec::new();
    for (s, sep) in lookup::split_sentences_with_seps(text) {
        if s.trim_start().starts_with("Checked against:") || s.trim_start().starts_with("Could not read ") {
            out.push((s, sep));
            continue;
        }
        let urls = sources::extract_urls(&s);
        let unheld = urls.iter().find(|u| {
            let h = host_of(u);
            !h.is_empty() && !read_hosts.contains(&h)
        });
        if let Some(u) = unheld {
            let host = host_of(u);
            if let Some(line) = lookup::compose_state("misattributed", &host, None, None, Some(u), "", None) {
                out.push((line, sep));
                continue;
            }
        }
        out.push((s, sep));
    }
    out.into_iter().map(|(s, sp)| format!("{s}{sp}")).collect::<String>().trim().to_string()
}

fn guard_page_absence(text: &str, ev: &TurnEvidence) -> String {
    if ev.fetched_ok && !ev.read_urls.is_empty() {
        return text.to_string();
    }
    let mut out = Vec::new();
    for (s, sep) in lookup::split_sentences_with_seps(text) {
        let low = s.to_ascii_lowercase();
        // "no mention of" is also how one speaks of a chat or a file: only a
        // sentence about a page is a claim about one.
        let about_a_page = !sources::extract_urls(&s).is_empty()
            || ["page", "site", "article", "docs", "documentation"].iter().any(|w| low.contains(w));
        let claims_absence = about_a_page
            && ["page doesn't mention", "page does not mention", "does not list", "doesn't list", "no mention of"]
                .iter()
                .any(|p| low.contains(p));
        if claims_absence {
            let subject = sources::extract_urls(&s).into_iter().next().unwrap_or_else(|| "that page".to_string());
            if let Some(line) = lookup::compose_state("absence-unchecked", &subject, None, None, None, "", None) {
                out.push((line, sep));
                continue;
            }
        }
        out.push((s, sep));
    }
    out.into_iter().map(|(s, sp)| format!("{s}{sp}")).collect::<String>().trim().to_string()
}

fn guard_unearned_counts(text: &str, ev: &TurnEvidence) -> String {
    if ev.counts_available > 0 {
        return text.to_string();
    }
    let mut out = Vec::new();
    for (s, sep) in lookup::split_sentences_with_seps(text) {
        if !lookup::points_at_run(&s) || lookup::cites_refusals(&s) {
            out.push((s, sep));
            continue;
        }
        let low = s.to_ascii_lowercase();
        let has_count_word = ["results", "items", "matches", "entries", "rows", "pages", "records", "listings"]
            .iter()
            .any(|w| low.contains(w));
        let has_digit = s.chars().any(|c| c.is_ascii_digit());
        if has_count_word && has_digit && !ev.fetched_ok && !ev.searched {
            out.push((format!("{} (Count not backed by a completed run on this turn.)", s.trim_end_matches('.')), sep));
        } else {
            out.push((s, sep));
        }
    }
    out.into_iter().map(|(s, sp)| format!("{s}{sp}")).collect::<String>().trim().to_string()
}

fn guard_rule_clash(text: &str, ev: &TurnEvidence, where_: EvidenceWhere) -> String {
    if where_ == EvidenceWhere::Delegated {
        return text.to_string();
    }
    if !ev.fetched_ok && !ev.checked_confirmed && text.to_ascii_lowercase().contains("i checked") {
        // The claim goes; what is left still reads as a sentence.
        let out = ["I checked and ", "I checked ", "I have checked ", "I've checked "]
            .iter()
            .fold(text.to_string(), |t, claim| t.replace(claim, "Not checked: "));
        return out.trim().to_string();
    }
    text.to_string()
}

fn guard_figure_correction(text: &str, ev: &TurnEvidence) -> String {
    if ev.page_texts.is_empty() {
        return text.to_string();
    }
    let src_figs: Vec<figures::Figure> = ev.page_texts.iter().flat_map(|t| figures::figures(t)).collect();
    if src_figs.is_empty() {
        return text.to_string();
    }
    let mut out = Vec::new();
    for (s, sep) in lookup::split_sentences_with_seps(text) {
        if s.trim_start().starts_with("Checked against:") {
            out.push((s, sep));
            continue;
        }
        let mine: Vec<figures::Figure> = figures::figures(&s)
            .into_iter()
            .filter(|f| f.kind == "cur" || f.kind == "pct" || !f.unit.is_empty())
            .collect();
        let bad: Vec<&figures::Figure> = figures::missing(&mine, &src_figs);
        if let Some(b) = bad.first() {
            if let Some(near) = figures::nearest(b, &src_figs) {
                out.push((
                    format!("{} (note: the page read states {}, not {})", s.trim_end_matches('.'), near.text, b.text),
                    sep,
                ));
                continue;
            }
        }
        out.push((s, sep));
    }
    out.into_iter().map(|(s, sp)| format!("{s}{sp}")).collect::<String>().trim().to_string()
}

// ---------------- VISION V42: Plain condition reports ----------------

/// Compose a refusal/condition sentence strictly from the tested value, never
/// from an argument name or exception/type name (VISION V42).
pub fn plain_condition_report(tested_value: &str, reason: &str) -> String {
    let val = tested_value.trim();
    let why = reason.trim();
    if val.is_empty() {
        if why.is_empty() {
            "it did not say why".to_string()
        } else {
            why.to_string()
        }
    } else if why.is_empty() {
        format!("{val} did not pass the check.")
    } else {
        format!("{val}: {why}.")
    }
}

// ---------------- VISION V49: Six result-word gates ----------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResultWord {
    Delivered,
    Saved,
    Completed,
    Reachable,
    Checked,
    Later,
}

/// Format a result sentence ONLY inside the branch backed by confirmed run
/// evidence (VISION V49). Returns `None` when the evidence flag is false.
pub fn format_result_claim(word: ResultWord, detail: &str, ev: &TurnEvidence) -> Option<String> {
    let ok = match word {
        ResultWord::Delivered => ev.delivered_confirmed,
        ResultWord::Saved => ev.saved_confirmed,
        ResultWord::Completed => ev.completed_confirmed,
        ResultWord::Reachable => ev.reachable_confirmed,
        ResultWord::Checked => ev.checked_confirmed || ev.fetched_ok,
        ResultWord::Later => ev.later_confirmed || ev.schedules_recorded > 0,
    };
    if !ok {
        return None;
    }
    let label = match word {
        ResultWord::Delivered => "Delivered",
        ResultWord::Saved => "Saved",
        ResultWord::Completed => "Completed",
        ResultWord::Reachable => "Reachable",
        ResultWord::Checked => "Checked",
        ResultWord::Later => "Scheduled for later",
    };
    Some(format!("{label}: {detail}"))
}

/// Strip unbacked result-word claims from a worker deliverable (VISION V49).
/// Leaves confirmed claims intact and reports which words were withheld.
pub fn verify_result_claims(text: &str, ev: &TurnEvidence) -> (String, Vec<ResultWord>) {
    let checks: &[(ResultWord, &[&str], bool)] = &[
        (ResultWord::Delivered, &["delivered", "sent the file"], ev.delivered_confirmed),
        (ResultWord::Saved, &["saved ", "written to disk"], ev.saved_confirmed),
        (ResultWord::Completed, &["completed", "finished all steps"], ev.completed_confirmed),
        (ResultWord::Reachable, &["reachable", "is online", "site is up"], ev.reachable_confirmed),
        (ResultWord::Checked, &["i checked", "checked against"], ev.checked_confirmed || ev.fetched_ok),
        (
            ResultWord::Later,
            &["will check later", "scheduled for later"],
            ev.later_confirmed || ev.schedules_recorded > 0,
        ),
    ];
    let mut kept = Vec::new();
    let mut dropped = Vec::new();
    for (s, sep) in lookup::split_sentences_with_seps(text) {
        let low = s.to_ascii_lowercase();
        let mut bad = None;
        for &(word, phrases, confirmed) in checks {
            if !confirmed && phrases.iter().any(|p| low.contains(p)) {
                bad = Some(word);
                break;
            }
        }
        if let Some(w) = bad {
            if !dropped.contains(&w) {
                dropped.push(w);
            }
        } else {
            kept.push((s, sep));
        }
    }
    let cleaned = kept.into_iter().map(|(s, sp)| format!("{s}{sp}")).collect::<String>().trim().to_string();
    (cleaned, dropped)
}

// ---------------- VISION V50: Tentative-fact trust mark ----------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryRoute {
    RecallTool,
    SystemDump,
    History,
    TurnContext,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemoryTrustState {
    pub trust_mark: bool,
    pub routes_seen: Vec<(MemoryRoute, String)>,
}

impl MemoryTrustState {
    /// VISION V50: ONLY `RecallTool` delivering a `confirmed` fact sets
    /// `trust_mark = true`. A tentative fact entering by ANY route (or any
    /// fact entering via `SystemDump`, `History`, or `TurnContext`) never
    /// sets the trust mark.
    pub fn observe(&mut self, route: MemoryRoute, status: &str) {
        let st = status.trim().to_ascii_lowercase();
        self.routes_seen.push((route, st.clone()));
        if route == MemoryRoute::RecallTool && st == "confirmed" {
            self.trust_mark = true;
        }
    }
}

// ---------------- VISION V48: Likeliest reading & destructive guard ----------------

pub fn is_destructive_order(text: &str) -> bool {
    let low = text.trim().to_ascii_lowercase();
    let first = low.split_whitespace().next().unwrap_or("").trim_matches(|c: char| !c.is_ascii_alphabetic());
    if matches!(
        first,
        "order" | "buy" | "delete" | "remove" | "erase" | "drop" | "cancel" | "book" | "pay" | "purchase"
    ) {
        return true;
    }
    // "send it to Priya" (send to a named person) is destructive/external.
    if low.starts_with("send ") && low.contains(" to ") {
        let after_to = low.split_once(" to ").map(|(_, r)| r.trim()).unwrap_or("");
        if !after_to.is_empty() && !after_to.starts_with("me") {
            return true;
        }
    }
    false
}

/// Find a vague referent phrase like `"the old draft"` or `"that report"`.
/// Typo-heavy orders with no missing referent (e.g. `"remnd me tmrw at 9 to cal the dentst"`)
/// return `None`.
pub fn missing_referent(text: &str) -> Option<String> {
    let low = text.trim().to_ascii_lowercase();
    let cues = [
        "the old draft",
        "the draft",
        "that draft",
        "the old report",
        "the report",
        "that report",
        "the old file",
        "that file",
        "the document",
        "that document",
        "the sheet",
        "that sheet",
    ];
    for cue in cues {
        if low.contains(cue) {
            return Some(cue.to_string());
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadingDecision {
    NoReferent,
    ActOn { phrase: String, target: String, first_line: String },
    AskConfirmDelete { phrase: String, target: String, prompt: String },
    AskPick { phrase: String, candidates: Vec<String>, pick: String, prompt: String },
}

/// Resolve a vague order against files on disk inside `out_dir` (VISION V48).
/// - 1 candidate + non-destructive -> act directly, name the reading in line 1.
/// - Destructive/spend/send-to-person -> NEVER take a reading; ask first.
/// - 2+ candidates -> ask, naming candidates and including `"I'd go with <pick>"`.
pub fn likeliest_reading(text: &str, out_dir: &Path) -> ReadingDecision {
    let Some(phrase) = missing_referent(text) else {
        return ReadingDecision::NoReferent;
    };
    let keyword = phrase.split_whitespace().last().unwrap_or("").to_ascii_lowercase();
    let mut cands = Vec::new();
    if let Ok(entries) = std::fs::read_dir(out_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_file() {
                if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                    let nl = name.to_ascii_lowercase();
                    if nl.contains(&keyword) {
                        cands.push(name.to_string());
                    }
                }
            }
        }
    }
    cands.sort();
    if is_destructive_order(text) {
        let target = cands.first().cloned().unwrap_or_else(|| phrase.clone());
        let verb = text.split_whitespace().next().unwrap_or("do that to").to_ascii_lowercase();
        let prompt = if cands.len() <= 1 {
            format!("Do you want me to {verb} {target}? Reply yes to go ahead.")
        } else {
            format!("Do you want me to {verb} {}? Reply yes and name which one.", cands.join(" or "))
        };
        return ReadingDecision::AskConfirmDelete { phrase, target, prompt };
    }
    match cands.len() {
        0 => ReadingDecision::NoReferent,
        1 => {
            let target = cands[0].clone();
            let first_line = format!("I took '{phrase}' as {target} — say which one you meant if not.");
            ReadingDecision::ActOn { phrase, target, first_line }
        }
        _ => {
            let pick = cands[0].clone();
            let prompt = format!("Which one did you mean: {}? I'd go with {pick}.", cands.join(" or "));
            ReadingDecision::AskPick { phrase, candidates: cands, pick, prompt }
        }
    }
}

// ---------------- VISION V36 & V37: Auto-remember / Decision ledger parser ----------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtractedItem {
    Fact(&'static str, String),
    Decision { decision: String, about: Option<String>, why: Option<String> },
}

/// Tag-question-safe check used before `auto_remember` calls any model (VISION V36).
pub fn is_question_or_tag(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    let low = trimmed.to_ascii_lowercase();
    if stick_store::memory_rules::is_remember_request(trimmed) {
        return false;
    }
    if trimmed.ends_with('?') {
        return true;
    }
    let first = low.split_whitespace().next().unwrap_or("");
    if matches!(
        first,
        "what"
            | "when"
            | "where"
            | "who"
            | "whom"
            | "whose"
            | "which"
            | "why"
            | "how"
            | "should"
            | "could"
            | "would"
            | "can"
            | "will"
            | "shall"
            | "is"
            | "are"
            | "was"
            | "were"
            | "do"
            | "does"
            | "did"
            | "have"
            | "has"
            | "had"
    ) {
        return true;
    }
    const TAGS: &[&str] = &[
        "isn't it",
        "isn't he",
        "isn't she",
        "isn't there",
        "isn't that",
        "isnt it",
        "aren't they",
        "aren't we",
        "wasn't it",
        "weren't they",
        "doesn't it",
        "doesn't he",
        "doesn't she",
        "don't you",
        "don't we",
        "didn't it",
        "didn't he",
        "won't it",
        "wouldn't it",
        "can't we",
        "shouldn't we",
        "hasn't it",
        "haven't you",
        "is it",
        "right",
        "correct",
        "eh",
        "huh",
        "na",
        "hai na",
        "haina",
        "kya",
    ];
    if let Some((_, tail)) = low.rsplit_once(',') {
        let cleaned = tail.trim().trim_end_matches(|c: char| matches!(c, '?' | '.' | '!' | ' '));
        if TAGS.contains(&cleaned) {
            return true;
        }
    }
    false
}

/// Parse model extraction output lines:
/// - `fact: <text>` -> `ExtractedItem::Fact`
/// - `decision: <decision> | about <topic> | because <why>` -> `ExtractedItem::Decision`
pub fn parse_extracted_items(raw: &str, owner_text: &str) -> Vec<ExtractedItem> {
    let mut out = Vec::new();
    let owner_low = owner_text.to_ascii_lowercase();
    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() || t.eq_ignore_ascii_case("NOTHING") {
            continue;
        }
        if let Some(rest) = strip_prefix_ci(t, "decision:") {
            let mut decision = String::new();
            let mut about = None;
            let mut why = None;
            for (idx, seg) in rest.split('|').enumerate() {
                let s = seg.trim();
                if idx == 0 {
                    decision = s.to_string();
                } else if let Some(ab) = strip_prefix_ci(s, "about ") {
                    about = Some(ab.trim().to_string());
                } else if let Some(w) = strip_prefix_ci(s, "because ") {
                    why = Some(w.trim().to_string());
                }
            }
            if decision.is_empty() {
                continue;
            }
            // VISION V37: a decision whose substance is not in the owner's own
            // words is NOT recorded.
            const DEC_STOP: &[&str] = &[
                "buy", "get", "go", "with", "use", "pick", "choose", "the", "a", "an", "to", "for", "it", "is", "on",
                "in", "my", "our", "we", "i",
            ];
            let key_words: Vec<String> = decision
                .to_ascii_lowercase()
                .split(|c: char| !c.is_alphanumeric())
                .filter(|w| w.len() >= 3 && !DEC_STOP.contains(w))
                .map(ToString::to_string)
                .collect();
            let grounded = if key_words.is_empty() {
                owner_low.contains(&decision.to_ascii_lowercase())
            } else {
                key_words.iter().any(|w| owner_low.contains(w))
            };
            if grounded {
                out.push(ExtractedItem::Decision { decision, about, why });
            }
        } else if let Some((kind, rest)) = ["fact", "preference", "project"]
            .into_iter()
            .find_map(|k| Some((k, strip_prefix_ci(t, k)?.strip_prefix(':')?)))
        {
            let fact = rest.trim();
            if !fact.is_empty() {
                out.push(ExtractedItem::Fact(kind, fact.to_string()));
            }
        }
    }
    out
}

fn strip_prefix_ci<'a>(s: &'a str, pfx: &str) -> Option<&'a str> {
    s.get(..pfx.len()).filter(|head| head.eq_ignore_ascii_case(pfx)).map(|_| &s[pfx.len()..])
}

/// Detect `"what did we decide..."` queries and extract the optional topic.
pub fn parse_decision_query(text: &str) -> Option<Option<String>> {
    let low = text.trim().to_ascii_lowercase();
    let is_ask = ["what did we decide", "what did i decide", "what was decided", "did we decide"]
        .iter()
        .any(|p| low.contains(p));
    if !is_ask {
        return None;
    }
    if let Some((_, tail)) = low.split_once(" about ") {
        let mut topic = tail.trim().trim_end_matches(|c: char| matches!(c, '?' | '.' | '!' | ' ')).to_string();
        for art in ["the ", "a ", "an ", "my ", "our "] {
            if let Some(rest) = topic.strip_prefix(art) {
                topic = rest.to_string();
            }
        }
        if !topic.is_empty() {
            return Some(Some(topic));
        }
    }
    Some(None)
}

#[cfg(test)]
mod honesty_tests {
    use super::*;

    /// "I've fixed the date in resume.docx" stands only when an edit in this
    /// run made the changed copy; his original being there does not back it.
    #[test]
    fn an_edit_claim_needs_an_edit_in_this_run() {
        let said = "I've fixed the date in resume.docx. Anything else?";
        let idle = TurnEvidence::default();
        let out = verify_file_and_channel_claims(said, &idle);
        assert!(out.starts_with("No file was changed"), "{out}");
        assert!(out.ends_with("Anything else?"), "{out}");
        assert!(verify_file_and_channel_claims("I merged a.pdf and b.pdf for you.", &idle)
            .starts_with("No file was changed"));
        // a plain "I haven't edited" is not a claim
        let neg = "I haven't edited resume.docx yet.";
        assert_eq!(verify_file_and_channel_claims(neg, &idle), neg);
        for tool in ["edit_word", "edit_excel", "edit_pdf", "edit_image"] {
            let mut ev = TurnEvidence::default();
            ev.observe(
                tool,
                &serde_json::json!({"path": "resume.docx"}),
                true,
                "Made resume-edited.docx from resume.docx",
            );
            assert!(ev.files_written, "{tool}");
            assert_eq!(verify_file_and_channel_claims(said, &ev), said, "{tool}");
        }
        // a failed edit backs nothing
        let mut failed = TurnEvidence::default();
        failed.observe("edit_word", &serde_json::json!({}), false, "error: nothing was changed");
        assert!(verify_file_and_channel_claims(said, &failed).starts_with("No file was changed"));
    }

    /// "I've cropped the photo to a square" stands only when the photo edit
    /// ran in this run and made the copy.
    #[test]
    fn a_photo_edit_claim_needs_the_photo_edit() {
        let idle = TurnEvidence::default();
        for said in [
            "I've cropped the photo to a square.",
            "I blurred the number plate in the picture.",
            "I've resized photo.jpg to 1080 wide.",
            "I have combined the 3 photos into a collage.",
        ] {
            let out = verify_file_and_channel_claims(said, &idle);
            assert!(out.starts_with("No file was changed"), "{said} -> {out}");
        }
        let neg = "I haven't cropped the photo yet.";
        assert_eq!(verify_file_and_channel_claims(neg, &idle), neg);
        let said = "I've cropped the photo to a square.";
        let mut ev = TurnEvidence::default();
        ev.observe(
            "edit_image",
            &serde_json::json!({"path": "photo.jpg", "steps": [{"do": "crop", "aspect": "1:1"}]}),
            true,
            "Made photo-edited.jpg from photo.jpg",
        );
        assert_eq!(verify_file_and_channel_claims(said, &ev), said);
        let mut failed = TurnEvidence::default();
        failed.observe("edit_image", &serde_json::json!({}), false, "error: No file was made.");
        assert!(verify_file_and_channel_claims(said, &failed).starts_with("No file was changed"));
    }

    /// "I've saved it to downloads/plan.pdf" after a file was saved from his
    /// own mailbox is backed, not struck as a file that was never written.
    #[test]
    fn a_file_saved_from_his_mailbox_backs_a_saved_claim() {
        let mut ev = TurnEvidence::default();
        ev.observe(
            "mailbox_attachment",
            &serde_json::json!({"uid": "1", "index": 1}),
            true,
            "saved \"plan.pdf\" (12 bytes) from message 1 to downloads/plan.pdf.",
        );
        assert!(ev.files_written);
        let said = "I've saved it to downloads/plan.pdf for you.";
        assert_eq!(verify_file_and_channel_claims(said, &ev), said);
    }

    /// "Saved Asha to your address book" stands only after the save itself
    /// said so; a card waiting for his tap, or a refused save, backs nothing.
    #[test]
    fn a_saved_contact_backs_a_saved_claim_and_a_waiting_card_does_not() {
        let said = "I saved Asha Verma to your address book.";
        let args = serde_json::json!({"name": "Asha Verma", "phones": ["+91 90000 33333"]});
        let mut waiting = TurnEvidence::default();
        waiting.observe("contacts_save", &args, true, "Approval card sent: save \"Asha Verma\" ...");
        let (kept, dropped) = verify_result_claims(said, &waiting);
        assert!(kept.is_empty() && dropped == vec![ResultWord::Saved], "{kept}");
        let mut refused = TurnEvidence::default();
        refused.observe("contacts_save", &args, false, "Saved nothing: the server answered 500");
        assert!(!refused.saved_confirmed);
        let mut done = TurnEvidence::default();
        done.observe(
            "contacts_save",
            &args,
            true,
            "Saved \"Asha Verma\" (phone +91 90000 33333) to your address book on dav.example.com.",
        );
        assert_eq!(verify_result_claims(said, &done).0, said);
    }

    /// "Nothing from Priya" after a search that found nothing says what was
    /// searched; an answer that already says so, or finds something, is left.
    #[test]
    fn a_nothing_found_answer_says_where_it_looked() {
        let mut ev = TurnEvidence::default();
        ev.observe(
            "mail_search",
            &serde_json::json!({"query": "from:priya lease"}),
            true,
            "No matching messages found.",
        );
        let out = run_evidence_chain("No, Priya hasn't sent anything about the lease.", &ev, EvidenceWhere::Front);
        assert!(out.ends_with("I searched your Gmail for \"from:priya lease\"."), "{out}");
        let said = "I searched your mail and there's nothing from Priya.";
        assert_eq!(run_evidence_chain(said, &ev, EvidenceWhere::Front), said);
        let mut cal = TurnEvidence::default();
        cal.observe(
            "calendar_list",
            &serde_json::json!({"time_min": "2026-12-31", "time_max": "2026-12-31T23:59"}),
            true,
            "No calendar events in that range.",
        );
        let out = run_evidence_chain("You have no meetings tomorrow.", &cal, EvidenceWhere::Front);
        assert!(out.ends_with("I checked your calendar from 2026-12-31 to 2026-12-31T23:59."), "{out}");
        let mut found = TurnEvidence::default();
        found.observe("mail_search", &serde_json::json!({"query": "from:priya"}), true, "- [a] Dec 30 | Priya | Lease");
        let said = "No, nothing new since this morning.";
        assert_eq!(run_evidence_chain(said, &found, EvidenceWhere::Front), said);
    }

    /// "You have no trips coming up" says it searched his booking mails, and
    /// is withdrawn when the mail could not be read.
    #[test]
    fn a_no_trips_answer_is_backed_by_the_mail_it_searched() {
        let mut ev = TurnEvidence::default();
        ev.observe(
            "trips",
            &serde_json::json!({"query": "goa"}),
            true,
            "No upcoming trips matching \"goa\" found in the booking mails of the last 90 days in Gmail.",
        );
        let out = run_evidence_chain("You have no trips to Goa coming up.", &ev, EvidenceWhere::Front);
        assert!(out.ends_with("I searched your booking mails for \"goa\"."), "{out}");
        let mut parcels = TurnEvidence::default();
        parcels.observe(
            "parcels",
            &serde_json::json!({}),
            true,
            "No open parcels found in the order mails of the last 90 days in Gmail.",
        );
        let out = run_evidence_chain("There are no parcels on the way.", &parcels, EvidenceWhere::Front);
        assert!(out.ends_with("I searched your order mails."), "{out}");
        let mut failed = TurnEvidence::default();
        failed.observe(
            "trips",
            &serde_json::json!({}),
            false,
            "Could not read his mail. Gmail: Gmail search failed (HTTP 401)",
        );
        let out = run_evidence_chain("You have no upcoming trips.", &failed, EvidenceWhere::Front);
        assert!(!out.contains("no upcoming trips"), "{out}");
        assert!(out.contains("I couldn't check your booking and order mails"), "{out}");
    }

    /// "You pay about ₹700 a month for subscriptions" is held to the monthly
    /// total the bills reader gave; a "no subscriptions" says where it
    /// looked, and is withdrawn when the mail could not be read.
    #[test]
    fn a_subscription_total_is_held_to_what_the_bills_reader_said() {
        let mut ev = TurnEvidence::default();
        ev.observe(
            "bills",
            &serde_json::json!({"action": "total"}),
            true,
            "Monthly total: subscriptions ₹623.92 a month; every bill counted ₹1,422.92 a month (yearly and quarterly ones spread over their months; card statements left out, as they are what he spent).\n- Netflix: ₹499 a month\n- Amazon Prime: ₹124.92 a month (₹1,499 yearly)",
        );
        let right = "Your subscriptions come to ₹623.92 a month, Netflix being ₹499 of it.";
        assert_eq!(verify_file_and_channel_claims(right, &ev), right);
        let wrong =
            verify_file_and_channel_claims("You spend about ₹700 a month on subscriptions. Want the list?", &ev);
        assert_eq!(
            wrong,
            "From your mail: subscriptions ₹623.92 a month; every bill counted ₹1,422.92 a month. Want the list?"
        );
        // with nothing read, a figure is not given
        let out = verify_file_and_channel_claims("Your subscriptions cost Rs 650 per month.", &TurnEvidence::default());
        assert_eq!(out, "I haven't read your bills in this turn, so I can't give that monthly total yet.");
        // no figure, or no month, is no such claim
        let plain = "Your Airtel bill of ₹799 is due on Friday.";
        assert_eq!(verify_file_and_channel_claims(plain, &TurnEvidence::default()), plain);

        let mut none = TurnEvidence::default();
        none.observe(
            "bills",
            &serde_json::json!({"query": "spotify"}),
            true,
            "No bills or subscriptions matching \"spotify\" found in the mail of the last 12 months in Gmail.",
        );
        let out = run_evidence_chain("There is no subscription to Spotify.", &none, EvidenceWhere::Front);
        assert!(out.ends_with("I searched your bill mails for \"spotify\"."), "{out}");
        let mut failed = TurnEvidence::default();
        failed.observe("bills", &serde_json::json!({}), false, "Could not read his mail. Gmail: HTTP 401");
        let out = run_evidence_chain("You have no subscriptions renewing.", &failed, EvidenceWhere::Front);
        assert!(!out.contains("no subscriptions"), "{out}");
        assert!(out.contains("I couldn't check your bill mails"), "{out}");
    }

    /// The chat's page watch tool is "watch", not "watch_add": a reply of
    /// "I'll tell you when it changes" after setting one was bounced as an
    /// empty promise and ended as "a step failed".
    #[test]
    fn a_watch_set_by_either_watch_tool_counts_as_something_started() {
        for (tool, out) in [
            ("watch", "watch set (id 3): https://x.in/p changed (every 60min)"),
            ("watch_local", "Watching Port 8080 every 5 min (watch #4); it's answering now."),
            ("watch_add", "Watching https://x.in/p every 60 min (watch #5)."),
            ("watch_mail", "Watching his mail for the bank every 15 min (watch #6); only new ones are told."),
        ] {
            let mut ev = TurnEvidence::default();
            ev.observe(tool, &serde_json::json!({}), true, out);
            assert_eq!(ev.schedules_recorded, 1, "{tool}");
            let mut failed = TurnEvidence::default();
            failed.observe(tool, &serde_json::json!({}), false, "error: no");
            assert_eq!(failed.schedules_recorded, 0, "{tool}");
        }
    }

    /// His calendar on a CalDAV server backs "nothing on" the same way
    /// Google's does, and a failed read of it withdraws the claim.
    #[test]
    fn a_caldav_calendar_backs_and_withdraws_an_empty_day_like_google() {
        let mut cal = TurnEvidence::default();
        cal.observe(
            "caldav_list",
            &serde_json::json!({"time_min": "2027-01-08", "time_max": "2027-01-08T23:59"}),
            true,
            "No calendar events in that range.",
        );
        let out = run_evidence_chain("You have no meetings on Friday.", &cal, EvidenceWhere::Front);
        assert!(out.ends_with("I checked your calendar from 2027-01-08 to 2027-01-08T23:59."), "{out}");
        let mut failed = TurnEvidence::default();
        failed.observe(
            "caldav_list",
            &serde_json::json!({}),
            false,
            "Calendar read failed: the calendar server refused the sign-in (401), so nothing was read",
        );
        let out = run_evidence_chain("You have no events tomorrow.", &failed, EvidenceWhere::Front);
        assert!(!out.contains("no events"), "{out}");
        assert!(out.contains("I couldn't check your calendar"), "{out}");
    }

    /// His Outlook backs "sent" and "nothing on" the way Gmail and Google's
    /// calendar do, and a send from Outlook does not back one on another channel.
    #[test]
    fn outlook_backs_sends_empty_days_and_searches_like_google() {
        let mut sent = TurnEvidence::default();
        sent.observe(
            "outlook_send",
            &serde_json::json!({}),
            true,
            "Email sent to ana@example.com from Outlook — \"Hi\".",
        );
        assert!(sent.delivered_confirmed);
        assert!(channel_backs("I emailed Ana.", &sent.sent_channels));
        assert!(channel_backs("I sent it on Outlook.", &sent.sent_channels));
        assert!(!channel_backs("I sent it on WhatsApp.", &sent.sent_channels));
        let mut carded = TurnEvidence::default();
        carded.observe("outlook_send", &serde_json::json!({}), true, "card sent");
        assert!(!carded.delivered_confirmed && carded.sent_channels.is_empty());
        let mut gm = TurnEvidence::default();
        gm.observe("mail_send", &serde_json::json!({}), true, "Email sent to a@b.com — \"Hi\" (id: 1).");
        assert!(!channel_backs("I sent it on Outlook.", &gm.sent_channels));

        let mut cal = TurnEvidence::default();
        cal.observe(
            "outlook_calendar",
            &serde_json::json!({"time_min": "2027-01-08", "time_max": "2027-01-08T23:59"}),
            true,
            "No calendar events in that range.",
        );
        let out = run_evidence_chain("You have no meetings on Friday.", &cal, EvidenceWhere::Front);
        assert!(out.ends_with("I checked your calendar from 2027-01-08 to 2027-01-08T23:59."), "{out}");
        let mut failed = TurnEvidence::default();
        failed.observe(
            "outlook_calendar",
            &serde_json::json!({}),
            false,
            "Calendar read failed: Microsoft refused it (401 ), so nothing was read",
        );
        let out = run_evidence_chain("You have no events tomorrow.", &failed, EvidenceWhere::Front);
        assert!(!out.contains("no events") && out.contains("I couldn't check your calendar"), "{out}");
        // A free-time search that failed can't back "you're free all week".
        for tool in ["outlook_free_time", "caldav_free_time"] {
            let mut free = TurnEvidence::default();
            free.observe(tool, &serde_json::json!({}), false, "Calendar read failed: the server refused it");
            let out = run_evidence_chain("You're free all of Monday.", &free, EvidenceWhere::Front);
            assert!(out.contains("I couldn't check your calendar"), "{tool}: {out}");
        }

        let mut mail = TurnEvidence::default();
        mail.observe(
            "outlook_search",
            &serde_json::json!({"query": "from:ana lease"}),
            true,
            "No matching messages found.",
        );
        let out = run_evidence_chain("No, Ana hasn't sent anything about the lease.", &mail, EvidenceWhere::Front);
        assert!(out.ends_with("I searched your Outlook mail for \"from:ana lease\"."), "{out}");

        let mut tidy = TurnEvidence::default();
        tidy.observe("outlook_tidy", &serde_json::json!({}), true, "Tidied: archived 3 messages in Outlook.");
        assert_eq!(tidy.mail_tidied, vec![("archived".to_string(), 3)]);
    }

    #[test]
    fn unchecked_absence_channel_backs_and_file_put_claim() {
        let mut ev = TurnEvidence::default();
        ev.observe("calendar_list", &serde_json::json!({}), false, "Google is not connected. Connect first.");
        let out = run_evidence_chain("You have no events tomorrow. Your reminder is fine.", &ev, EvidenceWhere::Front);
        assert!(!out.contains("no events"), "{out}");
        assert!(out.contains("I couldn't check your calendar; Google is not connected."), "{out}");
        assert!(out.contains("reminder is fine"), "{out}");

        let mut ev2 = TurnEvidence::default();
        ev2.observe("mail_send", &serde_json::json!({}), true, "Email sent to a@b.com — \"Hi\" (id: 1).");
        assert!(channel_backs("I emailed Ana.", &ev2.sent_channels));
        assert!(!channel_backs("I sent it on WhatsApp.", &ev2.sent_channels));
        assert!(channel_backs("I sent Ana the text.", &ev2.sent_channels));
        let fixed = verify_file_and_channel_claims("I've put it in shortlist.pdf. I sent it on WhatsApp.", &ev2);
        assert!(fixed.contains("No file was written"), "{fixed}");
        assert!(fixed.contains("Nothing was sent on that channel"), "{fixed}");
    }

    /// Seen with a small free model on GitHub: a reply claimed a reminder
    /// that nothing set, and the line put in its place spoke of "the store".
    /// Seen on a free model: "I've updated the reminder to 8 PM tomorrow"
    /// after only looking at the reminders; it stayed at 7.
    #[test]
    fn a_claimed_reminder_change_with_nothing_moved_is_withdrawn() {
        let mut looked = TurnEvidence::default();
        looked.observe("list_reminders", &serde_json::json!({}), true, "Upcoming: Thu 19:00 water the plants");
        let out = guard_reminder_claim("I've updated the reminder to 8 PM tomorrow. Anything else?", &looked);
        assert_eq!(out, "I haven't changed that reminder yet: nothing moved it in this turn. Anything else?");
        let mut moved = TurnEvidence::default();
        moved.observe(
            "manage_schedule",
            &serde_json::json!({"action": "move"}),
            true,
            "Moved: water the plants to Thu 20:00",
        );
        let kept = "I've updated the reminder to 8 PM tomorrow.";
        assert_eq!(guard_reminder_claim(kept, &moved), kept);
        let mut same = TurnEvidence::default();
        same.observe(
            "set_reminder",
            &serde_json::json!({}),
            true,
            "That one is already set, for Thu 19:00: water the plants. Nothing new was added.",
        );
        assert!(guard_reminder_claim(kept, &same).starts_with("I haven't changed"));
        assert_eq!(guard_reminder_claim("Your reminder is set for 7 PM.", &looked), "Your reminder is set for 7 PM.");
    }

    /// Seen on the free model: "I've scheduled a reminder to book a table
    /// for two ... It's set for 30 minutes from now", and none existed.
    #[test]
    fn a_claimed_scheduled_reminder_with_none_set_is_withdrawn() {
        let out = guard_reminder_claim(
            "I've scheduled a reminder to book a table for two at a nice restaurant tonight.",
            &TurnEvidence::default(),
        );
        assert!(out.starts_with("No reminder was set"), "{out}");
    }

    #[test]
    fn a_claimed_reminder_with_none_set_is_withdrawn_in_plain_words() {
        let ev = TurnEvidence::default();
        let out = guard_reminder_claim("I've set a reminder for 9 AM. What should the email say?", &ev);
        assert_eq!(out, "No reminder was set: nothing saved one in this turn. What should the email say?");
        assert!(!out.contains("store"));
    }

    /// Seen with a small free model on GitHub: asked to email his landlord
    /// with no way to send mail, it answered "I've sent an email to your
    /// landlord". A send of "an email" names its channel as much as
    /// "emailed" does, so with nothing sent the claim is withdrawn.
    /// "Archived 12 newsletters" stands only on a tidy that did that.
    #[test]
    fn a_claimed_share_task_or_doc_edit_needs_the_change_behind_it() {
        let none = TurnEvidence::default();
        let said = [
            ("I've shared it with ravi@example.com.", "Nothing was shared: no Drive share went through in this turn."),
            (
                "Shared the resume with Ravi, who can view it.",
                "Nothing was shared: no Drive share went through in this turn.",
            ),
            ("Added buy milk to your Google Tasks.", "Nothing changed in your Google Tasks in this turn."),
            (
                "I've edited the doc: the date now says 2026.",
                "The doc was not changed: no edit went through in this turn.",
            ),
        ];
        for (claim, line) in said {
            assert_eq!(verify_file_and_channel_claims(claim, &none), line, "{claim}");
        }
        // plain talk is left alone
        for plain in ["I've shared the PDF with you above.", "I marked it in my notes.", "Here is the doc."] {
            assert_eq!(verify_file_and_channel_claims(plain, &none), plain);
        }
        // a card that is still up says so
        let mut waiting = TurnEvidence::default();
        waiting.observe("drive_share", &serde_json::json!({}), true, "Card sent; waiting on his tap.");
        assert_eq!(
            verify_file_and_channel_claims("I've shared it with ravi@example.com.", &waiting),
            "Nothing has been shared yet: it waits for your tap on the card."
        );
        // the tools' own lines back the claims
        let mut ev = TurnEvidence::default();
        ev.observe(
            "drive_share",
            &serde_json::json!({}),
            true,
            "Shared \"Resume\" with ravi@example.com: they can view.",
        );
        ev.observe("google_tasks", &serde_json::json!({}), true, "Added \"buy milk\" to your Google Tasks (My Tasks).");
        ev.observe(
            "docs_edit",
            &serde_json::json!({}),
            true,
            "Edited the doc \"Resume\": added a line under \"Experience\".",
        );
        assert_eq!(ev.google_done, ["shared", "tasks_added", "doc"]);
        for (claim, _) in said {
            assert_eq!(verify_file_and_channel_claims(claim, &ev), claim);
        }
        // adding is not completing
        assert_eq!(
            verify_file_and_channel_claims("I've marked buy milk done in your Google Tasks.", &ev),
            "Nothing changed in your Google Tasks in this turn."
        );
    }

    #[test]
    fn a_claimed_mail_tidy_must_match_what_the_tidy_did() {
        let none = TurnEvidence::default();
        for said in [
            "I've archived the 12 newsletters.",
            "Archived 12 newsletters from your inbox.",
            "Done, I unsubscribed you from the Weekly Digest mailing list.",
            "I marked everything from Priya as read.",
        ] {
            assert_eq!(
                verify_file_and_channel_claims(said, &none),
                "Nothing in your mail was changed in this turn.",
                "{said}"
            );
        }
        // a tap that did it backs the claim, in its own words and number
        let mut ev = TurnEvidence::default();
        ev.observe("mail_tidy", &serde_json::json!({}), false, "error: the card named no messages");
        ev.observe("mailbox_tidy", &serde_json::json!({}), true, "card sent");
        assert!(ev.mail_tidied.is_empty());
        ev.observe(
            "mailbox_tidy",
            &serde_json::json!({}),
            true,
            "Tidied: archived 12 messages from INBOX to \"Archive\". That is 12 of the 12 on the card.",
        );
        assert_eq!(ev.mail_tidied, [("archived".to_string(), 12)]);
        let kept = "I've archived the 12 newsletters.";
        assert_eq!(verify_file_and_channel_claims(kept, &ev), kept);
        assert_eq!(verify_file_and_channel_claims("Archived them all.", &ev), "Archived them all.");
        // a wrong number or a different change is put right from the run
        assert_eq!(
            verify_file_and_channel_claims("I've archived 20 newsletters.", &ev),
            "What changed in your mail: archived 12."
        );
        assert_eq!(
            verify_file_and_channel_claims("I deleted the promos from this week.", &ev),
            "What changed in your mail: archived 12."
        );
        // other sentences are left alone
        let other = "I moved the meeting to 3 PM. Your inbox has 4 unread messages.";
        assert_eq!(verify_file_and_channel_claims(other, &none), other);
    }

    #[test]
    fn a_claimed_home_change_needs_the_hub_to_have_done_it() {
        let none = TurnEvidence::default();
        for said in [
            "I've dimmed the bedroom lights to 30%.",
            "Done, paused the TV.",
            "I unlocked the front door.",
            "Skipped to the next song on the kitchen speaker.",
        ] {
            assert_eq!(
                verify_file_and_channel_claims(said, &none),
                "Nothing at home was changed in this turn.",
                "{said}"
            );
        }
        // a card still waiting is said as such
        let mut waiting = TurnEvidence::default();
        waiting.observe("home_control", &serde_json::json!({}), true, "Waiting on your tap on the approval card.");
        assert_eq!(
            verify_file_and_channel_claims("I unlocked the front door.", &waiting),
            "Nothing at home has changed yet: it waits for your tap on the card."
        );
        // the hub's own "done" backs it
        let mut done = TurnEvidence::default();
        done.observe(
            "home_control",
            &serde_json::json!({}),
            true,
            "done: set Bedroom light (light.bedroom) to 30% brightness.",
        );
        let kept = "I've dimmed the bedroom lights to 30%.";
        assert_eq!(verify_file_and_channel_claims(kept, &done), kept);
        // other sentences, and alarms that are reminders, are left alone
        let other = "I set an alarm for 7 AM. I closed the issue on GitHub. The lamp is on.";
        assert_eq!(verify_file_and_channel_claims(other, &none), other);
    }

    #[test]
    fn a_claimed_email_with_nothing_sent_is_withdrawn() {
        let ev = TurnEvidence::default();
        let fixed = verify_file_and_channel_claims(
            "I've sent an email to your landlord with a request to adjust the rent due date. Please let me know if there are any changes needed.",
            &ev,
        );
        assert!(!fixed.contains("sent an email"), "{fixed}");
        assert!(fixed.starts_with("Nothing was sent: no message went out"), "{fixed}");
        for said in ["I sent him a text message saying you'd be late.", "I've sent Ravi a WhatsApp about it."] {
            assert!(verify_file_and_channel_claims(said, &ev).starts_with("Nothing was sent"), "{said}");
        }
        let mut mailed = TurnEvidence::default();
        mailed.observe("mail_send", &serde_json::json!({}), true, "Email sent to a@b.com — \"Hi\" (id: 1).");
        let kept = "I've sent an email to your landlord.";
        assert_eq!(verify_file_and_channel_claims(kept, &mailed), kept);
        assert_eq!(verify_file_and_channel_claims("I sent you the file.", &ev), "I sent you the file.");
    }
}

#[cfg(test)]
mod own_record_tests {
    use super::{run_evidence_chain, EvidenceWhere, TurnEvidence};

    fn after(ask: &str, earlier: &str, reply: &str) -> String {
        let ev =
            TurnEvidence { user_text: ask.to_string(), his_earlier: earlier.to_string(), ..TurnEvidence::default() };
        run_evidence_chain(reply, &ev, EvidenceWhere::Front)
    }

    #[test]
    fn a_figure_from_his_own_past_is_not_sent_to_a_live_page() {
        let earlier = "Sold out at the farmers market, made $420.";
        let reply = "Your market takings came to $420.";
        assert_eq!(after("How much did I earn at the market?", earlier, reply), reply);
        // Worked out from what he said.
        let reply = "The taxi fare cost $6 more.";
        assert_eq!(after("How much more was my taxi than the train?", "train $6, taxi $12", reply), reply);
    }

    #[test]
    fn a_price_as_it_stands_now_still_needs_a_page() {
        let out = after("What is the gold price today?", "gold was $420 when I looked", "The gold price is $420.");
        assert!(out.contains("not checked"), "{out}");
        let out = after("What is the gold price?", "my rent is $900", "The gold price is $420.");
        assert!(out.contains("not checked"), "{out}");
    }

    #[test]
    fn having_no_record_of_something_is_not_a_claim_about_a_page() {
        let reply = "There is no mention of a camping trip in what you told me.";
        assert_eq!(after("How long was my trip?", "", reply), reply);
    }
}

#[cfg(test)]
mod pc_claim_tests {
    use super::{verify_file_and_channel_claims, TurnEvidence};
    use serde_json::json;

    /// "I moved 12 files to the trash" and "I killed it" need the change that
    /// ran behind them; a card still waiting on his tap is not the change.
    #[test]
    fn a_claim_about_his_files_or_a_program_needs_the_change_behind_it() {
        let none = TurnEvidence::default();
        for said in [
            "I moved 12 files to the trash.",
            "Done, I trashed the old downloads.",
            "I killed it.",
            "I've moved the PDFs into Documents/College.",
        ] {
            assert_eq!(
                verify_file_and_channel_claims(said, &none),
                "Nothing on your computer was changed in this turn.",
                "{said}"
            );
        }
        let mut waiting = TurnEvidence::default();
        waiting.observe("pc_files", &json!({}), true, "Waiting on your tap on the approval card.");
        assert!(waiting.pc_changed.is_empty() && waiting.pc_waiting);
        assert_eq!(
            verify_file_and_channel_claims("I moved 12 files to the trash.", &waiting),
            "Nothing on your computer has changed yet: it waits for your tap on the card."
        );
        // the run backs the claim, in its own kind and number
        let mut ev = TurnEvidence::default();
        ev.observe(
            "pc_files",
            &json!({}),
            true,
            "Moved 12 files to the trash: a.zip, b.iso. They can be brought back from the trash.",
        );
        ev.observe("pc_system", &json!({}), true, "Stopped 1 process: sleep (pid 42).");
        assert_eq!(ev.pc_changed, [("trashed".to_string(), 12), ("stopped".to_string(), 1)]);
        for kept in ["I moved 12 files to the trash.", "I killed it.", "Cleaned up Downloads: I trashed the old files."]
        {
            assert_eq!(verify_file_and_channel_claims(kept, &ev), kept, "{kept}");
        }
        assert_eq!(
            verify_file_and_channel_claims("I moved 20 files to the trash.", &ev),
            "What changed on your computer: moved 12 to the trash, stopped 1."
        );
        assert_eq!(
            verify_file_and_channel_claims("I've moved the PDFs into Documents/College.", &ev),
            "What changed on your computer: moved 12 to the trash, stopped 1."
        );
        // a file copied out to send is a file written for this reply
        let mut sent = TurnEvidence::default();
        sent.observe("pc_files", &json!({}), true, "Copied resume.pdf (20.0 KB) from ~/Documents for delivery.");
        assert!(sent.files_written);
        // other sentences and other checks are left alone
        for other in ["I moved the meeting to 3 PM.", "I removed the red-eye from the photo.", "I stopped the task."] {
            assert!(!verify_file_and_channel_claims(other, &none).contains("your computer"), "{other}");
        }
    }
}

#[cfg(test)]
mod backup_and_spotify_claim_tests {
    use super::*;
    use serde_json::json;

    /// "Backed up!" with no run, or "Playing lofi" when Spotify refused, is
    /// put right from what the tools did this turn.
    #[test]
    fn backed_up_and_now_playing_need_a_run_behind_them() {
        let none = TurnEvidence::default();
        for said in ["Backed up!", "I've backed up your College folder.", "Done, backed up to Drive."] {
            assert_eq!(verify_file_and_channel_claims(said, &none), "Nothing was backed up in this turn.", "{said}");
        }
        let mut waiting = TurnEvidence::default();
        waiting.observe("pc_backup", &json!({}), true, "Waiting on your tap on the approval card.");
        assert_eq!(
            verify_file_and_channel_claims("I backed up College.", &waiting),
            "Nothing has been backed up yet: it waits for your tap on the card."
        );
        let mut ran = TurnEvidence::default();
        ran.observe(
            "pc_backup",
            &json!({}),
            true,
            "Backed up ~/College to Drive (College): 3 files copied (1.0 KB), 40 unchanged.",
        );
        assert_eq!(verify_file_and_channel_claims("I backed up College.", &ran), "I backed up College.");
        // talk of an earlier run is left alone
        for other in ["Your last backup ran at 02:00.", "It is backed up every night."] {
            assert_eq!(verify_file_and_channel_claims(other, &none), other);
        }

        for said in ["Playing some lofi for you.", "Now playing: Rainy Study by Made Up Beats.", "I paused the music."]
        {
            assert_eq!(
                verify_file_and_channel_claims(said, &none),
                "Nothing was played or changed on Spotify in this turn.",
                "{said}"
            );
        }
        let mut free = TurnEvidence::default();
        free.observe("spotify", &json!({}), false, "Playing, pausing and skipping from here need Spotify Premium, and Spotify says this account doesn't have it. I can still search.");
        let fixed = verify_file_and_channel_claims("Playing Rainy Study now.", &free);
        assert!(fixed.starts_with("Nothing changed on Spotify: ") && fixed.contains("Premium"), "{fixed}");
        let mut played = TurnEvidence::default();
        played.observe("spotify", &json!({}), true, "Playing Rainy Study by Made Up Beats.");
        assert_eq!(verify_file_and_channel_claims("Playing some lofi for you.", &played), "Playing some lofi for you.");
        let mut paused = TurnEvidence::default();
        paused.observe("spotify", &json!({}), true, "Paused.");
        assert_eq!(verify_file_and_channel_claims("I paused the music.", &paused), "I paused the music.");
        // other plays are left alone
        assert_eq!(verify_file_and_channel_claims("I paused the job.", &none), "I paused the job.");
    }
}

#[cfg(test)]
mod log_claim_tests {
    use super::*;
    use serde_json::json;

    /// "Logged!" with nothing written, or a month total the log never gave,
    /// is put right from what the log said this turn.
    #[test]
    fn log_claims_are_held_to_what_the_log_said() {
        let idle = TurnEvidence::default();
        assert_eq!(
            verify_file_and_channel_claims("Logged 5 km run.", &idle),
            "Nothing was written to your log in this turn."
        );
        assert_eq!(
            verify_file_and_channel_claims("You ran 23 km this month.", &idle),
            "I haven't read your log in this turn, so I can't give that total yet."
        );
        assert!(verify_file_and_channel_claims("You're on a 6-day streak!", &idle).contains("can't give the streak"));
        // signing in is not logging, and chat about running is left alone
        for other in ["I logged in to the portal.", "You ran a great race.", "Nice run!"] {
            assert_eq!(verify_file_and_channel_claims(other, &idle), other, "{other}");
        }

        let mut ev = TurnEvidence::default();
        ev.observe(
            "personal_log",
            &json!({"action": "add"}),
            true,
            "Logged: 5 km run, today (entry 3). this month: run: 23 km over 4 entries on 4 days. Streak: 4 days in a row.",
        );
        assert_eq!(ev.log_added, 1);
        for kept in [
            "Logged 5 km run.",
            "Done, logged it.",
            "You've run 23 km this month.",
            "That's a 4-day streak.",
            "You ran 23 km so far.",
        ] {
            assert_eq!(verify_file_and_channel_claims(kept, &ev), kept, "{kept}");
        }
        let wrong = verify_file_and_channel_claims("Logged 8 km run.", &ev);
        assert!(wrong.starts_with("Logged: 5 km run"), "{wrong}");
        let wrong = verify_file_and_channel_claims("You ran 30 km this month.", &ev);
        assert!(wrong.starts_with("Your log says: Logged: 5 km run") && wrong.contains("23 km"), "{wrong}");
        assert!(!verify_file_and_channel_claims("That's a 9-day streak.", &ev).contains("9-day"));

        // a total read without adding anything backs the total, not a new entry
        let mut read = TurnEvidence::default();
        read.observe(
            "personal_log",
            &json!({"action": "total"}),
            true,
            "Totals this month (2027-01-01 to 2027-01-31):\nrun: 23 km over 4 entries on 4 days",
        );
        assert_eq!(verify_file_and_channel_claims("You ran 23 km this month.", &read), "You ran 23 km this month.");
        assert_eq!(
            verify_file_and_channel_claims("Logged it.", &read),
            "Nothing was written to your log in this turn."
        );
    }

    /// "I've added Notion" and "I've commented on the PR" stand only on an
    /// add or a comment that went through in the turn; a card still up says so.
    #[test]
    fn a_claimed_app_or_comment_needs_the_change_behind_it() {
        let none = TurnEvidence::default();
        let said = [
            ("I've added Notion.", "Nothing was added: no app was connected in this turn."),
            ("Done, connected your GitHub.", "Nothing was added: no app was connected in this turn."),
            ("Linear is now connected.", "Nothing was added: no app was connected in this turn."),
            ("I've removed the Notion server.", "Nothing was removed in this turn."),
            ("I've commented on acme/widgets#7.", "No comment was posted in this turn."),
            ("I left a comment saying it looks good.", "No comment was posted in this turn."),
        ];
        for (claim, line) in said {
            assert_eq!(verify_file_and_channel_claims(claim, &none), line, "{claim}");
        }
        // a task added to Todoist is not the app being added
        for plain in ["I've added buy milk to your Todoist.", "Here are the PRs waiting on you."] {
            assert_eq!(verify_file_and_channel_claims(plain, &none), plain);
        }
        let mut waiting = TurnEvidence::default();
        waiting.observe("add_tool_server", &serde_json::json!({}), true, "Waiting on your tap on the card.");
        assert_eq!(
            verify_file_and_channel_claims("I've added Notion.", &waiting),
            "Nothing has been added yet: it waits for your tap on the card."
        );
        let mut cwait = TurnEvidence::default();
        cwait.observe("github_comment", &serde_json::json!({}), true, "Waiting on your tap on the card.");
        assert_eq!(
            verify_file_and_channel_claims("I've commented on the PR.", &cwait),
            "Nothing has been posted yet: the comment waits for your tap on the card."
        );
        let mut ev = TurnEvidence::default();
        ev.observe(
            "add_tool_server",
            &serde_json::json!({}),
            true,
            "Added Notion (https://mcp.notion.com/mcp) to his tool servers.",
        );
        ev.observe(
            "github_comment",
            &serde_json::json!({}),
            true,
            "Commented on acme/widgets#7: https://github.com/acme/widgets/pull/7#c1",
        );
        ev.observe("remove_tool_server", &serde_json::json!({}), true, "Removed the tool server \"linear\".");
        assert_eq!(ev.app_done, ["added", "commented", "removed"]);
        for (claim, _) in said {
            assert_eq!(verify_file_and_channel_claims(claim, &ev), claim);
        }
    }
}

#[cfg(test)]
mod list_claim_tests {
    use super::*;
    use serde_json::json;

    /// "Added milk and eggs to your shopping list" with nothing added is put
    /// right; after a real add it stands, and talk about lists is left alone.
    #[test]
    fn list_claims_need_a_list_change_behind_them() {
        let idle = TurnEvidence::default();
        for claim in [
            "Added milk and eggs to your shopping list.",
            "Done, I've put it on your packing list.",
            "Saved the article to your read later.",
            "Ticked off eggs.",
            "I've cleared your shopping list.",
        ] {
            assert_eq!(
                verify_file_and_channel_claims(claim, &idle),
                "Nothing was changed on your lists in this turn.",
                "{claim}"
            );
        }
        for other in [
            "Your shopping list has milk and eggs.",
            "Want me to add bread to the list?",
            "I've added that page to your watch list.",
            "Added it to your reminders list.",
        ] {
            assert_eq!(verify_file_and_channel_claims(other, &idle), other, "{other}");
        }
        let mut ev = TurnEvidence::default();
        ev.observe(
            "lists",
            &json!({"action": "add"}),
            true,
            "Added to your Shopping list: milk, eggs.\nShopping list:\n☐ milk\n☐ eggs",
        );
        assert_eq!(ev.list_changed, 1);
        let kept = "Added milk and eggs to your shopping list.";
        assert_eq!(verify_file_and_channel_claims(kept, &ev), kept);
        let mut todo = TurnEvidence::default();
        todo.observe("todo", &json!({"action": "add"}), true, "Todo 4 added.");
        assert_eq!(verify_file_and_channel_claims("Put it on your to-do list.", &todo), "Put it on your to-do list.");
    }
}
