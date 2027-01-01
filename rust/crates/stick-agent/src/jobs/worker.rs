//! Background jobs: a delegated task's own loop and the wait for memory.

use super::*;

/// How long a job first waits when the model's service drops out, and the
/// longest it waits between tries.
const OUTAGE_FIRST_WAIT: f64 = 20.0;
const OUTAGE_MAX_WAIT: f64 = 300.0;

#[allow(clippy::too_many_arguments)]
/// Hold a new job while memory is tight. Says so once; false when the job was
/// stopped while it waited.
pub(crate) async fn wait_for_memory(
    shared: &AgentShared,
    task_id: i64,
    title: &str,
    interrupt: &InterruptSignal,
    start_stop_gen: u64,
) -> bool {
    let Some(mg) = shared.mem_guard.clone() else {
        return true;
    };
    let mut held = false;
    while let Err(why) = mg.allows(title) {
        if !held {
            held = true;
            let _ = shared.store.task_set_status(task_id, "waiting", Some(&why));
            let _ = autonomous_say_inner(shared, &why, "safety", None, None).await;
        }
        tokio::select! {
            _ = interrupt.notified() => {}
            _ = tokio::time::sleep(mg.recheck()) => {}
        }
        if interrupt.is_set() || shared.stop_gen.load(Ordering::SeqCst) != start_stop_gen {
            mg.note_finished(title);
            return false;
        }
    }
    if held {
        mg.note_finished(title);
        let _ = shared.store.task_set_status(task_id, "running", Some("memory is free again"));
    }
    true
}

pub(crate) async fn run_worker(
    shared: Arc<AgentShared>,
    task_id: i64,
    title: String,
    brief: String,
    origin_msg: Option<i64>,
    chat_id: i64,
    thread_id: Option<i64>,
    role_restricted: bool,
    start_stop_gen: u64,
    worker_interrupt: InterruptSignal,
    worker_soft_queue: SoftInterruptQueue,
) {
    if let Some(mid) = origin_msg {
        let _ = shared.channel.react(chat_id, mid, reacts::work(&title)).await;
    }
    let is_stopped = || worker_interrupt.is_set() || shared.stop_gen.load(Ordering::SeqCst) != start_stop_gen;

    if !wait_for_memory(&shared, task_id, &title, &worker_interrupt, start_stop_gen).await {
        remove_worker_handle(&shared, task_id);
        return;
    }

    // Wait for a worker slot; report waiting truthfully if all slots are busy.
    let _permit = match Arc::clone(&shared.worker_sem).try_acquire_owned() {
        Ok(p) => p,
        Err(_) => {
            let cause = format!("waiting for a free worker slot (max {} running)", shared.max_workers);
            let _ = shared.store.task_set_status(task_id, "waiting", Some(&cause));
            let _ = shared.store.task_note_add(task_id, &cause, "wait", shared.clock.now_unix());
            let acquired = tokio::select! {
                _ = worker_interrupt.notified() => None,
                p = Arc::clone(&shared.worker_sem).acquire_owned() => p.ok(),
            };
            let Some(p) = acquired else {
                remove_worker_handle(&shared, task_id);
                return;
            };
            if is_stopped() {
                remove_worker_handle(&shared, task_id);
                return;
            }
            let _ = shared.store.task_set_status(task_id, "running", None);
            p
        }
    };

    if is_stopped() {
        remove_worker_handle(&shared, task_id);
        return;
    }

    let _progress = ProgressLines::start(Arc::clone(&shared), task_id, origin_msg, thread_id);

    let work_dir = shared.store.data_dir().join("out").join(format!("w{task_id}"));
    let _ = fs::create_dir_all(&work_dir);

    let ctx = ToolContext::worker(
        shared.store.data_dir().to_path_buf(),
        work_dir,
        task_id,
        origin_msg,
        chat_id,
        thread_id,
        role_restricted,
    );

    let worker_specs: Vec<ToolSpec> = shared.worker_tools.lock().unwrap_or_else(|e| e.into_inner()).specs(false);

    let skill_ctx = stick_knowledge::curator::context_for(shared.store.as_ref(), &brief, 3);
    let guides = tools_skills::guides_for(shared.store.data_dir(), &format!("{title} {brief}"));
    let his = recollect::rules_and_pinned(shared.store.as_ref());
    // What every job shares comes first, this job's own parts after.
    let common = if his.is_empty() {
        format!("{WORKER_TOOL_HINTS}\n{}", voice_block(&shared))
    } else {
        format!("{WORKER_TOOL_HINTS}\n\n{his}\n{}", voice_block(&shared))
    };
    let own = format!("{guides}\n\n{skill_ctx}");
    let worker_sys = stick_knowledge::prompts::worker_system_split(&brief, &common, &own);
    let mut messages = vec![Message::system(worker_sys), Message::user(format!("Task: {title}\nBrief: {brief}"))];
    {
        let mut all = shared.task_evidence.lock().unwrap_or_else(|e| e.into_inner());
        let ev = all.entry(task_id).or_default();
        for m in &messages {
            ev.saw(&m.content);
        }
    }

    let mut repeat = RepeatGuard::new();
    let mut tools_called: Vec<String> = Vec::new();
    let mut any_tool_ok = false;
    let mut error_streak = 0usize;
    let mut last_tool_outcome: Option<(String, String)> = None;
    let mut job_steps: Vec<(String, bool)> = Vec::new();
    let mut used_need_access = false;
    let mut used_wait_note = false;
    let mut final_text: Option<String> = None;
    let mut ran_out_of_steps = false;
    let mut seen_notes: HashSet<String> = HashSet::new();

    let mut model_failed = false;
    let mut shrunk = false;
    let job_started = shared.clock.now_unix();
    let mut ran_out_of_time = false;
    // Saved before the first step, so a restart during it runs the job again
    // rather than writing it off. A resumed job keeps what it had saved.
    if checkpoint::load_checked(shared.store.as_ref(), task_id).is_err() {
        let first = checkpoint::build(task_id, &messages, 0, job_started);
        let _ = checkpoint::save(shared.store.as_ref(), &first);
    }
    let mut salvaged = 0;
    let mut cut_once = false;
    for step in 0..shared.worker_max_steps {
        if is_stopped() {
            remove_worker_handle(&shared, task_id);
            return;
        }
        if shared.clock.now_unix() - job_started >= shared.worker_timeout_s as f64 {
            ran_out_of_time = true;
            break;
        }
        // Point D: drain steering notes before the next model call.
        if drain_worker_notes(&shared.store, task_id, &worker_soft_queue, &mut seen_notes, &mut messages) {
            remove_worker_handle(&shared, task_id);
            return;
        }

        maybe_compact_messages(&shared, &mut messages, false).await;
        let mut w_resp_opt = None;
        for tok_attempt in 0..2 {
            let req = ChatRequest {
                messages: messages.clone(),
                tools: worker_specs.clone(),
                background: true,
                ..Default::default()
            };
            // A call that never comes back must not outlast the job's own cap:
            // the job then ends and says so, rather than leaving him waiting on
            // "you'll get it when it's done".
            let left = (shared.worker_timeout_s as f64 - (shared.clock.now_unix() - job_started)).max(1.0);
            let resp_res = tokio::select! {
                _ = worker_interrupt.notified() => {
                    remove_worker_handle(&shared, task_id);
                    return;
                }
                res = shared.provider.chat(&req) => Some(res),
                _ = tokio::time::sleep(std::time::Duration::from_secs_f64(left)) => None,
            };
            let Some(resp_res) = resp_res else {
                ran_out_of_time = true;
                break;
            };
            match resp_res {
                Ok(r) if r.tool_calls.is_empty() && stick_safety::tooltokens::structured(&r.content) => {
                    if tok_attempt == 0 {
                        messages.push(Message::user(TOKEN_RETRY_NOTE));
                        continue;
                    }
                    last_tool_outcome = Some(("model".to_string(), TOKEN_LEAK_LINE.to_string()));
                    model_failed = true;
                    break;
                }
                Err(ProviderError::BadResponse { ref message, .. }) if message.starts_with("tool_token_leak:") => {
                    if tok_attempt == 0 {
                        messages.push(Message::user(TOKEN_RETRY_NOTE));
                        continue;
                    }
                    last_tool_outcome = Some(("model".to_string(), TOKEN_LEAK_LINE.to_string()));
                    model_failed = true;
                    break;
                }
                other => {
                    w_resp_opt = Some(other);
                    break;
                }
            }
        }
        let Some(mut resp_res) = w_resp_opt else {
            break;
        };
        // The model's service dropped out (the network, a rate limit, every
        // provider down for now): the job waits and asks the same thing
        // again, for as long as its own time allows, instead of ending with
        // the work half done. A bad key, no credit or a retired model does
        // not clear by waiting, so those end it as before.
        let mut pause = OUTAGE_FIRST_WAIT;
        loop {
            let wait = match &resp_res {
                Err(ProviderError::AllDown { permanent: false, kind, retry_after_secs, .. })
                    if matches!(kind.as_str(), "unavailable" | "quota") =>
                {
                    if *retry_after_secs > 0.0 {
                        retry_after_secs.clamp(1.0, OUTAGE_MAX_WAIT)
                    } else {
                        pause
                    }
                }
                _ => break,
            };
            let left = shared.worker_timeout_s as f64 - (shared.clock.now_unix() - job_started);
            if left <= wait + 30.0 {
                break;
            }
            tokio::select! {
                _ = worker_interrupt.notified() => {
                    remove_worker_handle(&shared, task_id);
                    return;
                }
                _ = tokio::time::sleep(std::time::Duration::from_secs_f64(wait)) => {}
            }
            if is_stopped() {
                remove_worker_handle(&shared, task_id);
                return;
            }
            pause = (pause * 2.0).min(OUTAGE_MAX_WAIT);
            let req = ChatRequest {
                messages: messages.clone(),
                tools: worker_specs.clone(),
                background: true,
                ..Default::default()
            };
            resp_res = shared.provider.chat(&req).await;
        }
        let resp = match resp_res {
            Ok(r) => r,
            Err(ProviderError::ContextTooLong { .. }) if !shrunk => {
                shrunk = true;
                shrink_messages(&shared, &mut messages, false).await;
                continue;
            }
            Err(err) => {
                last_tool_outcome = Some(("model".to_string(), user_facing_error(&err)));
                model_failed = true;
                break;
            }
        };

        if is_stopped() {
            remove_worker_handle(&shared, task_id);
            return;
        }

        let mut resp = resp;
        salvage_call(&mut resp, &worker_specs, &mut salvaged);
        if resp.tool_calls.is_empty() && resp.truncated && !cut_once {
            cut_once = true;
            messages.push(Message::assistant(resp.content));
            messages.push(Message::user(CUT_NOTE));
            continue;
        }
        if resp.tool_calls.is_empty() {
            // Point B: fold any steering note that landed while the model ran.
            let mut steered_notes = Vec::new();
            let stop_hit =
                collect_worker_notes(&shared.store, task_id, &worker_soft_queue, &mut seen_notes, &mut steered_notes);
            if stop_hit {
                remove_worker_handle(&shared, task_id);
                return;
            }
            if !steered_notes.is_empty() {
                if !resp.content.trim().is_empty() {
                    messages.push(Message::assistant(resp.content));
                }
                for n in steered_notes {
                    messages.push(Message::user(format!("Update from the owner: {n}")));
                }
                continue;
            }
            final_text = Some(resp.content);
            break;
        }

        messages.push(Message::assistant_with_tools(resp.content, resp.tool_calls.clone()));
        let mut hit_block = false;
        let streak_before = error_streak;
        let mut round_images: Vec<String> = Vec::new();
        for (idx, call) in resp.tool_calls.iter().enumerate() {
            if is_stopped() {
                remove_worker_handle(&shared, task_id);
                return;
            }
            // Point C: skip remaining tools in batch if an urgent steer arrived.
            if idx > 0 && has_urgent_note(&worker_soft_queue) {
                for rem in &resp.tool_calls[idx..] {
                    messages.push(Message::tool(rem.id.clone(), "[Skipped: user interrupted]"));
                }
                if drain_worker_notes(&shared.store, task_id, &worker_soft_queue, &mut seen_notes, &mut messages) {
                    remove_worker_handle(&shared, task_id);
                    return;
                }
                break;
            }

            let name = call.function.name.as_str();
            let raw_args = call.function.arguments.as_str();
            match repeat.check_before_call(name, raw_args) {
                RepeatVerdict::AlreadyRan(msg) => {
                    let _ = shared.store.task_event_add(
                        task_id,
                        "repeat_warn",
                        name,
                        false,
                        Some(&msg),
                        shared.clock.now_unix(),
                    );
                    messages.push(Message::tool(call.id.clone(), msg));
                    continue;
                }
                RepeatVerdict::Block(msg) => {
                    let _ = shared.store.task_event_add(
                        task_id,
                        "repeat_block",
                        name,
                        false,
                        Some(&msg),
                        shared.clock.now_unix(),
                    );
                    messages.push(Message::tool(call.id.clone(), msg));
                    for rem in &resp.tool_calls[idx + 1..] {
                        messages.push(Message::tool(rem.id.clone(), "[Skipped: repeated call blocked]"));
                    }
                    hit_block = true;
                    break;
                }
                RepeatVerdict::Allow => {}
            }

            if !tools_called.contains(&name.to_string()) {
                tools_called.push(name.to_string());
            }
            let mut parsed_args = parse_tool_args(raw_args);
            if name == "remember" {
                tools::owner_words_decide_trust(&mut parsed_args, "", true);
            }

            let (worker_has, deny_pat, deny_cfg) = {
                let reg = shared.worker_tools.lock().unwrap_or_else(|e| e.into_inner());
                (reg.has(name), reg.deny_match(name).map(ToString::to_string), reg.deny_config().cloned())
            };
            if let Some(pat) = deny_pat {
                let err_msg = format!("error: denied: tool '{name}' is switched off by deny pattern '{pat}'");
                repeat.record_outcome(name, raw_args, false);
                let _ = shared.store.task_event_add(
                    task_id,
                    "tool",
                    name,
                    false,
                    Some(&first_clause(&err_msg)),
                    shared.clock.now_unix(),
                );
                error_streak += 1;
                last_tool_outcome = Some((name.to_string(), first_clause(&err_msg)));
                messages.push(Message::tool(call.id.clone(), err_msg));
                continue;
            }
            if let Some(why) = deny::check_call(name, &parsed_args, deny_cfg.as_ref())
                .or_else(|| egress::inspect(name, &parsed_args, deny_cfg.as_ref()))
            {
                let err_msg = format!("error: denied: {why}");
                repeat.record_outcome(name, raw_args, false);
                let _ = shared.store.task_event_add(
                    task_id,
                    "tool",
                    name,
                    false,
                    Some(&first_clause(&err_msg)),
                    shared.clock.now_unix(),
                );
                error_streak += 1;
                last_tool_outcome = Some((name.to_string(), first_clause(&err_msg)));
                messages.push(Message::tool(call.id.clone(), err_msg));
                continue;
            }

            // Role handoff (VISION V28): restricted worker or front-only tool
            // hands off to the front role rather than failing or escalating.
            let front_has = shared.front_tools.lock().unwrap_or_else(|e| e.into_inner()).has(name);
            if (!worker_has && front_has) || (ctx.role_restricted && name == "browser_open") {
                let needs_owner = ctx.role_restricted && name == "browser_open";
                shared.handbacks.lock().unwrap_or_else(|e| e.into_inner()).entry(task_id).or_default().push(
                    tools::PendingHandback {
                        task_id,
                        tool_name: name.to_string(),
                        args: parsed_args,
                        reason: "outside worker role".to_string(),
                        needs_owner,
                    },
                );
                let handed = format!(
                    "Handed {name} off to the {} role. Finish your part and report.",
                    if needs_owner { "owner" } else { "front" }
                );
                repeat.record_outcome(name, raw_args, true);
                any_tool_ok = true;
                error_streak = 0;
                last_tool_outcome = Some((name.to_string(), first_clause(&handed)));
                messages.push(Message::tool(call.id.clone(), handed));
                continue;
            }

            let tool = shared.worker_tools.lock().unwrap_or_else(|e| e.into_inner()).get(name);
            let res = if let Some(t) = tool {
                checkpoints::call_tracked(t.as_ref(), parsed_args.clone(), &ctx).await
            } else {
                Err(stick_core::ToolError::Failed(format!("unknown tool '{name}'")))
            };

            let (out_text, ok) = match res {
                Ok(out) => {
                    round_images.extend(out.images);
                    (out.text, out.ok)
                }
                Err(e) => (format!("error: {e}"), false),
            };
            let audit_ok = ok && !out_text.trim().to_ascii_lowercase().starts_with("not saved");
            // The action log: what this job did, one row per call.
            audit_result(&shared, &format!("worker#{task_id}"), name, raw_args, audit_ok, &out_text);
            job_steps.push((name.to_string(), ok));
            shared.task_evidence.lock().unwrap_or_else(|e| e.into_inner()).entry(task_id).or_default().observe(
                name,
                &parsed_args,
                ok,
                &out_text,
            );
            repeat.record_outcome(name, raw_args, ok);
            let _ = shared.store.task_event_add(
                task_id,
                "tool",
                name,
                ok,
                Some(&first_clause(&out_text)),
                shared.clock.now_unix(),
            );
            if ok {
                any_tool_ok = true;
                error_streak = 0;
                if name == "need_access" {
                    used_need_access = true;
                }
                if name == "wait_note" {
                    used_wait_note = true;
                }
            } else {
                error_streak += 1;
            }
            last_tool_outcome = Some((name.to_string(), first_clause(&out_text)));
            messages.push(Message::tool(call.id.clone(), out_text));
        }

        show_screens(&mut messages, std::mem::take(&mut round_images));
        // a round of calls that all failed counts once, however many ran
        // side by side: five searches refused together are one bad step
        if error_streak > streak_before {
            error_streak = streak_before + 1;
        }
        if hit_block || error_streak >= MAX_ERROR_STREAK {
            break;
        }
        // VISION V63: save a structured, inflight-checked checkpoint after each step.
        let ckpt = checkpoint::build(task_id, &messages, step + 1, shared.clock.now_unix());
        let _ = checkpoint::save(shared.store.as_ref(), &ckpt);
        if step + 1 == shared.worker_max_steps {
            ran_out_of_steps = true;
        }
    }

    if is_stopped() {
        remove_worker_handle(&shared, task_id);
        return;
    }

    let produced: Vec<String> = ctx
        .produced_files
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter(|s| !s.starts_with("__delegated__:"))
        .cloned()
        .collect();

    let mut used_closing_turn = false;
    let mut raw_body = if let Some(text) = final_text {
        text
    } else {
        used_closing_turn = true;
        let prompt = if ran_out_of_time {
            "No more tool calls: this job has used all the time it is allowed. Write your final report with whatever you produced so far and say what is missing."
        } else if model_failed {
            "The last model call failed. Write your final report with whatever you produced so far, and say that the model could not be reached and what is missing."
        } else if repeat.repeat_broken {
            "No more tool calls. You kept repeating the same call. Write your final report with whatever you produced so far and state what kept repeating and what is missing."
        } else if error_streak >= MAX_ERROR_STREAK {
            "No more tool calls. Tool calls kept failing. Write your final report with whatever you produced so far and state the last error and what is missing."
        } else {
            "You ran out of steps. Do not call any more tools. Write your final report now with whatever you produced so far, and state clearly what is still missing."
        };
        messages.push(Message::user(prompt));
        let close_req =
            ChatRequest { messages: messages.clone(), tools: Vec::new(), background: true, ..Default::default() };
        let closed = tokio::select! {
            _ = worker_interrupt.notified() => {
                remove_worker_handle(&shared, task_id);
                return;
            }
            res = shared.provider.chat(&close_req) => res.ok().map(|r| r.content).unwrap_or_default(),
            // The closing word gets a short time of its own; past that the
            // report is written from what is known.
            _ = tokio::time::sleep(std::time::Duration::from_secs(shared.worker_timeout_s.min(120))) => String::new(),
        };
        if !closed.trim().is_empty() && needs_bounce(&closed).is_none() {
            closed
        } else {
            synthesize_worker_report(
                &title,
                &produced,
                &tools_called,
                any_tool_ok,
                last_tool_outcome.as_ref(),
                repeat.repeat_broken,
                repeat.last_repeated_tool.as_deref(),
                ran_out_of_steps,
                error_streak >= MAX_ERROR_STREAK,
            )
        }
    };

    if is_stopped() {
        remove_worker_handle(&shared, task_id);
        return;
    }

    // Parse optional STATUS line before running handbacks and bounce checks.
    let (tag, stripped_body) = strip_status_line(&raw_body);
    raw_body = stripped_body;
    let tool_names: Vec<String> = {
        let reg = shared.worker_tools.lock().unwrap_or_else(|e| e.into_inner());
        reg.specs(false).into_iter().map(|s| s.name).collect()
    };
    raw_body = guard::strip_tool_echo(&raw_body, &tool_names);

    // Run queued role handbacks (VISION V28).
    let (handback_notes, waiting_on_owner) = run_handbacks(&shared, task_id, &title, chat_id, thread_id).await;
    if !handback_notes.is_empty() {
        if raw_body.trim().is_empty() {
            raw_body = handback_notes.join(" ");
        } else {
            raw_body = format!("{raw_body}\n{}", handback_notes.join(" "));
        }
    }

    // Clarifying questions are real answers and delivered verbatim (VISION V15, V86).
    let (final_status, result_kind, mut final_body) = if is_clarifying_question(&raw_body) {
        ("done", "question", raw_body)
    } else {
        let mut status = match tag {
            Some(t) => t.as_str(),
            None if waiting_on_owner => "waiting",
            None if used_need_access => "blocked",
            None if used_wait_note => "waiting",
            None if repeat.repeat_broken && produced.is_empty() => "blocked",
            None if model_failed && produced.is_empty() => "failed",
            None if model_failed || ran_out_of_steps => "partial",
            None if error_streak >= MAX_ERROR_STREAK && produced.is_empty() => "failed",
            None => "done",
        };
        if used_need_access {
            status = "blocked";
        } else if status == "blocked" && tag.is_some() && !waiting_on_owner {
            // Blocked means waiting for an access he can grant. A job that says
            // blocked but asked for none (a page that refused it) has failed,
            // and must not sit on his list as open (seen in a sandbox run).
            status = "failed";
        }
        let body = if !used_closing_turn && !matches!(status, "blocked" | "waiting" | "stuck") {
            if let Some(reason) = needs_bounce(&raw_body) {
                let _ = shared.store.kv_set(&format!("empty_bounce:{task_id}"), "1");
                messages.push(Message::assistant(raw_body));
                messages.push(Message::user(reason.bounce_prompt()));
                let bounce_req = ChatRequest { messages, tools: Vec::new(), background: true, ..Default::default() };
                let second = tokio::time::timeout(
                    std::time::Duration::from_secs(shared.worker_timeout_s.min(120)),
                    shared.provider.chat(&bounce_req),
                )
                .await
                .ok()
                .and_then(Result::ok)
                .map(|r| strip_status_line(&r.content).1)
                .unwrap_or_default();
                if needs_bounce(&second).is_none() {
                    second
                } else {
                    compose_stopped_line(Some(reason), last_tool_outcome.as_ref(), None)
                }
            } else {
                raw_body
            }
        } else {
            raw_body
        };
        (status, "result", body)
    };

    if is_stopped() {
        remove_worker_handle(&shared, task_id);
        return;
    }

    // Refuse to overwrite an owner-stopped/parked task.
    if let Ok(Some(cur)) = shared.store.task_get(task_id) {
        if matches!(cur.status.as_str(), "cancelled" | "parked") {
            remove_worker_handle(&shared, task_id);
            return;
        }
    }

    // Also after a second try: it wrote the same `file_done: monthly-costs.xlsx`.
    final_body = guard::strip_tool_echo(&final_body, &tool_names);
    if final_body.trim().is_empty() {
        final_body = compose_stopped_line(None, last_tool_outcome.as_ref(), None);
    }
    // A file it made goes out with the result, so a result that says it
    // could not finish is wrong: on the free model the Word document was sent
    // under "I couldn't finish that: a step failed and I ran out of tries".
    let stopped = ["I couldn't finish that", "I couldn't give you a proper answer", "I stopped without an answer"];
    if !produced.is_empty() && stopped.iter().any(|s| final_body.starts_with(s)) {
        let names: Vec<String> = produced
            .iter()
            .filter_map(|p| std::path::Path::new(p).file_name().map(|n| n.to_string_lossy().into_owned()))
            .collect();
        final_body =
            format!("Here it is: {}. I stopped there, so check that it covers everything you asked.", names.join(", "));
    }

    // Kept and sent as it will be read: no secret in either (VISION V71, V80).
    let final_body = safe_redact::redact(&final_body).to_string();
    let files_json = serde_json::to_string(&produced).unwrap_or_else(|_| "[]".to_string());
    let now = shared.clock.now_unix();
    let _ = shared.store.task_finish(task_id, final_status, &final_body, &files_json, result_kind, now);
    if final_status == "done" {
        if let Ok(Some(task)) = shared.store.task_get(task_id) {
            tools_skills::draft_from_job(shared.store.data_dir(), &task.title, &job_steps);
        }
    }

    deliver_task_result(&shared, task_id).await;
    remove_worker_handle(&shared, task_id);
}
