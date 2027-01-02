//! Approval cards, handbacks, button presses and the yes/no answers to them.

use super::*;

/// A card for the same action is not sent again while the first is fresh.
pub(crate) const CARD_FRESH_S: f64 = 600.0;

/// The named deletion a command card asks for, without a listing tacked on:
/// `rm a`, `rm -f a` and `rm a && ls` are one question to him, not three.
pub(crate) fn deletion_asked(summary: &str) -> Option<&str> {
    let act = match summary.split_once(", then lists ") {
        Some((head, tail)) if !tail.contains(", then ") => head,
        _ => summary,
    };
    (act.starts_with("deletes ") && !act.contains("does not say which")).then_some(act)
}

pub(crate) async fn ask_approval_inner(shared: Arc<AgentShared>, req: ApprovalRequest) -> Result<String, String> {
    let waiting = shared.pending_approvals.lock().unwrap_or_else(|e| e.into_inner()).values().any(|p| {
        p.chat_id == req.chat_id
            && p.thread_id == req.thread_id
            && p.task_id == req.task_id
            && p.tool_name == req.tool_name
            && ((p.command == req.command && p.args == req.args)
                || (req.task_id.is_some()
                    && req.tool_name == "shell"
                    && deletion_asked(&req.summary).is_some()
                    && deletion_asked(&req.summary) == deletion_asked(&p.summary)))
            && shared.clock.now_unix() - p.asked_at < CARD_FRESH_S
    });
    if waiting {
        return Ok("That is already waiting on his tap on the card above; do not ask again.".to_string());
    }
    let seq = APPROVAL_SEQ.fetch_add(1, Ordering::Relaxed);
    let ap_id = if let Some(tid) = req.task_id { format!("ap-sh-{tid}-{seq}") } else { format!("ap-sh-{seq}") };
    let mut gate_id: Option<String> = None;
    let mut link_note = String::new();
    let data_dir_s = shared.store.data_dir().to_string_lossy().into_owned();
    let base = shared.public_base_url.trim();
    if req.needs_factor && !base.is_empty() {
        consent::configure(&data_dir_s, base, consent::DEFAULT_TTL);
        let digest = consent::action_digest(&[&req.tool_name, &req.command]);
        if let Ok(opened) =
            consent::open_gate("approve", &req.summary, &digest, &ap_id, &req.risk_tier, "", &[], None, true)
        {
            gate_id = Some(opened.gate.id);
            link_note = format!(
                "\nThis action cannot be undone and requires your authenticator code here: {}",
                opened.gate.link
            );
        }
    }
    let clean_cmd = carddisplay::sanitize_command_for_display(&req.command, false);
    let clean_sum = carddisplay::sanitize_command_for_display(&req.summary, true);
    let mut text = format!("Approval needed ({}): {clean_sum}", req.risk_tier);
    if !clean_cmd.is_empty() {
        text.push_str(&format!("\nCommand: {clean_cmd}"));
    }
    if req.needs_factor {
        text.push_str(&link_note);
    }
    let mut card = OutboundMessage::plain(req.chat_id, text, None);
    card.thread_id = req.thread_id;
    let mut buttons = Vec::new();
    if !req.needs_factor {
        buttons.push(Button { label: "Approve".to_string(), callback_data: format!("ap:{ap_id}") });
        if !req.action_key.is_empty() && req.risk_tier != risk::CONSENT && !approvals::is_destructive_op(&req.summary) {
            buttons.push(Button { label: "Always allow".to_string(), callback_data: format!("ap:{ap_id}:always") });
        }
    }
    buttons.push(Button { label: "Deny".to_string(), callback_data: format!("deny:{ap_id}") });
    card.buttons = buttons;
    let to_target =
        req.args.get("to").or_else(|| req.args.get("name")).and_then(Value::as_str).unwrap_or("").trim().to_string();
    shared.pending_approvals.lock().unwrap_or_else(|e| e.into_inner()).insert(
        ap_id.clone(),
        PendingOwnerApproval {
            asked_at: shared.clock.now_unix(),
            task_id: req.task_id,
            chat_id: req.chat_id,
            thread_id: req.thread_id,
            card_mid: None,
            to_target,
            tool_name: req.tool_name,
            args: req.args,
            summary: req.summary,
            command: req.command,
            action_key: req.action_key,
            risk_tier: req.risk_tier.clone(),
            needs_factor: req.needs_factor,
            gate_id,
            is_handback: false,
        },
    );
    if let Some(ref sink) = shared.app_sink {
        sink.emit_event(
            "approval",
            json!({
                "approval": {
                    "id": ap_id,
                    "summary": clean_sum,
                    "risk": req.risk_tier,
                    "status": "pending",
                    "needs_factor": req.needs_factor,
                }
            }),
        );
    }
    let receipt = shared.channel.send(&card).await.map_err(|e| format!("could not send approval card: {e}"))?;
    if let Some(mid) = receipt.message_id {
        if let Some(entry) = shared.pending_approvals.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&ap_id) {
            entry.card_mid = Some(mid);
        }
    }
    if req.needs_factor {
        Ok("Waiting on out-of-band approval with your authenticator code.".to_string())
    } else {
        Ok("Waiting on your tap on the approval card.".to_string())
    }
}

/// Execute role handbacks queued by a worker, recording who did what in
/// `task_notes` (kind = `"handback"`) per VISION V28.
pub(crate) async fn run_handbacks(
    shared: &AgentShared,
    task_id: i64,
    task_title: &str,
    chat_id: i64,
    thread_id: Option<i64>,
) -> (Vec<String>, bool) {
    let pending = shared.handbacks.lock().unwrap_or_else(|e| e.into_inner()).remove(&task_id).unwrap_or_default();
    if pending.is_empty() {
        return (Vec::new(), false);
    }
    let mut sentences = Vec::new();
    let mut waiting_on_owner = false;
    let front_ctx = ToolContext::front(shared.store.data_dir().to_path_buf(), chat_id, None, thread_id);

    for (idx, hb) in pending.into_iter().enumerate() {
        let now = shared.clock.now_unix();
        if hb.needs_owner {
            waiting_on_owner = true;
            let carded = hb.tool_name == "shell"
                && shared
                    .pending_approvals
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .values()
                    .any(|p| p.task_id == Some(task_id) && p.tool_name == "shell" && !p.is_handback);
            if carded {
                sentences.push("It is waiting on your tap on the card above.".to_string());
                continue;
            }
            let ap_id = format!("ap-{task_id}-{idx}");
            let note = format!("Handed off {} (waiting on your tap: {}).", hb.tool_name, hb.reason);
            let _ = shared.store.task_note_add(task_id, &note, "handback", now);
            shared.pending_approvals.lock().unwrap_or_else(|e| e.into_inner()).insert(
                ap_id.clone(),
                PendingOwnerApproval {
                    asked_at: shared.clock.now_unix(),
                    task_id: Some(task_id),
                    chat_id,
                    thread_id,
                    card_mid: None,
                    to_target: String::new(),
                    tool_name: hb.tool_name.clone(),
                    args: hb.args.clone(),
                    summary: hb.reason.clone(),
                    command: String::new(),
                    action_key: String::new(),
                    risk_tier: "high".to_string(),
                    needs_factor: false,
                    gate_id: None,
                    is_handback: true,
                },
            );
            let mut card = OutboundMessage::plain(
                chat_id,
                format!("{task_title} needs your yes for {} ({}). Approve?", tool_in_words(&hb.tool_name), hb.reason),
                None,
            );
            card.thread_id = thread_id;
            card.buttons = vec![
                Button { label: "Approve".to_string(), callback_data: format!("ap:{ap_id}") },
                Button { label: "Deny".to_string(), callback_data: format!("deny:{ap_id}") },
            ];
            let _ = shared.channel.send(&card).await;
            let what = tool_in_words(&hb.tool_name);
            let mut what = what.chars();
            let first = what.next().map(|c| c.to_ascii_uppercase()).into_iter();
            sentences.push(format!("{} is waiting on your tap.", first.chain(what).collect::<String>()));
            continue;
        }

        let tool = shared.front_tools.lock().unwrap_or_else(|e| e.into_inner()).get(&hb.tool_name);
        let deny_pat = shared
            .front_tools
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .deny_match(&hb.tool_name)
            .map(ToString::to_string);
        let res = if let Some(pat) = deny_pat {
            Err(stick_core::ToolError::Denied(format!(
                "tool '{}' is switched off by deny pattern '{pat}'",
                hb.tool_name
            )))
        } else if let Some(t) = tool {
            checkpoints::call_tracked(t.as_ref(), hb.args, &front_ctx).await
        } else {
            Err(stick_core::ToolError::Failed(format!("no front tool named '{}'", hb.tool_name)))
        };
        match res {
            Ok(out) if out.ok => {
                let note = format!("Front role handled {}; I did it: {}", hb.tool_name, first_clause(&out.text));
                let _ = shared.store.task_note_add(task_id, &note, "handback", now);
                sentences.push(format!("I took care of {} myself.", hb.tool_name));
            }
            Ok(out) => {
                let note = format!("Front role tried {}; it failed: {}", hb.tool_name, first_clause(&out.text));
                let _ = shared.store.task_note_add(task_id, &note, "handback", now);
                sentences.push(format!("Tried {}, but it failed: {}.", hb.tool_name, first_clause(&out.text)));
            }
            Err(err) => {
                let note = format!("Front role tried {}; it failed: {}", hb.tool_name, first_clause(&err.to_string()));
                let _ = shared.store.task_note_add(task_id, &note, "handback", now);
                sentences.push(format!("Tried {}, but it failed: {}.", hb.tool_name, first_clause(&err.to_string())));
            }
        }
    }
    (sentences, waiting_on_owner)
}

pub(crate) fn parse_callback_data(data: &str) -> Option<(bool, &str, bool)> {
    if let Some(rest) = data.strip_prefix("ap:") {
        if let Some(id) = rest.strip_suffix(":always") {
            if !id.is_empty() && !id.contains(':') {
                return Some((true, id, true));
            }
            return None;
        }
        if !rest.is_empty() && !rest.contains(':') {
            return Some((true, rest, false));
        }
        return None;
    }
    if let Some(id) = data.strip_prefix("deny:") {
        if !id.is_empty() && !id.contains(':') {
            return Some((false, id, false));
        }
    }
    None
}

pub(crate) fn card_ttl_s(shared: &AgentShared) -> f64 {
    let minutes =
        shared.cfg_snapshot.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(30, |c| c.approval_ttl_minutes);
    minutes as f64 * 60.0
}

/// Fold a quiet chat just before the provider's prompt cache expires, so the
/// next message starts from a short history. At most once per quiet stretch.
pub(crate) async fn idle_fold_once(shared: &AgentShared) -> bool {
    if shared.paused_auto.load(Ordering::SeqCst) {
        return false;
    }
    let Some(ttl) = shared.provider.cache_ttl_s() else {
        return false;
    };
    let Ok(Some((newest, last_ts))) = shared.store.chat_last(CHAT_SESSION) else {
        return false;
    };
    let done = shared.store.kv_get("idle_folded_upto").ok().flatten().and_then(|v| v.parse::<i64>().ok());
    if !compact::idle_fold_due(shared.clock.now_unix(), last_ts, ttl, done, Some(newest)) {
        return false;
    }
    let _ = shared.store.kv_set("idle_folded_upto", &newest.to_string());
    rollsum::roll_idle(shared).await
}

pub(crate) fn expired_line(shared: &AgentShared, asked_at: f64) -> String {
    let at = stick_core::tz::fmt_in(&shared.timezone, asked_at + card_ttl_s(shared), "%H:%M")
        .unwrap_or_else(|_| "an earlier time".to_string());
    format!("This card expired at {at}. Nothing happened - ask me again if you still want it.")
}

/// Close the cards whose window has passed and say so, once.
pub(crate) async fn expire_cards(shared: &AgentShared) {
    let now = shared.clock.now_unix();
    let ttl = card_ttl_s(shared);
    let gone: Vec<PendingOwnerApproval> = {
        let mut map = shared.pending_approvals.lock().unwrap_or_else(|e| e.into_inner());
        let old: Vec<String> = map.iter().filter(|(_, p)| now - p.asked_at > ttl).map(|(id, _)| id.clone()).collect();
        old.iter().filter_map(|id| map.remove(id)).collect()
    };
    let Some(first) = gone.first() else {
        return;
    };
    for card in &gone {
        if let Some(task) = card.task_id {
            let note = "The approval card expired unanswered; nothing was run.";
            let _ = shared.store.task_note_add(task, note, "handback", now);
        }
    }
    let mut line = expired_line(shared, first.asked_at);
    if gone.len() > 1 {
        line = format!("{line} ({} cards in all.)", gone.len());
    }
    send_and_record(shared, first.chat_id, None, first.thread_id, &line, true).await;
}

/// `Some(true)` to pause all automatic work, `Some(false)` to resume it.
pub(crate) fn pause_words(text: &str) -> Option<bool> {
    static PAUSE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static RESUME: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    const WORK: &str = r"(?:all(?: of it)?|all (?:the )?(?:automatic|background|scheduled) (?:work|jobs|stuff)|(?:the )?(?:automatic|background|scheduled) (?:work|jobs|stuff)|(?:the |all )?schedules?|(?:the )?check-?ins|(?:the )?watches)";
    let pause = PAUSE.get_or_init(|| {
        regex::Regex::new(&format!(
            r"(?i)^\s*(?:(?:please|ok|okay|hey)[,. ]+)?(?:(?:pause|hold|freeze)(?: on)? (?:everything|{WORK})(?: for now| please)?|stop {WORK}(?: for now)?|go quiet(?: for now)?)\s*[.!]*\s*$"
        ))
        .expect("fixed pattern")
    });
    let resume = RESUME.get_or_init(|| {
        regex::Regex::new(&format!(
            r"(?i)^\s*(?:(?:ok|okay|alright|right)[,. ]+)?(?:(?:resume|unpause)(?: (?:everything|{WORK}))?|(?:start|restart|turn on|switch on) (?:everything|{WORK})(?: again)?|carry on with (?:everything|{WORK})(?: again)?|you can (?:start|carry on|resume)(?: (?:everything|{WORK}))? again)\s*[.!]*\s*$"
        ))
        .expect("fixed pattern")
    });
    if pause.is_match(text) {
        Some(true)
    } else if resume.is_match(text) {
        Some(false)
    } else {
        None
    }
}

pub(crate) fn delete_token(asked_at: f64) -> String {
    ((asked_at * 1000.0) as i64).to_string()
}

pub(crate) fn is_calendar_cancel(store: &dyn Store, text: &str) -> bool {
    guard::is_cancel_dated(text)
        && (!store.reminders_upcoming(1).unwrap_or_default().is_empty()
            || !store.schedules_active().unwrap_or_default().is_empty())
}

pub(crate) fn names_a_goal(store: &dyn Store, target: &str) -> bool {
    let live: Vec<_> = store.goals_list(50).unwrap_or_default().into_iter().filter(|g| g.status == "active").collect();
    if live.is_empty() {
        return false;
    }
    let low = target.to_ascii_lowercase();
    // "the", "search" and the like are in half of all goals and name none.
    const PLAIN: &[&str] = &[
        "the", "and", "for", "one", "all", "that", "this", "with", "from", "about", "you", "your", "task", "job",
        "run", "work", "search", "research", "check", "doing", "thing", "now",
    ];
    let subj: HashSet<&str> =
        low.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| w.len() >= 3 && !PLAIN.contains(w)).collect();
    if subj.contains("goal") || subj.contains("goals") {
        return true;
    }
    live.iter().any(|g| {
        let gl = g.text.to_ascii_lowercase();
        gl.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| subj.contains(w))
    })
}

/// The offers made, each line with the jobs it offered to run again.
pub(crate) fn offers(store: &dyn Store) -> Vec<(String, Vec<i64>)> {
    store.kv_get("again_offer").ok().flatten().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

pub(crate) fn offer_again(store: &dyn Store, task_id: i64, line: &str) {
    let mut all = offers(store);
    let line = line.trim();
    match all.iter_mut().find(|(l, _)| l == line) {
        Some((_, ids)) if !ids.contains(&task_id) => ids.push(task_id),
        Some(_) => {}
        None => all.push((line.to_string(), vec![task_id])),
    }
    if all.len() > 5 {
        all.drain(0..all.len() - 5);
    }
    let _ = store.kv_set("again_offer", &json!(all).to_string());
}

pub(crate) fn is_rerun_words(text: &str) -> bool {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| {
        regex::Regex::new(
            r"(?i)^\s*(?:(?:yes|yeah|ok(?:ay)?|sure|please)[,. ]+)?(?:please\s+)?(?:retry(?: (?:it|that|them))?|try (?:it |that |them )?again|(?:run|do) (?:it|that|them) again|(?:re-?run|redo) (?:it|that|them))(?: please)?[?.! ]*$",
        )
        .unwrap()
    });
    re.is_match(text)
}

pub(crate) async fn maybe_run_offered_again(
    shared: &Arc<AgentShared>,
    text: &str,
    ev: &InboundEvent,
    now: f64,
) -> bool {
    if !is_rerun_words(text) {
        return false;
    }
    let last_asst = shared
        .store
        .history(CHAT_SESSION, 6)
        .unwrap_or_default()
        .into_iter()
        .rev()
        .find(|r| r.role == "assistant")
        .map(|r| r.content.trim().to_string())
        .unwrap_or_default();
    // Only the jobs named by the line he is answering, not older ones.
    let mut all = offers(shared.store.as_ref());
    let Some(at) = all.iter().position(|(l, _)| l == &last_asst) else {
        return false;
    };
    let (_, ids) = all.remove(at);
    let _ = shared.store.kv_set("again_offer", &json!(all).to_string());
    let _ = shared.store.add_message(CHAT_SESSION, "user", text, ev.message_id, now);
    let mut running = Vec::new();
    for tid in ids {
        let Some(row) = shared.store.task_get(tid).ok().flatten() else {
            continue;
        };
        if row.status == "done" && row.result.as_deref().unwrap_or("").split_whitespace().count() >= 3 {
            continue;
        }
        if delegate_inner(
            Arc::clone(shared),
            &row.title,
            &row.brief,
            row.origin_msg.or(ev.message_id),
            ev.chat_id,
            ev.thread_id,
            // Run again with no more rights than it first had.
            task_is_restricted(shared, tid),
            None,
        )
        .is_ok()
        {
            running.push(format!("\"{}\"", row.title.chars().take(50).collect::<String>()));
        }
    }
    let reply = if running.is_empty() {
        "That one has finished since, so nothing was run again.".to_string()
    } else {
        format!("Running it again: {}.", running.join(", "))
    };
    send_and_record(shared, ev.chat_id, ev.message_id, ev.thread_id, &reply, true).await;
    true
}

pub(crate) fn is_plain_yes(text: &str) -> bool {
    matches!(
        text.trim().trim_end_matches(['.', '!', '?']).to_ascii_lowercase().as_str(),
        "yes" | "yeah" | "yep" | "yup" | "go ahead" | "do it" | "delete it"
    )
}

pub(crate) fn is_plain_no(text: &str) -> bool {
    matches!(
        text.trim().trim_end_matches(['.', '!', '?']).to_ascii_lowercase().as_str(),
        "no" | "nope" | "nah" | "keep" | "keep it" | "leave it" | "cancel"
    )
}

pub(crate) async fn handle_destructive_answer(
    shared: &Arc<AgentShared>,
    pd_text: &str,
    file: &str,
    yes: bool,
    user_words: &str,
    chat_id: i64,
    reply_to: Option<i64>,
    thread_id: Option<i64>,
    now: f64,
) {
    let _ = shared.store.kv_set("pending_destructive", "");
    let _ = shared.store.add_message(CHAT_SESSION, "user", user_words, reply_to, now);
    if !yes {
        send_and_record(shared, chat_id, reply_to, thread_id, "Okay - I've left everything as it is.", true).await;
        return;
    }
    // One of his files: moved aside here, so it can still be brought back. A
    // job could not do it, being kept to its own folder.
    if !file.is_empty() {
        let said = match set_aside(&shared.store.data_dir().join("out"), file, now) {
            Ok(()) => format!("Deleted {file}. A copy is kept in the trash folder, in case you want it back."),
            Err(e) => format!("I could not delete {file}: {e}. It is still there."),
        };
        send_and_record(shared, chat_id, reply_to, thread_id, &said, true).await;
        return;
    }
    send_and_record(shared, chat_id, reply_to, thread_id, "Okay - starting. I'll tell you what it removed.", true)
        .await;
    let title = derive_title(pd_text);
    let brief = format!(
        "He has just confirmed this destructive request in so many words: {pd_text}\n\nOnly touch paths inside this job's own folder or the specific folder he named; never anything outside it. If the target is outside, say so in one plain sentence and stop."
    );
    let _ = delegate_inner(Arc::clone(shared), &title, &brief, reply_to, chat_id, thread_id, false, None);
}

/// Move `name`, a file in `out`, into `out/.trash`.
pub(crate) fn set_aside(out: &std::path::Path, name: &str, now: f64) -> std::io::Result<()> {
    if name.contains(['/', '\\']) || name == ".." {
        return Err(std::io::Error::other("that is not a file name"));
    }
    let trash = out.join(".trash");
    fs::create_dir_all(&trash)?;
    fs::rename(out.join(name), trash.join(format!("{}-{name}", now as i64)))
}

pub(crate) async fn handle_pending_destructive_reply(
    shared: &Arc<AgentShared>,
    text: &str,
    ev: &InboundEvent,
    now: f64,
) -> bool {
    let Ok(Some(raw)) = shared.store.kv_get("pending_destructive") else {
        return false;
    };
    if raw.trim().is_empty() {
        return false;
    }
    let Ok(pd) = serde_json::from_str::<Value>(&raw) else {
        let _ = shared.store.kv_set("pending_destructive", "");
        return false;
    };
    let ts = pd.get("ts").and_then(Value::as_f64).unwrap_or(0.0);
    // A "yes" answers this question only where it was asked, and only while
    // it is the last thing said to him.
    if pd.get("chat").and_then(Value::as_i64) != Some(ev.chat_id) {
        return false;
    }
    let asked_last = shared
        .store
        .history(CHAT_SESSION, 6)
        .unwrap_or_default()
        .iter()
        .rev()
        .find(|r| r.role == "assistant")
        .is_some_and(|r| pd.get("prompt").and_then(Value::as_str) == Some(r.content.trim()));
    let fresh = now - ts < 600.0 && asked_last;
    let yes = is_plain_yes(text);
    let no = is_plain_no(text);
    if fresh && (yes || no) {
        let pd_text = pd.get("text").and_then(Value::as_str).unwrap_or("");
        handle_destructive_answer(
            shared,
            pd_text,
            pd.get("file").and_then(Value::as_str).unwrap_or(""),
            yes,
            text,
            ev.chat_id,
            ev.message_id,
            ev.thread_id,
            now,
        )
        .await;
        return true;
    }
    let _ = shared.store.kv_set("pending_destructive", "");
    false
}

/// What a tool does, said the way he would say it.
pub(crate) fn tool_in_words(name: &str) -> &'static str {
    match name {
        "shell" | "run_code" | "code_exec" => "a command to run",
        "send_person" => "a message to send",
        "mail_send" | "mailbox_send" | "outlook_send" => "an email to send",
        "mail_tidy" | "mailbox_tidy" | "outlook_tidy" => "a change to your mail",
        "calendar_manage" | "caldav_manage" | "outlook_calendar_manage" => "a calendar change",
        "contacts_save" => "a contact to save",
        "drive_upload" => "a file to upload",
        "docs_edit" => "a change to your Google Doc",
        "drive_share" => "a Drive share",
        "google_tasks" => "a task to delete",
        "pc_files" => "a change to your files",
        "pc_system" => "a step on your computer",
        "pc_backup" => "a backup of your files",
        "spotify" => "a change to your Spotify playlists",
        "personal_log" => "a log entry to delete",
        "github_comment" => "a comment to post",
        "add_tool_server" => "an app to add",
        "remove_tool_server" => "an app to remove",
        "lists" => "a list to clear",
        n if n.starts_with("browser") => "a step in the browser",
        _ => "one more step",
    }
}

pub(crate) fn card_thing(item: &PendingOwnerApproval) -> String {
    let to = item.to_target.trim();
    match item.tool_name.as_str() {
        "calendar_manage" | "caldav_manage" | "outlook_calendar_manage" => {
            // An invite reaches other people: the card's short name says who.
            let invited: Vec<&str> = item
                .args
                .get("attendees")
                .and_then(serde_json::Value::as_array)
                .map(|a| a.iter().filter_map(serde_json::Value::as_str).collect())
                .unwrap_or_default();
            if invited.is_empty() {
                "the calendar change".to_string()
            } else {
                format!("the invite to {}", invited.join(", "))
            }
        }
        "mail_tidy" | "mailbox_tidy" | "outlook_tidy" => "the mail tidy".to_string(),
        "generate_password" => "the password change".to_string(),
        "docs_edit" => "the doc edit".to_string(),
        "drive_share" => match item.args.get("anyone_with_link").and_then(serde_json::Value::as_bool) {
            Some(true) => "the link share".to_string(),
            _ => "the share".to_string(),
        },
        "google_tasks" => "deleting the task".to_string(),
        "pc_files" => match item.args.get("action").and_then(serde_json::Value::as_str) {
            Some("trash") => "the move to the trash".to_string(),
            _ => "the file move".to_string(),
        },
        "pc_system" => match item.args.get("action").and_then(serde_json::Value::as_str) {
            Some("kill") => "stopping the program".to_string(),
            _ => "opening it on your computer".to_string(),
        },
        "pc_backup" => match item.args.get("action").and_then(serde_json::Value::as_str) {
            Some("restore") => "the restore".to_string(),
            _ => "setting up the backup".to_string(),
        },
        "spotify" => match item.args.get("action").and_then(serde_json::Value::as_str) {
            Some("remove_from_playlist") => "taking the song out of the playlist".to_string(),
            _ => "making the playlist".to_string(),
        },
        "personal_log" => "deleting the log entry".to_string(),
        "github_comment" => {
            let repo = item.args.get("repo").and_then(serde_json::Value::as_str).unwrap_or("");
            match item.args.get("number").and_then(serde_json::Value::as_i64) {
                Some(n) if !repo.is_empty() => format!("the comment on {repo}#{n}"),
                _ => "the comment".to_string(),
            }
        }
        "add_tool_server" => "adding the app".to_string(),
        "remove_tool_server" => "removing the app".to_string(),
        "lists" => "clearing the list".to_string(),
        "send_person" => {
            if to.is_empty() {
                "the message".to_string()
            } else {
                format!("the message to {to}")
            }
        }
        "mail_send" | "mailbox_send" | "outlook_send" => {
            if to.is_empty() {
                "the email".to_string()
            } else {
                format!("the email to {to}")
            }
        }
        _ => String::new(),
    }
}

/// A tool of this program's own has a code name he has never seen; a plugin's
/// or a server's name is the only one there is for it.
pub(crate) fn own_tool(name: &str) -> bool {
    name != "shell" && !name.starts_with("mcp__") && !name.starts_with("plugin__")
}

pub(crate) fn plain_outcome(tool: &str, granted: bool) -> String {
    match (own_tool(tool), granted) {
        (true, true) => "Doing it now.".to_string(),
        (true, false) => "Okay, I left things as they were.".to_string(),
        (false, true) => format!("Running {tool}."),
        (false, false) => format!("Okay, I skipped {tool}."),
    }
}

/// What he is told once an approved action has been tried.
pub(crate) fn approved_line(tool: &str, ok: bool, result: &str, rule_line: &str) -> String {
    match (own_tool(tool), ok) {
        (true, true) => format!("Done. {result}{rule_line}"),
        (true, false) => format!("You approved it, but it failed: {result}"),
        (false, true) => format!("Approved and ran {tool}: {result}{rule_line}"),
        (false, false) => format!("Tried {tool} after approval, but it failed: {result}"),
    }
}

pub(crate) fn card_outcome(item: &PendingOwnerApproval, granted: bool) -> String {
    let thing = card_thing(item);
    match thing.as_str() {
        "the calendar change" => {
            if granted {
                "Making the calendar change.".to_string()
            } else {
                "The calendar stays as it is.".to_string()
            }
        }
        "the mail tidy" => {
            if granted {
                "Tidying your mail now.".to_string()
            } else {
                "Your mail stays as it is.".to_string()
            }
        }
        "the password change" => {
            if granted {
                "Changing it now.".to_string()
            } else {
                "The saved password stays as it is.".to_string()
            }
        }
        "the move to the trash" | "the file move" => {
            if !granted {
                "Your files stay where they are.".to_string()
            } else if thing == "the file move" {
                "Moving them now.".to_string()
            } else {
                "Moving them to the trash now; they can be brought back from there.".to_string()
            }
        }
        "the doc edit" => {
            if granted {
                "Editing the doc now.".to_string()
            } else {
                "The doc stays as it is.".to_string()
            }
        }
        "the share" | "the link share" => {
            if granted {
                "Sharing it now.".to_string()
            } else {
                "Nothing was shared.".to_string()
            }
        }
        "deleting the task" => {
            if granted {
                "Deleting the task now.".to_string()
            } else {
                "The task stays on your list.".to_string()
            }
        }
        "stopping the program" => {
            if granted {
                "Stopping it now.".to_string()
            } else {
                "It keeps running.".to_string()
            }
        }
        "opening it on your computer" => {
            if granted {
                "Opening it now.".to_string()
            } else {
                "Nothing was opened.".to_string()
            }
        }
        "setting up the backup" => {
            if granted {
                "Setting up the backup now.".to_string()
            } else {
                "No backup was set up.".to_string()
            }
        }
        "the restore" => {
            if granted {
                "Restoring it now, under a new name next to the original.".to_string()
            } else {
                "Nothing was restored.".to_string()
            }
        }
        "making the playlist" => {
            if granted {
                "Making the playlist now.".to_string()
            } else {
                "No playlist was made.".to_string()
            }
        }
        "taking the song out of the playlist" => {
            if granted {
                "Taking it out now.".to_string()
            } else {
                "The playlist stays as it is.".to_string()
            }
        }
        "deleting the log entry" => {
            if granted {
                "Deleting that entry from your log now.".to_string()
            } else {
                "The entry stays in your log.".to_string()
            }
        }
        "adding the app" => {
            if granted {
                "Adding it now.".to_string()
            } else {
                "Nothing was added.".to_string()
            }
        }
        "removing the app" => {
            if granted {
                "Removing it now.".to_string()
            } else {
                "It stays connected.".to_string()
            }
        }
        "clearing the list" => {
            let list = item.args.get("list").and_then(serde_json::Value::as_str).unwrap_or("list");
            if granted {
                format!("Clearing your {list} now.")
            } else {
                format!("Your {list} stays as it is.")
            }
        }
        "" => plain_outcome(&item.tool_name, granted),
        _ => {
            if granted {
                format!("Sending {thing}.")
            } else {
                let mut chars = thing.chars();
                let cap = match chars.next() {
                    Some(c) => format!("{}{}", c.to_uppercase(), chars.as_str()),
                    None => thing,
                };
                format!("{cap} will not be sent.")
            }
        }
    }
}

pub(crate) async fn handle_callback(shared: &Arc<AgentShared>, ev: &InboundEvent, callback_id: &str, data: &str) {
    if let Some(rest) = data.strip_prefix("dz:") {
        let mut parts = rest.split(':');
        let (Some(tok), Some(choice), None) = (parts.next(), parts.next(), parts.next()) else {
            let _ = shared.channel.answer_callback(callback_id, "Ignored.").await;
            return;
        };
        let yes = choice == "y";
        if choice != "y" && choice != "n" {
            let _ = shared.channel.answer_callback(callback_id, "Ignored.").await;
            return;
        }
        let now = shared.clock.now_unix();
        let pd_opt = shared
            .store
            .kv_get("pending_destructive")
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok());
        if let Some(pd) = pd_opt {
            let asked_at = pd.get("ts").and_then(Value::as_f64).unwrap_or(0.0);
            if delete_token(asked_at) == tok && now - asked_at <= 600.0 {
                let _ = shared.channel.answer_callback(callback_id, if yes { "Deleting" } else { "Kept" }).await;
                if let Some(mid) = ev.message_id {
                    let _ = shared
                        .channel
                        .edit_message(
                            ev.chat_id,
                            mid,
                            if yes { "You tapped Delete." } else { "You tapped Keep." },
                            true,
                        )
                        .await;
                }
                let pd_text = pd.get("text").and_then(Value::as_str).unwrap_or("");
                handle_destructive_answer(
                    shared,
                    pd_text,
                    pd.get("file").and_then(Value::as_str).unwrap_or(""),
                    yes,
                    if yes { "yes" } else { "no" },
                    ev.chat_id,
                    None,
                    ev.thread_id,
                    now,
                )
                .await;
                return;
            }
        }
        let _ = shared.channel.answer_callback(callback_id, "Not waiting").await;
        if let Some(mid) = ev.message_id {
            let _ = shared.channel.edit_message(ev.chat_id, mid, "No longer waiting for an answer.", true).await;
        }
        return;
    }
    let Some((approved, ap_id, want_always)) = parse_callback_data(data) else {
        let mut fields = Map::new();
        fields.insert("data".to_string(), json!(data));
        log_line(shared.store.data_dir(), "callback_unrecognised", shared.clock.now_unix(), fields);
        let _ = shared.channel.answer_callback(callback_id, "Ignored.").await;
        return;
    };

    // Never allow a chat button tap alone to satisfy a second-factor gate.
    if approved {
        let blocked_factor = shared
            .pending_approvals
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(ap_id)
            .map(|p| p.needs_factor)
            .unwrap_or(false);
        if blocked_factor {
            let _ = shared
                .channel
                .answer_callback(callback_id, "Use the one-time link with your authenticator code.")
                .await;
            return;
        }
    }

    let pending = shared.pending_approvals.lock().unwrap_or_else(|e| e.into_inner()).remove(ap_id);
    let Some(item) = pending else {
        let _ = shared.channel.answer_callback(callback_id, "Already handled.").await;
        return;
    };
    let now = shared.clock.now_unix();
    // A card is for now, not for whenever it is next scrolled past.
    if now - item.asked_at > card_ttl_s(shared) {
        let _ = shared.channel.answer_callback(callback_id, "Expired.").await;
        let line = expired_line(shared, item.asked_at);
        send_and_record(shared, item.chat_id, None, item.thread_id, &line, true).await;
        return;
    }
    let principal = consent::Principal::telegram_button(&ev.from_id.to_string());
    if !approved {
        let _ = shared.channel.answer_callback(callback_id, "Denied.").await;
        if item.tool_name == "shell" && !item.is_handback {
            let data_dir = shared.store.data_dir().to_string_lossy().into_owned();
            cmdrecord::record(shared.store.as_ref(), &data_dir, &item.command, "refused", "", now);
        }
        if item.gate_id.is_some() {
            let _ = consent::record_channel_decision(ap_id, false, "deny", Some(&principal), "denied in chat");
        }
        if let Some(tid) = item.task_id {
            let note = format!("Owner denied {}.", item.tool_name);
            let _ = shared.store.task_note_add(tid, &note, "handback", now);
            if item.is_handback {
                let _ = shared.store.task_set_status(tid, "done", Some("owner skipped handoff step"));
            }
        }
        let outcome = card_outcome(&item, false);
        if let Some(mid) = item.card_mid {
            let lead = if callback_id.starts_with("app-") { "Denied in the app." } else { "Denied." };
            let _ = shared.channel.edit_message(item.chat_id, mid, &format!("{lead} {outcome}"), true).await;
        }
        let mut deny_line = if card_thing(&item).is_empty() { plain_outcome(&item.tool_name, false) } else { outcome };
        if let Some(tid) = item.task_id {
            if refused_too_often(shared.store.as_ref(), tid, false)
                && stop_single_task(shared, tid, "stopped after three refusals", false).is_ok()
            {
                deny_line.push_str(
                    "\nI stopped that task after three refusals in a row. Say retry if you want me to try again.",
                );
            }
        }
        send_and_record(shared, item.chat_id, None, item.thread_id, &deny_line, true).await;
        return;
    }

    if let Some(tid) = item.task_id {
        refused_too_often(shared.store.as_ref(), tid, true);
    }
    let mut rule_line = String::new();
    if want_always {
        let can_save = !item.needs_factor
            && !item.action_key.is_empty()
            && item.risk_tier != risk::CONSENT
            && !approvals::is_destructive_op(&item.summary);
        if can_save {
            let _ = shared.store.rule_add(&item.action_key, now);
            rule_line = format!(" I'll allow {} from now on.", approvals::rule_words(&item.action_key));
        } else {
            rule_line = " (Ran once; I did not save a standing rule for that.)".to_string();
        }
    }
    if item.gate_id.is_some() {
        let _ = consent::record_channel_decision(
            ap_id,
            true,
            if want_always { "always" } else { "once" },
            Some(&principal),
            "approved in chat",
        );
    }

    let _ = shared.channel.answer_callback(callback_id, "Approved.").await;
    if let Some(mid) = item.card_mid {
        let lead = if callback_id.starts_with("app-") { "Approved in the app." } else { "Approved." };
        let _ = shared
            .channel
            .edit_message(item.chat_id, mid, &format!("{lead} {}", card_outcome(&item, true)), true)
            .await;
    }

    let msg = if item.tool_name == "shell" && !item.is_handback {
        let cmd = item.args.get("command").and_then(Value::as_str).unwrap_or(&item.command);
        let sh_cfg = shared.shell_config();
        if let Some(why) = deny::refuse_command(cmd, sh_cfg.deny_cfg.as_ref())
            .or_else(|| egress::inspect_shell("shell", &item.args, sh_cfg.deny_cfg.as_ref()))
        {
            format!("Still refused after approval: {why}")
        } else {
            let work_dir = match item.task_id {
                Some(tid) => shared.store.data_dir().join("out").join(format!("w{tid}")),
                None => shared.store.data_dir().to_path_buf(),
            };
            let _ = fs::create_dir_all(&work_dir);
            let scope = item.task_id.map(|tid| format!("task:{tid}")).unwrap_or_else(|| "front".to_string());
            let timeout_s = item.args.get("timeout_s").and_then(Value::as_u64).unwrap_or(sh_cfg.timeout_s);
            let wants_net = shellrun::wants_network(cmd);
            let confined = unconfined::will_be_confined(sh_cfg.sandbox);
            let net = wants_net && (confined || sh_cfg.network_unsandboxed.unwrap_or(false));
            let out = run_shell_raw(cmd, &work_dir, shared.store.data_dir(), &sh_cfg, &scope, net, timeout_s).await;
            cmdrecord::record(
                shared.store.as_ref(),
                &shared.store.data_dir().to_string_lossy(),
                cmd,
                if out.ok { "ran" } else { "failed" },
                "",
                now,
            );
            if let Some(tid) = item.task_id {
                let note = format!("Owner approved shell: {}", first_clause(&out.text));
                let _ = shared.store.task_note_add(tid, &note, "handback", now);
            }
            format!("Approved and ran shell:{rule_line}\n{}", out.text)
        }
    } else {
        let front_ctx =
            ToolContext::front(shared.store.data_dir().to_path_buf(), item.chat_id, ev.message_id, item.thread_id);
        let tool = shared.front_tools.lock().unwrap_or_else(|e| e.into_inner()).get(&item.tool_name);
        match tool {
            Some(t) => match checkpoints::call_tracked(t.as_ref(), item.args, &front_ctx).await {
                Ok(out) if out.ok => {
                    if let Some(tid) = item.task_id {
                        let note = format!("Owner approved {}; I did it: {}", item.tool_name, first_clause(&out.text));
                        let _ = shared.store.task_note_add(tid, &note, "handback", now);
                        let _ = shared.store.task_set_status(tid, "done", Some(&out.text));
                    }
                    approved_line(&item.tool_name, true, &out.text, &rule_line)
                }
                Ok(out) => {
                    if let Some(tid) = item.task_id {
                        let note = format!("Owner approved {}; it failed: {}", item.tool_name, first_clause(&out.text));
                        let _ = shared.store.task_note_add(tid, &note, "handback", now);
                        let _ = shared.store.task_set_status(tid, "blocked", Some(&out.text));
                    }
                    approved_line(&item.tool_name, false, &out.text, &rule_line)
                }
                Err(e) => {
                    if let Some(tid) = item.task_id {
                        let note =
                            format!("Owner approved {}; it failed: {}", item.tool_name, first_clause(&e.to_string()));
                        let _ = shared.store.task_note_add(tid, &note, "handback", now);
                        let _ = shared.store.task_set_status(tid, "blocked", Some(&e.to_string()));
                    }
                    approved_line(&item.tool_name, false, &e.to_string(), &rule_line)
                }
            },
            None => format!("No front tool named '{}'.", item.tool_name),
        }
    };
    send_and_record(shared, item.chat_id, None, item.thread_id, &msg, true).await;
}

#[cfg(test)]
mod pc_card_tests {
    use super::*;

    fn card(tool: &str, args: Value) -> PendingOwnerApproval {
        PendingOwnerApproval {
            asked_at: 0.0,
            task_id: None,
            chat_id: 1,
            thread_id: None,
            card_mid: None,
            to_target: String::new(),
            tool_name: tool.to_string(),
            args,
            summary: String::new(),
            command: String::new(),
            action_key: String::new(),
            risk_tier: "consent".to_string(),
            needs_factor: false,
            gate_id: None,
            is_handback: false,
        }
    }

    /// A tap on a backup or Spotify card says what happens, in his words.
    #[test]
    fn a_tap_on_a_backup_or_spotify_card_says_what_happens() {
        assert_eq!(tool_in_words("pc_backup"), "a backup of your files");
        assert_eq!(tool_in_words("spotify"), "a change to your Spotify playlists");
        let setup = card("pc_backup", serde_json::json!({"action": "setup"}));
        assert_eq!(card_outcome(&setup, true), "Setting up the backup now.");
        assert_eq!(card_outcome(&setup, false), "No backup was set up.");
        let restore = card("pc_backup", serde_json::json!({"action": "restore"}));
        assert!(card_outcome(&restore, true).contains("under a new name"));
        assert_eq!(card_outcome(&restore, false), "Nothing was restored.");
        let make = card("spotify", serde_json::json!({"action": "create_playlist"}));
        assert_eq!(card_outcome(&make, false), "No playlist was made.");
        let remove = card("spotify", serde_json::json!({"action": "remove_from_playlist"}));
        assert_eq!(card_outcome(&remove, true), "Taking it out now.");
    }

    /// A tap on a card about his files or a program says what happens to them.
    #[test]
    fn a_tap_on_a_computer_card_says_what_happens() {
        assert_eq!(tool_in_words("pc_files"), "a change to your files");
        assert_eq!(tool_in_words("pc_system"), "a step on your computer");
        let trash = card("pc_files", serde_json::json!({"action": "trash", "paths": ["/x/a.pdf"]}));
        assert_eq!(card_thing(&trash), "the move to the trash");
        assert!(card_outcome(&trash, true).starts_with("Moving them to the trash now"));
        assert_eq!(card_outcome(&trash, false), "Your files stay where they are.");
        let mv = card("pc_files", serde_json::json!({"action": "move"}));
        assert_eq!(card_outcome(&mv, true), "Moving them now.");
        let kill = card("pc_system", serde_json::json!({"action": "kill"}));
        assert_eq!(card_outcome(&kill, true), "Stopping it now.");
        assert_eq!(card_outcome(&kill, false), "It keeps running.");
        let open = card("pc_system", serde_json::json!({"action": "open"}));
        assert_eq!(card_outcome(&open, false), "Nothing was opened.");
    }

    /// A tap on the card that deletes a log entry says what happens to it,
    /// not that something is being sent.
    #[test]
    fn a_tap_on_a_log_delete_card_says_what_happens_to_the_entry() {
        assert_eq!(tool_in_words("personal_log"), "a log entry to delete");
        let del = card("personal_log", serde_json::json!({"action": "delete", "id": 12}));
        assert_eq!(card_thing(&del), "deleting the log entry");
        assert_eq!(card_outcome(&del, true), "Deleting that entry from your log now.");
        assert_eq!(card_outcome(&del, false), "The entry stays in your log.");
    }

    /// A tap on the card that clears a list names the list and says what
    /// happens to it, not that something is being sent.
    #[test]
    fn a_tap_on_a_list_clear_card_says_what_happens_to_the_list() {
        assert_eq!(tool_in_words("lists"), "a list to clear");
        let clear = card("lists", serde_json::json!({"action": "clear", "list": "Shopping list"}));
        assert_eq!(card_thing(&clear), "clearing the list");
        assert_eq!(card_outcome(&clear, true), "Clearing your Shopping list now.");
        assert_eq!(card_outcome(&clear, false), "Your Shopping list stays as it is.");
    }

    /// A tap on a doc edit, a Drive share or a task delete says what happens,
    /// not "Sending".
    #[test]
    fn a_tap_on_a_google_card_says_what_happens() {
        assert_eq!(tool_in_words("drive_share"), "a Drive share");
        assert_eq!(tool_in_words("docs_edit"), "a change to your Google Doc");
        let share = card("drive_share", serde_json::json!({"file_id": "f1", "email": "ravi@example.com"}));
        assert_eq!(card_thing(&share), "the share");
        assert_eq!(card_outcome(&share, true), "Sharing it now.");
        assert_eq!(card_outcome(&share, false), "Nothing was shared.");
        let link = card("drive_share", serde_json::json!({"file_id": "f1", "anyone_with_link": true}));
        assert_eq!(card_thing(&link), "the link share");
        let edit = card("docs_edit", serde_json::json!({"document_id": "d1"}));
        assert_eq!(card_outcome(&edit, false), "The doc stays as it is.");
        let del = card("google_tasks", serde_json::json!({"action": "delete"}));
        assert_eq!(card_outcome(&del, true), "Deleting the task now.");
    }

    /// "Find 30 minutes with Priya and send her an invite": the tap names
    /// everyone the invite goes to; a plain calendar change stays as it was.
    #[test]
    fn a_tap_on_an_invite_names_everyone_it_goes_to() {
        for tool in ["outlook_calendar_manage", "caldav_manage"] {
            let inv =
                card(tool, serde_json::json!({"action": "add", "attendees": ["priya@example.com", "sam@example.org"]}));
            assert_eq!(card_thing(&inv), "the invite to priya@example.com, sam@example.org", "{tool}");
            let plain = card(tool, serde_json::json!({"action": "add", "attendees": []}));
            assert_eq!(card_thing(&plain), "the calendar change", "{tool}");
        }
    }

    /// A tap on a GitHub comment, or on adding or removing an app, says what
    /// happens in his words.
    #[test]
    fn a_tap_on_a_comment_or_an_app_card_says_what_happens() {
        assert_eq!(tool_in_words("github_comment"), "a comment to post");
        assert_eq!(tool_in_words("add_tool_server"), "an app to add");
        assert_eq!(tool_in_words("remove_tool_server"), "an app to remove");
        let c = card("github_comment", serde_json::json!({"repo": "acme/widgets", "number": 7, "body": "lgtm"}));
        assert_eq!(card_thing(&c), "the comment on acme/widgets#7");
        assert_eq!(card_outcome(&c, true), "Sending the comment on acme/widgets#7.");
        assert_eq!(card_outcome(&c, false), "The comment on acme/widgets#7 will not be sent.");
        let add = card("add_tool_server", serde_json::json!({"app": "notion"}));
        assert_eq!(card_outcome(&add, true), "Adding it now.");
        assert_eq!(card_outcome(&add, false), "Nothing was added.");
        let rm = card("remove_tool_server", serde_json::json!({"server": "notion"}));
        assert_eq!(card_outcome(&rm, true), "Removing it now.");
        assert_eq!(card_outcome(&rm, false), "It stays connected.");
    }
}
