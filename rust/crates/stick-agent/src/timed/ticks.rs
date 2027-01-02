//! Timed work: held messages, reminders, schedules and the morning brief.

use super::*;

pub(crate) async fn flush_held_inner(shared: &AgentShared) -> bool {
    let now = shared.clock.now_unix();
    let hour = quiet::local_hour(&shared.timezone, Some(now)).unwrap_or(12);
    let win = quiet::window(shared.quiet_start, shared.quiet_end);
    if quiet::in_window(hour, win) {
        return false;
    }
    let today = stick_core::tz::day_in(&shared.timezone, now).unwrap_or_default();
    let no_brief = !brief::is_enabled(shared.store.as_ref(), shared.brief_enabled);
    let held: Vec<_> = shared
        .store
        .held_all()
        .unwrap_or_default()
        .into_iter()
        .filter(|h| {
            if h.kind != "capped" {
                return true;
            }
            if !no_brief {
                return false;
            }
            let h_day = stick_core::tz::day_in(&shared.timezone, h.ts).unwrap_or_default();
            h_day < today
        })
        .collect();
    if held.is_empty() {
        return false;
    }
    let body = quiet::morning_line(&held);
    let chat_id = shared.channel.owner_id().unwrap_or(0);
    if chat_id == 0 {
        return false;
    }
    let sent = send_and_record(shared, chat_id, held[0].reply_to, None, &body, true).await;
    if sent {
        let ids: Vec<i64> = held.iter().map(|h| h.id).collect();
        let _ = shared.store.held_drop(&ids);
        let at = stick_core::tz::fmt_in(&shared.timezone, now, "%H:%M").unwrap_or_default();
        let _ = shared.store.kv_set("quiet_flush", &json!({"n": held.len(), "date": today, "at": at}).to_string());
    }
    sent
}

/// Past this, a reminder or a job is late enough to say so.
pub(crate) const LATE_AFTER_S: f64 = 600.0;

/// Where a reminder set for a calendar event keeps that event's id.
pub(crate) fn event_link_key(reminder: i64) -> String {
    format!("reminder_event:{reminder}")
}

fn event_start_key(reminder: i64) -> String {
    format!("reminder_event_start:{reminder}")
}

/// How often reminders tied to calendar events look at their events.
const EVENT_RECHECK_S: f64 = 600.0;

/// The start of one calendar event as the calendar tool reads it, or
/// `Err(true)` when the event is gone or cancelled, `Err(false)` when it
/// could not be read just now.
async fn event_start(tool: &Arc<dyn Tool>, event_id: &str, data_dir: &std::path::Path) -> Result<(f64, String), bool> {
    let ctx = ToolContext::front(data_dir.to_path_buf(), 0, None, None);
    let out = match tokio::time::timeout(
        std::time::Duration::from_secs(15),
        tool.call(serde_json::json!({"event_id": event_id}), &ctx),
    )
    .await
    {
        Ok(Ok(o)) => o,
        _ => return Err(false),
    };
    if !out.ok {
        return Err(out.text.contains("HTTP 404") || out.text.contains("HTTP 410"));
    }
    let field = |name: &str| {
        out.text.lines().find_map(|l| l.trim().strip_prefix(name).map(|v| v.trim().to_string())).unwrap_or_default()
    };
    let when = field("When:");
    if when.starts_with("cancelled") {
        return Err(true);
    }
    let start = when.split(" -> ").next().unwrap_or("").trim().to_string();
    let at = if start.contains('T') { crate::tools_google::rfc3339_to_unix(&start) } else { None };
    at.map(|a| (a, field("Event:"))).ok_or(false)
}

/// Move reminders tied to a calendar event when the event moved, and say
/// so; say once if the event is gone. Runs every few minutes, and at once
/// when one of them is due.
pub(crate) async fn recheck_event_reminders(shared: &AgentShared, now: f64) {
    let store = shared.store.as_ref();
    let linked: Vec<(stick_core::ReminderRow, String)> = store
        .reminders_upcoming(100)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|r| store.kv_get(&event_link_key(r.id)).ok().flatten().map(|e| (r, e)))
        .collect();
    if linked.is_empty() {
        return;
    }
    let last: f64 = store.kv_get("event_recheck_ts").ok().flatten().and_then(|s| s.parse().ok()).unwrap_or(0.0);
    let one_due = linked.iter().any(|(r, _)| r.due <= now);
    if !one_due && now - last < EVENT_RECHECK_S {
        return;
    }
    let _ = store.kv_set("event_recheck_ts", &now.to_string());
    let tool = shared.front_tools.lock().unwrap_or_else(|e| e.into_inner()).get("calendar_list");
    let Some(tool) = tool else { return };
    for (rem, eid) in linked {
        match event_start(&tool, &eid, store.data_dir()).await {
            Ok((start, title)) => {
                let seen: Option<f64> =
                    store.kv_get(&event_start_key(rem.id)).ok().flatten().and_then(|s| s.parse().ok());
                let _ = store.kv_set(&event_start_key(rem.id), &start.to_string());
                let Some(was) = seen else { continue };
                if (start - was).abs() < 60.0 {
                    continue;
                }
                let new_due = rem.due + (start - was);
                let title = if title.is_empty() { "That event".to_string() } else { format!("\"{title}\"") };
                let at = stick_core::tz::fmt_in(&shared.timezone, start, "%a %H:%M").unwrap_or_default();
                let line = if new_due > now + 60.0 {
                    let _ = store.reminder_move(rem.id, new_due);
                    let then = stick_core::tz::fmt_in(&shared.timezone, new_due, "%a %H:%M").unwrap_or_default();
                    format!("{title} moved to {at}, so I moved your reminder \"{}\" to {then}.", rem.text)
                } else {
                    format!("{title} moved to {at}; your reminder \"{}\" comes now.", rem.text)
                };
                let _ = autonomous_say_inner(shared, &line, "reminder", rem.msg_id, None).await;
            }
            Err(true) => {
                let said = format!("reminder_event_gone:{}", rem.id);
                if store.kv_get(&said).ok().flatten().is_some() {
                    continue;
                }
                let _ = store.kv_set(&said, "1");
                let at = stick_core::tz::fmt_in(&shared.timezone, rem.due, "%a %H:%M").unwrap_or_default();
                let line = format!(
                    "The calendar event for your reminder \"{}\" is no longer on your calendar. I'll still remind you at {at} unless you tell me to drop it.",
                    rem.text
                );
                let _ = autonomous_say_inner(shared, &line, "reminder", rem.msg_id, None).await;
            }
            Err(false) => {}
        }
    }
}

pub(crate) async fn tick_reminders_inner(shared: &AgentShared) -> usize {
    recheck_event_reminders(shared, shared.clock.now_unix()).await;
    let now = shared.clock.now_unix();
    let due = shared.store.reminders_due(now).unwrap_or_default();
    let mut fired = 0usize;
    for rem in due {
        // A reminder that comes late says so, and says when it was due.
        let msg = if now - rem.due > LATE_AFTER_S {
            let due =
                stick_core::tz::fmt_in(&shared.timezone, rem.due, "%a %H:%M").unwrap_or_else(|_| "earlier".to_string());
            format!("Reminder: {} (it was due {due}; I could not send it then)", rem.text)
        } else {
            format!("Reminder: {}", rem.text)
        };
        let ok = autonomous_say_inner(shared, &msg, "reminder", rem.msg_id, None).await;
        if ok {
            let _ = shared.store.reminder_mark_fired(rem.id);
            fired += 1;
        } else {
            let _ = shared.store.reminder_attempt_failed(rem.id, now);
        }
    }
    fired
}

pub(crate) fn next_schedule_due(s: &stick_core::ScheduleRow, after: f64, tz_name: &str) -> Option<f64> {
    if s.delete_after_run {
        return None;
    }
    if let Some(ref expr) = s.cron {
        if !expr.trim().is_empty() {
            return cron::cron_next(expr, after, tz_name).ok();
        }
    }
    let every = s.every_seconds.unwrap_or(0);
    if every > 0 {
        let mut nxt = s.next_due;
        if nxt <= after {
            let step = every as f64;
            let k = ((after - nxt) / step).floor() + 1.0;
            nxt += k * step;
        }
        return Some(nxt);
    }
    None
}

/// When the memory upkeep last ran. The first time it is asked, the clock
/// starts now: reading "never" as "just now" each time meant it never ran.
pub(crate) fn upkeep_last_run(store: &dyn Store, now: f64) -> f64 {
    let kept = store.kv_get("knowledge_upkeep_ts").ok().flatten().and_then(|s| s.parse().ok());
    kept.unwrap_or_else(|| {
        let _ = store.kv_set("knowledge_upkeep_ts", &now.to_string());
        now
    })
}

pub(crate) fn budget_spent(shared: &AgentShared, now: f64) -> bool {
    stick_store::usage::over_budget(shared.store.as_ref(), &shared.timezone, now)
}

pub(crate) async fn tick_schedules_inner(shared: &AgentShared) -> usize {
    let now = shared.clock.now_unix();
    let due = shared.store.schedules_due(now).unwrap_or_default();
    let day_key = stick_core::tz::day_in(&shared.timezone, now).unwrap_or_default();
    let hour = quiet::local_hour(&shared.timezone, Some(now)).unwrap_or(12);
    let win = quiet::window(shared.quiet_start, shared.quiet_end);
    let mut handled = 0usize;

    for s in due {
        let overdue = (now - s.next_due).max(0.0);
        let when_str =
            stick_core::tz::fmt_in(&shared.timezone, s.next_due, "%H:%M").unwrap_or_else(|_| "scheduled".to_string());

        // Overlap check: skip once without flooding run history.
        let overlaps = shared.schedule_runs.lock().unwrap_or_else(|e| e.into_inner()).contains(&s.id);
        if overlaps {
            let already_logged = shared
                .store
                .schedule_runs(s.id, 1)
                .ok()
                .and_then(|v| v.first().map(|r| r.status.starts_with("skipped (previous run")))
                .unwrap_or(false);
            if !already_logged {
                let _ = shared.store.schedule_run_add(s.id, "skipped (previous run still running)", "", 0, now);
            }
            continue;
        }

        // Missed slot beyond catch-up window: advance and record honestly.
        if overdue > backonline::CATCHUP_WINDOW_S && !s.delete_after_run {
            let missed_status = format!("missed {when_str} (down)");
            let next_opt = next_schedule_due(&s, now, &shared.timezone);
            if let Some(nxt) = next_opt {
                let _ = shared.store.schedule_advance(s.id, nxt, now, &missed_status, false);
                let nxt_str = stick_core::tz::fmt_in(&shared.timezone, nxt, "%a %H:%M").unwrap_or_default();
                let count = s
                    .every_seconds
                    .filter(|&e| e > 0)
                    .map(|e| ((overdue / e as f64).floor() as usize).max(1))
                    .unwrap_or(1);
                let note = backonline::missed_line(&s.text, &when_str, &nxt_str, count);
                let _ = shared.store.schedule_run_add(s.id, &missed_status, &note, 0, now);
                if s.deliver != "silent" {
                    let _ = autonomous_say_inner(shared, &note, "task", None, None).await;
                }
            } else {
                let _ = shared.store.schedule_deactivate(s.id, &missed_status, now);
                let _ = shared.store.schedule_run_add(s.id, &missed_status, "", 0, now);
            }
            handled += 1;
            continue;
        }

        // Daily fire cap (keyed by owner's local day, not box UTC day).
        let fires_today = if s.fires_day == day_key { s.fires_today } else { 0 };
        if fires_today >= shared.daily_fire_cap as i64 {
            let status = "paused: daily fire cap";
            let already_logged = shared
                .store
                .schedule_runs(s.id, 1)
                .ok()
                .and_then(|v| v.first().map(|r| r.status == status))
                .unwrap_or(false);
            if !already_logged {
                let _ = shared.store.schedule_run_add(s.id, status, "", 0, now);
            }
            continue;
        }

        // Quiet hours hold for non-owner-timed jobs (VISION V85 / owner 12-21 rule).
        // A time he chose runs then, quiet hours or not; only one we chose waits.
        if quiet::in_window(hour, win) && s.deliver != "silent" && s.time_from != "owner" {
            if let Some((_, end_h)) = win {
                let until = format!("{end_h:02}:00");
                let note = if overdue > LATE_AFTER_S {
                    backonline::held_down_line(&s.text, &when_str, &until)
                } else {
                    backonline::held_line(&s.text, &when_str, &until)
                };
                let _ = shared.store.held_add(&note, None, "schedule", now);
                // It waits for the morning and then runs; it is not dropped.
                let zone =
                    stick_core::tz::resolve_zone(&shared.timezone).unwrap_or_else(|_| stick_core::tz::Zone::utc());
                let end_on = |ts: f64| {
                    let d = zone.local_datetime(ts);
                    zone.to_unix(d.year, d.month, d.day, u32::from(end_h), 0, 0)
                };
                let wake = Some(end_on(now)).filter(|t| *t > now).unwrap_or_else(|| end_on(now + 86_400.0));
                let _ = shared.store.schedule_advance(s.id, wake, now, "held (quiet hours)", false);
                let _ = shared.store.schedule_run_add(s.id, "held (quiet hours)", &note, 0, now);
                handled += 1;
                continue;
            }
        }

        // At the daily cap a job waits for tomorrow (V94).
        if budget_spent(shared, now) {
            let status = "paused: usage budget";
            let already_logged = shared
                .store
                .schedule_runs(s.id, 1)
                .ok()
                .and_then(|v| v.first().map(|r| r.status == status))
                .unwrap_or(false);
            if !already_logged {
                let _ = shared.store.schedule_run_add(s.id, status, "", 0, now);
            }
            continue;
        }

        if overdue > LATE_AFTER_S && s.deliver != "silent" {
            let note = backonline::late_line(&s.text, &when_str);
            let _ = autonomous_say_inner(shared, &note, "task", None, None).await;
        }

        // Mark running & advance next_due before invoking the model.
        let started_at = std::time::Instant::now();
        let run_id = shared.store.schedule_run_start(s.id, now).ok();
        let _ = shared.store.schedule_record_fire(s.id, &day_key);
        shared.schedule_runs.lock().unwrap_or_else(|e| e.into_inner()).insert(s.id);

        if s.delete_after_run {
            let _ = shared.store.schedule_deactivate(s.id, "fired", now);
        } else if let Some(nxt) = next_schedule_due(&s, now, &shared.timezone) {
            let _ = shared.store.schedule_advance(s.id, nxt, now, "running", true);
        }

        let mut sched_sys =
            "You are Stick running a scheduled check for your owner. Answer concisely with the concrete result only."
                .to_string();
        let his = recollect::rules_and_pinned(shared.store.as_ref());
        if !his.is_empty() {
            sched_sys.push_str("\n\n");
            sched_sys.push_str(&his);
        }
        let messages = vec![Message::system(sched_sys), Message::user(s.text.as_str())];
        let cap = Duration::from_secs(shared.worker_timeout_s);
        // A backup he set up runs as set, with no model: the counts are the report.
        let res = if let Some(job) = crate::tools_backup::job_of(&s.text) {
            Ok(crate::tools_backup::run_due(shared, job).await)
        } else {
            tokio::time::timeout(cap, scheduled_check(shared, messages, s.full_tools, s.deliver == "silent"))
                .await
                .unwrap_or_else(|_| Ok("The scheduled check ran out of time before it finished.".to_string()))
        };
        shared.schedule_runs.lock().unwrap_or_else(|e| e.into_inner()).remove(&s.id);

        let ms = started_at.elapsed().as_millis() as i64;
        let finish_now = shared.clock.now_unix();
        match res {
            Ok(text) => {
                let is_promise = guard::needs_bounce(&text).is_some();
                if let Some(rid) = run_id {
                    let _ = shared.store.schedule_run_finish(rid, "ok", &text, ms);
                }
                if s.deliver == "silent" {
                    // VISION V85: a silent schedule (even producing a promise) stays silent;
                    // the run history row is the record.
                    let _ = is_promise;
                } else if !text.is_empty() {
                    let _ = autonomous_say_inner(shared, &text, "task", None, None).await;
                }
            }
            Err(err) => {
                let why = user_facing_error(&err);
                if let Some(rid) = run_id {
                    let _ = shared.store.schedule_run_finish(rid, "error", &why, ms);
                }
                let _ = shared.store.incident_record(s.id, "provider_error", "error", &why, finish_now);
                let variant = format!("{err:?}");
                let variant = variant.split(|c: char| !c.is_alphanumeric()).next().unwrap_or("error");
                stick_store::rollup::note(
                    shared.store.as_ref(),
                    "provider_error",
                    None,
                    None,
                    Some(variant),
                    &shared.timezone,
                    finish_now,
                );
                // Failures are delivered even on silent schedules (matches test_cron_gate.py).
                let msg = format!("Scheduled check \"{}\" failed: {why}", s.text);
                let _ = autonomous_say_inner(shared, &msg, "failure", None, None).await;
            }
        }
        handled += 1;
    }
    handled
}

/// The steps one scheduled check may take.
pub(crate) const SCHEDULE_MAX_STEPS: usize = 6;

/// A scheduled check looks before it answers: it has the job tools (only the
/// read-only ones unless the schedule was given them all), and its answer goes
/// through the same checks as a job's (VISION V38, V39).
pub(crate) async fn scheduled_check(
    shared: &AgentShared,
    mut messages: Vec<Message>,
    full_tools: bool,
    silent: bool,
) -> Result<String, ProviderError> {
    let tools: Vec<(ToolSpec, Arc<dyn Tool>)> = {
        let reg = shared.worker_tools.lock().unwrap_or_else(|e| e.into_inner());
        reg.specs(false)
            .into_iter()
            .filter_map(|spec| {
                let tool = reg.get(&spec.name)?;
                (full_tools || tool.access_mode() == stick_core::AccessMode::ReadOnly).then_some((spec, tool))
            })
            .collect()
    };
    let deny_cfg = shared.worker_tools.lock().unwrap_or_else(|e| e.into_inner()).deny_config().cloned();
    let work_dir = shared.store.data_dir().join("out").join("scheduled");
    let _ = fs::create_dir_all(&work_dir);
    let ctx = ToolContext::worker(
        shared.store.data_dir().to_path_buf(),
        work_dir,
        0,
        None,
        shared.channel.owner_id().unwrap_or(0),
        None,
        true,
    );
    let mut seen = evidence::TurnEvidence::default();
    for m in &messages {
        seen.saw(&m.content);
    }
    let mut bounced = false;
    for step in 0..=SCHEDULE_MAX_STEPS {
        let last = step == SCHEDULE_MAX_STEPS;
        let req = ChatRequest {
            messages: messages.clone(),
            tools: if last { Vec::new() } else { tools.iter().map(|(s, _)| s.clone()).collect() },
            light: !full_tools,
            background: true,
            ..Default::default()
        };
        let resp = shared.provider.chat(&req).await?;
        if !resp.tool_calls.is_empty() && !last {
            messages.push(Message::assistant_with_tools(resp.content, resp.tool_calls.clone()));
            for call in &resp.tool_calls {
                let name = call.function.name.as_str();
                let args = parse_tool_args(&call.function.arguments);
                let refused = deny::check_call(name, &args, deny_cfg.as_ref())
                    .or_else(|| egress::inspect(name, &args, deny_cfg.as_ref()));
                let tool = tools.iter().find(|(s, _)| s.name == name).map(|(_, t)| t);
                let (out, ok) = match (refused, tool) {
                    (Some(why), _) => (format!("error: denied: {why}"), false),
                    (None, Some(t)) => match checkpoints::call_tracked(t.as_ref(), args.clone(), &ctx).await {
                        Ok(o) => (o.text, o.ok),
                        Err(e) => (format!("error: {e}"), false),
                    },
                    (None, None) => (format!("error: '{name}' is not available to a scheduled check"), false),
                };
                audit_call(shared, "schedule", name, &call.function.arguments, ok);
                seen.observe(name, &args, ok, &out);
                messages.push(Message::tool(call.id.clone(), out));
            }
            continue;
        }
        let text = resp.content.trim().to_string();
        if silent || text.is_empty() {
            return Ok(text);
        }
        if let Some(reason) = needs_bounce(&text) {
            if !bounced && !last {
                bounced = true;
                messages.push(Message::assistant(text));
                messages.push(Message::user(reason.bounce_prompt()));
                continue;
            }
            return Ok(compose_stopped_line(Some(reason), None, None));
        }
        return Ok(evidence::run_evidence_chain(&text, &seen, evidence::EvidenceWhere::Delegated));
    }
    Ok("The scheduled check ran out of steps before it finished.".to_string())
}

/// Every calendar he has connected, Google's first, then his CalDAV one,
/// then his Outlook one. All list a day in the same line format.
pub(crate) fn calendar_tools(tools: &ToolRegistry) -> Vec<std::sync::Arc<dyn stick_core::Tool>> {
    ["calendar_list", "caldav_list", "outlook_calendar"].iter().filter_map(|name| tools.get(name)).collect()
}

/// The calendar the brief reads: the first of those connected.
pub(crate) fn brief_calendar_tool(tools: &ToolRegistry) -> Option<std::sync::Arc<dyn stick_core::Tool>> {
    calendar_tools(tools).into_iter().next()
}

/// How a calendar tool is asked for one day (`YYYY-MM-DD`) in his zone.
pub(crate) fn calendar_day_args(day: &str, limit: u32) -> serde_json::Value {
    serde_json::json!({"time_min": day, "time_max": format!("{day}T23:59"), "limit": limit})
}

/// Today's events from his connected calendar, or nothing when none is
/// connected or it doesn't answer in time.
async fn todays_calendar(shared: &AgentShared, now: f64) -> Vec<String> {
    let tool = brief_calendar_tool(&shared.front_tools.lock().unwrap_or_else(|e| e.into_inner()));
    let Some(tool) = tool else { return Vec::new() };
    let today = stick_core::tz::day_in(&shared.timezone, now).unwrap_or_default();
    let ctx = ToolContext::front(shared.store.data_dir().to_path_buf(), 0, None, None);
    let args = calendar_day_args(&today, 10);
    match tokio::time::timeout(std::time::Duration::from_secs(20), tool.call(args, &ctx)).await {
        Ok(Ok(out)) if out.ok => brief::calendar_lines(&out.text, &shared.timezone),
        _ => Vec::new(),
    }
}

/// A short line for each birthday today, from whichever contacts are
/// connected; nothing when none is or they don't answer in time.
async fn todays_birthdays(shared: &AgentShared) -> Vec<String> {
    let tool = shared.front_tools.lock().unwrap_or_else(|e| e.into_inner()).get("birthdays");
    let Some(tool) = tool else { return Vec::new() };
    let ctx = ToolContext::front(shared.store.data_dir().to_path_buf(), 0, None, None);
    match tokio::time::timeout(std::time::Duration::from_secs(20), tool.call(serde_json::json!({"days": 0}), &ctx))
        .await
    {
        Ok(Ok(out)) if out.ok => brief::birthday_lines(&out.text),
        _ => Vec::new(),
    }
}

pub(crate) async fn tick_brief_inner(shared: &AgentShared) -> bool {
    let now = shared.clock.now_unix();
    if !brief::is_due(
        shared.store.as_ref(),
        shared.brief_enabled,
        shared.brief_hour,
        shared.brief_minute,
        shared.quiet_start,
        shared.quiet_end,
        &shared.timezone,
        now,
    ) {
        return false;
    }
    let approvals: Vec<(String, String)> = shared
        .pending_approvals
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .map(|(id, p)| (id.clone(), format!("approval for {}", p.tool_name)))
        .collect();
    let capped: Vec<_> =
        shared.store.held_all().unwrap_or_default().into_iter().filter(|h| h.kind == "capped").collect();
    let mut calendar = todays_calendar(shared, now).await;
    // a trip or a parcel due today, in one short line
    calendar.extend(crate::tools_itinerary::brief_line(shared, now).await);
    // a bill due today, in one short line
    calendar.extend(crate::tools_bills::brief_line(shared, now).await);
    calendar.extend(todays_birthdays(shared).await);
    // a backup that failed since yesterday, one line each; nothing when they went through
    calendar.extend(crate::tools_backup::brief_lines(shared.store.as_ref(), now));
    let text = brief::build_with(shared.store.as_ref(), &shared.timezone, &approvals, &calendar, now);
    let today = stick_core::tz::day_in(&shared.timezone, now).unwrap_or_default();
    if text.is_empty() {
        let _ = shared.store.kv_set("brief_last", &today);
        return false;
    }
    let sent = autonomous_say_inner(shared, &text, "brief", None, None).await;
    if sent {
        let _ = shared.store.kv_set("brief_last", &today);
        // Only what the brief had room to show is done with.
        let shown: Vec<i64> = capped
            .iter()
            .filter(|h| text.contains(&h.text.chars().take(brief::CAPPED_SHOWN).collect::<String>()))
            .map(|h| h.id)
            .collect();
        if !shown.is_empty() {
            let _ = shared.store.held_drop(&shown);
        }
    }
    sent
}

pub(crate) async fn say_key_out_inner(shared: &AgentShared, events: Vec<stick_core::KeyOutEvent>) -> usize {
    let mut sent_count = 0usize;
    let running_titles: Vec<String> = active_tasks(shared.store.as_ref()).into_iter().map(|t| t.title).collect();
    for ev in events {
        let reset_day = stick_core::tz::day_in(&shared.timezone, ev.until)
            .unwrap_or_else(|_| stick_core::tz::day_in("UTC", ev.until).unwrap());
        let key = format!("key_out_said:{}:{reset_day}", ev.label);
        if shared.store.kv_get(&key).ok().flatten().is_some() {
            continue;
        }
        let reset_str = stick_core::tz::fmt_in(&shared.timezone, ev.until, "%Y-%m-%d %H:%M %Z")
            .unwrap_or_else(|_| stick_core::tz::fmt_in("UTC", ev.until, "%Y-%m-%d %H:%M UTC").unwrap());
        let head = format!("The {} key hit its daily allowance and is paused until {reset_str}.", ev.label);
        let line = if running_titles.is_empty() {
            match &ev.fallback {
                Some(fb) => format!("{head} New work uses {fb} until then."),
                None => format!("{head} No fallback key is ready, so work waits until then."),
            }
        } else {
            let jobs = running_titles.iter().map(|t| format!("\"{t}\"")).collect::<Vec<_>>().join(", ");
            match &ev.fallback {
                Some(fb) => format!("{head} {jobs} now runs on {fb}."),
                None => format!("{head} {jobs} waits until then."),
            }
        };
        if autonomous_say_inner(shared, &line, "failure", None, None).await {
            let _ = shared.store.kv_set(&key, "1");
            sent_count += 1;
        }
    }
    sent_count
}

pub(crate) fn apply_verify_record(body: &str, store: &dyn Store, task_id: i64) -> String {
    static WRITTEN_CHECK: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = WRITTEN_CHECK.get_or_init(|| {
        regex::Regex::new(r"(?im)^[ \t]*checked:[ \t]*`[^`\n]*`[ \t]*(?:passed|failed)\.?[ \t]*$\n?").unwrap()
    });
    let newest_verify = store.task_events(task_id).unwrap_or_default().into_iter().rev().find(|e| e.kind == "verify");
    // A test run he can read ("cargo test passed") is worth a line; a file
    // check strung together from shell words is not, and the job's own words
    // already say what was checked. The record keeps every check either way.
    let readable = |cmd: &str| {
        let low = cmd.to_lowercase();
        cmd.chars().count() <= 60
            && !cmd.contains("&&")
            && !cmd.contains('|')
            && !cmd.contains(';')
            && ["test", "pytest", "lint", "check", "build", "clippy", "tsc", "mypy", "ruff"]
                .iter()
                .any(|w| low.contains(w))
            && !low.starts_with("test ")
    };
    if let Some(ev) = newest_verify.filter(|e| readable(&e.name)) {
        let verdict = if ev.ok { "passed" } else { "failed" };
        let line = format!("Checked: `{}` {verdict}.", ev.name);
        if re.is_match(body) {
            re.replace_all(body, "").trim().to_string() + "\n" + &line
        } else if body.trim().is_empty() {
            line
        } else {
            format!("{}\n{line}", body.trim_end())
        }
    } else if re.is_match(body) {
        // That line is the record's, not the model's (#457).
        re.replace_all(body, "").trim().to_string()
    } else {
        body.to_string()
    }
}

/// Whether a message asks for something that earlier talk may hold: a
/// question, or a request for advice, in English or Hinglish.
pub(crate) fn asks(text: &str) -> bool {
    const OPENERS: &[&str] = &[
        "what",
        "when",
        "where",
        "which",
        "who",
        "why",
        "how",
        "did",
        "do",
        "does",
        "is",
        "are",
        "was",
        "were",
        "have",
        "has",
        "can",
        "could",
        "should",
        "would",
        "will",
        "any",
        "suggest",
        "recommend",
        "tell",
        "list",
        "find",
        "give",
        "kab",
        "kya",
        "kaun",
        "kahan",
        "kitna",
        "kitne",
        "kaise",
        "kyun",
        "batao",
        "bata",
    ];
    let first =
        text.split(|c: char| !c.is_alphanumeric()).find(|w| !w.is_empty()).map(str::to_lowercase).unwrap_or_default();
    text.contains('?') || OPENERS.contains(&first.as_str())
}
