//! What a finished job sends him: its report, its files, and the plain line when it stops.

use super::*;

/// Automatic one-per-job delivery (VISION V15, V22, V23, V67).
pub(crate) async fn deliver_task_result(shared: &AgentShared, task_id: i64) {
    {
        let mut set = shared.delivering.lock().unwrap_or_else(|e| e.into_inner());
        if !set.insert(task_id) {
            return;
        }
    }

    let task = shared.store.task_get(task_id).ok().flatten();
    let Some(task) = task else {
        shared.delivering.lock().unwrap_or_else(|e| e.into_inner()).remove(&task_id);
        return;
    };
    if task.delivered || matches!(task.status.as_str(), "cancelled" | "parked" | "running") {
        shared.delivering.lock().unwrap_or_else(|e| e.into_inner()).remove(&task_id);
        return;
    }

    let (chat_id, thread_id) = shared
        .task_chats
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&task_id)
        .copied()
        .or_else(|| shared.channel.owner_id().map(|id| (id, None)))
        .unwrap_or((0, None));

    let raw_text = task.result.as_deref().unwrap_or("").trim();
    let store_ref = Arc::clone(&shared.store);
    let body = if task.result_kind == "question" {
        // Clarifying question delivered verbatim without rewriting or suffixes (VISION V15).
        raw_text.replace(guard::ASK_MARKER, "").trim().to_string()
    } else {
        let cleaned =
            clean_visible(raw_text, shared.store.data_dir(), &|n| store_ref.task_get(n).ok().flatten().is_some());
        let cleaned = stick_knowledge::style::drop_narration(&delivery::hide_job_folders(&cleaned));
        let seen = shared.task_evidence.lock().unwrap_or_else(|e| e.into_inner()).remove(&task_id);
        // After a restart there is nothing to judge links against.
        let watched = seen.is_some();
        let mut del_ev = seen.unwrap_or_else(|| {
            let mut ev = evidence::TurnEvidence::default();
            ev.saw(&cleaned);
            ev
        });
        del_ev.running_titles = active_tasks(shared.store.as_ref()).into_iter().map(|t| t.title).collect();
        // VISION V39, V45: run the exact same evidence chain on delegated answers.
        let checked = evidence::run_evidence_chain(&cleaned, &del_ev, evidence::EvidenceWhere::Delegated);
        // Nor, then, anything to judge "I saved it" or "I sent it" against.
        let checked = if watched {
            recall_sends(shared, &mut del_ev);
            evidence::verify_file_and_channel_claims(&checked, &del_ev)
        } else {
            checked
        };
        apply_verify_record(&checked, shared.store.as_ref(), task_id)
    };

    if !body.is_empty() && chat_id != 0 {
        let mut out = OutboundMessage::plain(chat_id, &body, task.origin_msg);
        out.thread_id = thread_id;
        if let Ok(receipt) = shared.channel.send(&out).await {
            if let (Some(mid), true) = (receipt.message_id, task.result_kind == "question") {
                asked::note(shared.store.as_ref(), chat_id, mid, task_id, shared.clock.now_unix());
            }
            if receipt.message_id.is_some() || receipt.ambiguous {
                let _ = shared.store.task_mark_delivered(task_id);
                if receipt.message_id.is_some() {
                    let _ = shared.store.add_message(CHAT_SESSION, "assistant", &body, None, shared.clock.now_unix());
                }
            }
        }
    }

    // Files and the mark on his message follow the report, never lead it: an
    // unsent report is retried later, and takes them with it.
    let reported = body.is_empty() || shared.store.task_get(task_id).ok().flatten().is_some_and(|t| t.delivered);
    let names: Vec<String> = serde_json::from_str(&task.files).unwrap_or_default();
    if reported && chat_id != 0 {
        if let (Some(mid), false) = (task.origin_msg, task.result_kind == "question") {
            let emoji = if task.status == "failed" {
                reacts::FAILED
            } else if names.is_empty() {
                reacts::DONE
            } else {
                reacts::DONE_BIG
            };
            let _ = shared.channel.react(chat_id, mid, emoji).await;
        }
        if body.is_empty() {
            let _ = shared.store.task_mark_delivered(task_id);
        }
        let folder = shared.store.data_dir().join("out").join(format!("w{task_id}"));
        send_produced(shared, &folder, &names, chat_id, task.origin_msg, thread_id, Some(task_id)).await;
    }

    shared.delivering.lock().unwrap_or_else(|e| e.into_inner()).remove(&task_id);
}

pub(crate) fn remove_worker_handle(shared: &AgentShared, task_id: i64) {
    shared.workers.lock().unwrap_or_else(|e| e.into_inner()).remove(&task_id);
}

pub(crate) fn has_urgent_note(queue: &SoftInterruptQueue) -> bool {
    queue.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|m| m.urgent || m.source == SoftInterruptSource::Stop)
}

pub(crate) fn collect_worker_notes(
    store: &Arc<dyn Store>,
    task_id: i64,
    queue: &SoftInterruptQueue,
    seen: &mut HashSet<String>,
    out: &mut Vec<String>,
) -> bool {
    let mut stop_hit = false;
    let drained: Vec<SoftInterruptMessage> = {
        let mut g = queue.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *g)
    };
    for m in drained {
        if m.source == SoftInterruptSource::Stop {
            stop_hit = true;
            continue;
        }
        let t = m.content.trim().to_string();
        if !t.is_empty() && seen.insert(t.clone()) {
            out.push(t);
        }
    }
    if let Ok(db_notes) = store.task_notes_take(task_id) {
        for n in db_notes {
            let t = n.text.trim().to_string();
            if !t.is_empty() && seen.insert(t.clone()) {
                out.push(t);
            }
        }
    }
    stop_hit
}

pub(crate) fn drain_worker_notes(
    store: &Arc<dyn Store>,
    task_id: i64,
    queue: &SoftInterruptQueue,
    seen: &mut HashSet<String>,
    messages: &mut Vec<Message>,
) -> bool {
    let mut notes = Vec::new();
    let stop_hit = collect_worker_notes(store, task_id, queue, seen, &mut notes);
    for n in notes {
        messages.push(Message::user(format!("Update from the owner: {n}")));
    }
    stop_hit
}

pub(crate) fn parse_tool_args(raw: &str) -> Value {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return json!({});
    }
    serde_json::from_str::<Value>(trimmed).unwrap_or_else(|_| json!({}))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn synthesize_worker_report(
    title: &str,
    produced: &[String],
    tools_called: &[String],
    any_tool_ok: bool,
    last_outcome: Option<&(String, String)>,
    repeat_broken: bool,
    repeated_tool: Option<&str>,
    ran_out_of_steps: bool,
    error_streak: bool,
) -> String {
    let mut parts = Vec::new();
    if repeat_broken {
        let name = repeated_tool.unwrap_or("the same tool");
        parts.push(format!("{title} stopped because it kept repeating {name}."));
    } else if error_streak {
        parts.push(format!("{title} stopped because tool calls kept failing."));
    } else if ran_out_of_steps {
        parts.push(format!("{title} ran out of steps before finishing."));
    } else {
        parts.push(format!("{title} stopped without a final answer."));
    }
    if !produced.is_empty() {
        parts.push(format!("Produced: {}.", produced.join(", ")));
    } else if !tools_called.is_empty() {
        let verb = if any_tool_ok { "Ran" } else { "Tried" };
        parts.push(format!("{verb}: {}.", tools_called.join(", ")));
    }
    if let Some((name, out)) = last_outcome {
        let cleaned = out.trim_end_matches('.');
        parts.push(format!("Last step ({name}): {cleaned}."));
    }
    parts.push("Missing: the remaining steps to complete the task.".to_string());
    parts.join(" ")
}

/// The first clause of a reason, only when it reads as plain words: nothing
/// with an underscore, a brace or an "error:" prefix gets through.
pub(crate) fn plain_reason(out: &str) -> String {
    let first = out.trim().trim_start_matches("error:").trim();
    let first = first.split(['\n', ';']).next().unwrap_or("").trim();
    let looks_internal = first.contains('_')
        || first.contains('{')
        || first.contains('(')
        || first.contains("://")
        || first.starts_with('-');
    if first.is_empty() || looks_internal || first.chars().count() > 140 {
        return String::new();
    }
    format!("{}.", first.trim_end_matches('.'))
}

pub(crate) fn compose_stopped_line(
    reason: Option<guard::BounceReason>,
    last_outcome: Option<&(String, String)>,
    provider_err: Option<&str>,
) -> String {
    // He reads this line: no tool names, no raw tool output (a free model run
    // showed him "last step (tool_search): - expense_total (a background job
    // has it: delegate_task) ...").
    if let Some(err) = provider_err {
        return format!("I couldn't finish that: {}", plain_reason(err));
    }
    if let Some((_name, out)) = last_outcome {
        let why = plain_reason(out);
        return if why.is_empty() {
            "I couldn't finish that: a step failed and I ran out of tries. Ask me again, maybe in other words."
                .to_string()
        } else {
            format!("I couldn't finish that. The last step said: {why} Ask me again, maybe in other words.")
        };
    }
    match reason {
        Some(r) => format!("I couldn't give you a proper answer that time ({}). Ask me again.", r.plain()),
        None => "I stopped without an answer. Ask me again.".to_string(),
    }
}

/// Send the files a turn or job made. Only what really sits inside its folder
/// goes out, and a failure is said rather than swallowed (VISION V62).
pub(crate) async fn send_produced(
    shared: &AgentShared,
    folder: &std::path::Path,
    names: &[String],
    chat_id: i64,
    reply_to: Option<i64>,
    thread_id: Option<i64>,
    task_id: Option<i64>,
) {
    const MAX_SEND: u64 = 50 * 1024 * 1024;
    const MAX_PHOTO: u64 = 10 * 1024 * 1024;
    let Ok(root) = folder.canonicalize() else {
        return;
    };
    let title = task_id.and_then(|id| shared.store.task_get(id).ok().flatten()).map(|t| t.title);
    let mut photos: Vec<(String, std::path::PathBuf)> = Vec::new();
    let mut singles: Vec<(String, Result<std::path::PathBuf, String>)> = Vec::new();
    for (lat, lon, title, address) in crate::tools::places_in(names) {
        let _ = shared.channel.send_place(chat_id, lat, lon, &title, &address, reply_to, thread_id).await;
    }
    for name in names.iter().filter(|n| !n.starts_with("__delegated__:") && !n.starts_with(crate::tools::PLACE_PREFIX))
    {
        let mut size = 0;
        let checked = match root.join(name).canonicalize() {
            Ok(path) if path.starts_with(&root) => match std::fs::metadata(&path) {
                Ok(m) if !m.is_file() => Err("it is not a file".to_string()),
                Ok(m) if m.len() == 0 => Err("it is empty".to_string()),
                // A link where the app is served from a public address.
                Ok(m) if m.len() > MAX_SEND => {
                    let link = shared.app_sink.as_ref().and_then(|_| {
                        let now = shared.clock.now_unix();
                        stick_integrations::filelinks::url(
                            shared.store.as_ref(),
                            &shared.public_base_url,
                            &path,
                            name,
                            now,
                        )
                    });
                    Err(match link {
                        Some(link) => format!(
                            "it is over Telegram's 50 MB limit, so open it here within the hour: {link} - that link is for this file only"
                        ),
                        None => "it is over Telegram's 50 MB limit".to_string(),
                    })
                }
                Ok(m) => {
                    size = m.len();
                    Ok(path)
                }
                Err(e) => Err(e.to_string()),
            },
            Ok(_) => Err("it points outside its folder".to_string()),
            Err(_) => Err("it is no longer on disk".to_string()),
        };
        // A scratch name is replaced by the job's title (VISION V59).
        let checked = checked.map(|path| match &title {
            Some(title) => delivery::renamed_for_sending(&path, &root, title),
            None => path,
        });
        let photo = matches!(
            checked.as_ref().ok().and_then(|p| p.extension()).and_then(|e| e.to_str()),
            Some("jpg" | "jpeg" | "png" | "webp")
        );
        match checked {
            Ok(path) if photo && size <= MAX_PHOTO => photos.push((name.clone(), path)),
            other => singles.push((name.clone(), other)),
        }
    }
    let log = |name: &str, path: &std::path::Path, kind: &str, sent| {
        delivery::finalize_file_delivery(
            shared.store.as_ref(),
            kind,
            name,
            path,
            sent,
            task_id,
            shared.clock.now_unix(),
        )
    };
    // Several pictures are one album (VISION V60); a lone one is a document,
    // which keeps it at full quality.
    if photos.len() == 1 {
        singles.extend(photos.drain(..).map(|(n, p)| (n, Ok(p))));
    }
    for batch in photos.chunks(10) {
        let paths: Vec<std::path::PathBuf> = batch.iter().map(|(_, p)| p.clone()).collect();
        let sent = if paths.len() == 1 {
            shared.channel.send_file(chat_id, &paths[0], reply_to, thread_id).await
        } else {
            shared.channel.send_album(chat_id, &paths, reply_to, thread_id).await
        };
        let sent = sent.map(|r| r.message_id.map(|m| m.to_string())).map_err(|e| e.to_string());
        let mut failed = None;
        for (name, path) in batch {
            if let Err(line) = log(name, path, "photo", sent.clone()) {
                failed = Some(line);
            }
        }
        if let Some(line) = failed {
            send_and_record(shared, chat_id, reply_to, thread_id, &format!("{line}."), true).await;
        }
    }
    for (name, checked) in singles {
        let (path, sent) = match checked {
            Ok(path) => {
                let sent = match shared.channel.send_file(chat_id, &path, reply_to, thread_id).await {
                    Ok(r) => Ok(r.message_id.map(|m| m.to_string())),
                    Err(e) => Err(e.to_string()),
                };
                (path, sent)
            }
            Err(why) => (root.join(&name), Err(why)),
        };
        if let Err(line) = log(&name, &path, "document", sent) {
            send_and_record(shared, chat_id, reply_to, thread_id, &format!("{line}."), true).await;
        }
    }
}

/// A job that stopped to ask him something, so his answer can carry it on
/// rather than start over.
pub(crate) mod asked {
    use stick_core::Store;

    /// How long a job's question waits for his answer.
    pub(crate) const WAIT_S: f64 = 24.0 * 3600.0;

    fn last_key(chat: i64) -> String {
        format!("job_asked_last:{chat}")
    }

    fn msg_key(chat: i64, mid: i64) -> String {
        format!("job_asked_msg:{chat}:{mid}")
    }

    pub(crate) fn note(store: &dyn Store, chat: i64, mid: i64, task: i64, now: f64) {
        let _ = store.kv_set(&msg_key(chat, mid), &task.to_string());
        let _ = store.kv_set(&last_key(chat), &format!("{task} {now}"));
    }

    /// The job whose question this message replies to, if it still waits.
    pub(crate) fn replied_to(store: &dyn Store, chat: i64, reply_to: Option<i64>) -> Option<i64> {
        let id: i64 = store.kv_get(&msg_key(chat, reply_to?)).ok().flatten()?.trim().parse().ok()?;
        waiting(store, id).then_some(id)
    }

    /// The job that asked him something last in this chat, if it still waits.
    pub(crate) fn latest(store: &dyn Store, chat: i64, now: f64) -> Option<i64> {
        let raw = store.kv_get(&last_key(chat)).ok().flatten()?;
        let (id, at) = raw.split_once(' ')?;
        let (id, at): (i64, f64) = (id.parse().ok()?, at.parse().ok()?);
        (now - at <= WAIT_S && waiting(store, id)).then_some(id)
    }

    /// Whether a job ended on a question and has not been carried on since.
    pub(crate) fn waiting(store: &dyn Store, id: i64) -> bool {
        store.task_get(id).ok().flatten().is_some_and(|t| t.result_kind == "question" && t.status == "done")
    }

    /// What a job carried on with his answer is told.
    pub(crate) fn brief_note(question: &str, answer: &str) -> String {
        let q: String = question.trim().chars().take(600).collect();
        let a: String = answer.trim().chars().take(600).collect();
        format!(
            "\n\nYou stopped to ask him: \"{q}\"\nHe answered: \"{a}\"\nCarry on from there with what you already have in your folder; don't ask the same thing again."
        )
    }
}
