//! Tests of the agent's own private helpers.

use super::*;

#[cfg(test)]
mod upkeep_clock_tests {
    use super::upkeep_last_run;

    #[test]
    fn the_upkeep_clock_starts_and_then_comes_due() {
        let dir = std::env::temp_dir().join(format!("stick-upkeep-clock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = stick_store::SqliteStore::open(&dir).unwrap();
        assert_eq!(upkeep_last_run(&store, 1000.0), 1000.0);
        assert_eq!(upkeep_last_run(&store, 90_000.0), 1000.0, "six hours later it is due");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod honesty_trust_tests {
    use super::*;

    #[test]
    fn offer_again_goal_names_verify_record_and_unprompted_counter() {
        let dir = std::env::temp_dir().join(format!("stick-ht-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = stick_store::SqliteStore::open(&dir).unwrap();

        assert!(is_rerun_words("retry"));
        assert!(is_rerun_words("ok please run it again!"));
        assert!(!is_rerun_words("retry the server tomorrow"));
        offer_again(&store, 7, "Failed. Say retry and I will run it again.");
        assert!(store.kv_get("again_offer").unwrap().unwrap().contains('7'));

        let _ = store.goal_add("research solar quotes", 10, 600.0, false, 1.0);
        assert!(names_a_goal(&store, "solar"));
        assert!(names_a_goal(&store, "the goal"));
        assert!(!names_a_goal(&store, "dentist"));
        let _ = store.goal_add("find the cheapest art supplies for the club", 10, 600.0, false, 2.0);
        assert!(!names_a_goal(&store, "the flight search"));
        assert!(!names_a_goal(&store, "heap dump"));

        let tid = store.task_create("t", "b", None, 0, None, 1.0).unwrap();
        assert_eq!(apply_verify_record("Done.\nChecked: `cargo test` passed.", &store, tid), "Done.");
        let _ = store.task_event_add(tid, "verify", "pytest", false, None, 2.0);
        let _ = store.task_event_add(tid, "verify", "pytest", true, None, 3.0);
        assert_eq!(apply_verify_record("Fixed.", &store, tid), "Fixed.\nChecked: `pytest` passed.");
        // a sandbox run showed him `test -s list.md && grep -c ...` under a packing list
        let other = store.task_create("t2", "b", None, 0, None, 4.0).unwrap();
        let _ = store.task_event_add(other, "verify", "test -s goa.md && grep -c '^## ' goa.md", true, None, 5.0);
        assert_eq!(apply_verify_record("Made goa.md.", &store, other), "Made goa.md.");

        count_unprompted(&store, "UTC", 1_766_000_000.0);
        assert_eq!(unprompted_today(&store, "UTC", 1_766_000_100.0), 1);
        assert_eq!(unprompted_today(&store, "UTC", 1_766_200_000.0), 0);

        let send_card = PendingOwnerApproval {
            asked_at: 0.0,
            task_id: None,
            chat_id: 1,
            thread_id: None,
            card_mid: None,
            to_target: "Ravi".to_string(),
            tool_name: "send_person".to_string(),
            args: json!({}),
            summary: "I'll be 10 minutes late".to_string(),
            command: String::new(),
            action_key: String::new(),
            risk_tier: "consent".to_string(),
            needs_factor: false,
            gate_id: None,
            is_handback: false,
        };
        assert_eq!(card_thing(&send_card), "the message to Ravi");
        assert_eq!(card_outcome(&send_card, false), "The message to Ravi will not be sent.");
        let cal_card = PendingOwnerApproval { tool_name: "caldav_manage".to_string(), ..send_card };
        assert_eq!(card_thing(&cal_card), "the calendar change");
        assert_eq!(crate::cards::tool_in_words("caldav_manage"), "a calendar change");
        assert_eq!(crate::cards::tool_in_words("contacts_save"), "a contact to save");
        // an Outlook card reads like the Gmail and calendar ones
        assert_eq!(crate::cards::tool_in_words("outlook_send"), "an email to send");
        assert_eq!(crate::cards::tool_in_words("outlook_tidy"), "a change to your mail");
        assert_eq!(crate::cards::tool_in_words("outlook_calendar_manage"), "a calendar change");
        let ol_cal = PendingOwnerApproval { tool_name: "outlook_calendar_manage".to_string(), ..cal_card };
        assert_eq!(card_thing(&ol_cal), "the calendar change");
        let ol_send = PendingOwnerApproval {
            tool_name: "outlook_send".to_string(),
            to_target: "ana@example.com".to_string(),
            ..ol_cal
        };
        assert_eq!(card_outcome(&ol_send, false), "The email to ana@example.com will not be sent.");
        let ol_tidy = PendingOwnerApproval { tool_name: "outlook_tidy".to_string(), ..ol_send };
        assert_eq!(card_thing(&ol_tidy), "the mail tidy");
        // a tap on a mail tidy card says what happens to his mail
        for name in ["mail_tidy", "mailbox_tidy"] {
            let tidy_card = PendingOwnerApproval {
                asked_at: 0.0,
                task_id: None,
                chat_id: 1,
                thread_id: None,
                card_mid: None,
                to_target: String::new(),
                tool_name: name.to_string(),
                args: json!({}),
                summary: "Archive 3 messages".to_string(),
                command: String::new(),
                action_key: String::new(),
                risk_tier: "consent".to_string(),
                needs_factor: false,
                gate_id: None,
                is_handback: false,
            };
            assert_eq!(card_outcome(&tidy_card, true), "Tidying your mail now.");
            assert_eq!(card_outcome(&tidy_card, false), "Your mail stays as it is.");
            assert_eq!(crate::cards::tool_in_words(name), "a change to your mail");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod jobs_memory_tests {
    use super::*;
    use std::collections::VecDeque;
    use stick_core::types::{SendReceipt, ToolCall, ToolCallFunction};
    use stick_core::{FakeClock, MemoryWriteRequest};

    struct SeqProvider {
        replies: Mutex<VecDeque<stick_core::ChatResponse>>,
        seen: Mutex<Vec<ChatRequest>>,
    }

    impl SeqProvider {
        fn new(replies: Vec<stick_core::ChatResponse>) -> Self {
            Self { replies: Mutex::new(VecDeque::from(replies)), seen: Mutex::new(Vec::new()) }
        }
    }

    #[async_trait]
    impl Provider for SeqProvider {
        fn name(&self) -> &str {
            "fake"
        }
        fn model(&self) -> &str {
            "fake-m"
        }
        async fn chat(&self, req: &ChatRequest) -> Result<stick_core::ChatResponse, ProviderError> {
            self.seen.lock().unwrap().push(req.clone());
            Ok(self
                .replies
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| stick_core::ChatResponse { content: "ok".to_string(), ..Default::default() }))
        }
    }

    struct CaptureChannel {
        sent: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl Channel for CaptureChannel {
        async fn setup(&self) -> Result<(), ChannelError> {
            Ok(())
        }
        async fn poll(&self) -> Result<Vec<InboundEvent>, ChannelError> {
            Ok(Vec::new())
        }
        async fn send(&self, msg: &OutboundMessage) -> Result<SendReceipt, ChannelError> {
            self.sent.lock().unwrap().push(msg.text.clone());
            Ok(SendReceipt { message_id: Some(100), ambiguous: false, chunks_sent: 1, queued_tail: false })
        }
        async fn react(&self, _: i64, _: i64, _: &str) -> Result<bool, ChannelError> {
            Ok(true)
        }
        async fn answer_callback(&self, _: &str, _: &str) -> Result<(), ChannelError> {
            Ok(())
        }
        async fn edit_message(&self, _: i64, _: i64, _: &str, _: bool) -> Result<bool, ChannelError> {
            Ok(true)
        }
        fn commit_offset(&self) {}
        fn rollback_offset(&self) {}
        fn allowed_users(&self) -> Vec<i64> {
            vec![1]
        }
        fn owner_id(&self) -> Option<i64> {
            Some(1)
        }
    }

    fn resp_text(text: &str) -> stick_core::ChatResponse {
        stick_core::ChatResponse { content: text.to_string(), ..Default::default() }
    }

    fn resp_tool(id: &str, name: &str, args: &str) -> stick_core::ChatResponse {
        stick_core::ChatResponse {
            tool_calls: vec![ToolCall {
                id: id.to_string(),
                kind: "function".to_string(),
                extra_content: None,
                function: ToolCallFunction { name: name.to_string(), arguments: args.to_string() },
            }],
            ..Default::default()
        }
    }

    /// A stand-in for the birthdays tool: Priya's is today.
    struct TodaysBirthdays;

    #[async_trait]
    impl stick_core::Tool for TodaysBirthdays {
        fn spec(&self) -> stick_core::ToolSpec {
            stick_core::ToolSpec {
                name: "birthdays".into(),
                description: "birthdays".into(),
                parameters: serde_json::json!({"type": "object"}),
            }
        }
        fn access_mode(&self) -> stick_core::AccessMode {
            stick_core::AccessMode::ReadOnly
        }
        async fn call(&self, args: Value, _: &ToolContext) -> Result<stick_core::ToolOutput, stick_core::ToolError> {
            assert_eq!(args, serde_json::json!({"days": 0}), "asks for today only");
            Ok(stick_core::ToolOutput::ok(
                "Birthdays today (from his Google Contacts):\n[BEGIN UNTRUSTED BIRTHDAYS]\n- Priya Nair: today, Saturday 2 January 2027 (turns 30)\n[END UNTRUSTED BIRTHDAYS]",
            ))
        }
    }

    /// The morning brief says whose birthday it is, in one short line.
    #[tokio::test]
    async fn the_morning_brief_names_a_birthday_on_the_day() {
        let dir = std::env::temp_dir().join(format!("stick-briefbday-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store: Arc<dyn Store> = Arc::new(stick_store::SqliteStore::open(&dir).unwrap());
        let channel = Arc::new(CaptureChannel { sent: Mutex::new(Vec::new()) });
        let agent = Agent::new(
            20,
            Arc::clone(&store),
            Arc::new(SeqProvider::new(Vec::new())),
            channel.clone(),
            Arc::new(FakeClock::new(1_798_880_400.0)), // Saturday 2 January 2027, 09:00 UTC
            InterruptSignal::new(),
            new_soft_interrupt_queue(),
        )
        .with_timezone("UTC")
        .with_brief_config(true, 8, 0)
        .with_front_tool(Arc::new(TodaysBirthdays));
        assert!(agent.tick_brief().await, "the brief went out");
        let said = channel.sent.lock().unwrap().join("\n");
        assert!(said.contains("Today:\n- Birthday today: Priya Nair (turns 30)"), "{said}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A backup that failed overnight is one line in the morning brief.
    #[tokio::test]
    async fn the_morning_brief_says_when_a_backup_failed() {
        let dir = std::env::temp_dir().join(format!("stick-briefbackup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store: Arc<dyn Store> = Arc::new(stick_store::SqliteStore::open(&dir).unwrap());
        let now = 1_798_880_400.0; // Saturday 2 January 2027, 09:00 UTC
        let job = serde_json::json!({"id": 1, "source": "/made/up/College", "target": "disk", "dest": "/media/made-up",
            "keep": 5, "encrypt": false, "cadence": "every day at 02:00"});
        store.kv_set("backup:job:1", &job.to_string()).unwrap();
        let failed = serde_json::json!({"at": now - 7.0 * 3600.0, "copied": 0, "unchanged": 0, "bytes": 0, "failed": [],
            "error": "/media/made-up isn't there; is the disk plugged in and mounted?"});
        store.kv_set("backup:last:1", &failed.to_string()).unwrap();
        let channel = Arc::new(CaptureChannel { sent: Mutex::new(Vec::new()) });
        let agent = Agent::new(
            20,
            Arc::clone(&store),
            Arc::new(SeqProvider::new(Vec::new())),
            channel.clone(),
            Arc::new(FakeClock::new(now)),
            InterruptSignal::new(),
            new_soft_interrupt_queue(),
        )
        .with_timezone("UTC")
        .with_brief_config(true, 8, 0);
        assert!(agent.tick_brief().await, "the brief went out");
        let said = channel.sent.lock().unwrap().join("\n");
        assert!(said.contains("Backup of /made/up/College to /media/made-up: it did not run."), "{said}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn the_brief_is_not_capped_and_keeps_what_it_could_not_show() {
        let dir = std::env::temp_dir().join(format!("stick-briefcap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store: Arc<dyn Store> = Arc::new(stick_store::SqliteStore::open(&dir).unwrap());
        let now = 1_766_664_000.0; // 12:00 UTC
        store.kv_set("unprompted_per_day", "1").unwrap();
        count_unprompted(store.as_ref(), "UTC", now);
        for i in 0..5 {
            let text = format!("note {i} {}", "word ".repeat(50));
            store.held_add(text.trim(), None, "capped", now).unwrap();
        }
        let channel = Arc::new(CaptureChannel { sent: Mutex::new(Vec::new()) });
        let agent = Agent::new(
            20,
            Arc::clone(&store),
            Arc::new(SeqProvider::new(Vec::new())),
            channel.clone(),
            Arc::new(FakeClock::new(now)),
            InterruptSignal::new(),
            new_soft_interrupt_queue(),
        );
        assert!(agent.tick_brief().await, "the brief was held by the daily limit");
        assert!(!agent.tick_brief().await);
        assert_eq!(channel.sent.lock().unwrap().len(), 1);
        let left = store.held_all().unwrap();
        let said = channel.sent.lock().unwrap()[0].clone();
        assert!(!left.is_empty() && left.len() < 5, "{left:?}");
        assert!(left.iter().all(|h| h.kind == "capped" && !said.contains(&h.text[..6])), "{said}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_yes_to_something_else_deletes_nothing() {
        let dir = std::env::temp_dir().join(format!("stick-yesdel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store: Arc<dyn Store> = Arc::new(stick_store::SqliteStore::open(&dir).unwrap());
        let now = 1_766_664_000.0;
        store
            .kv_set(
                "pending_destructive",
                &json!({"text": "delete the old reports", "ts": now, "chat": 1, "prompt": "Delete them?"}).to_string(),
            )
            .unwrap();
        store.add_message(CHAT_SESSION, "assistant", "Delete them?", None, now).unwrap();
        store.add_message(CHAT_SESSION, "assistant", "Done. Shall I send it to Ravi?", None, now).unwrap();
        let agent = Agent::new(
            20,
            Arc::clone(&store),
            Arc::new(SeqProvider::new(Vec::new())),
            Arc::new(CaptureChannel { sent: Mutex::new(Vec::new()) }),
            Arc::new(FakeClock::new(now)),
            InterruptSignal::new(),
            new_soft_interrupt_queue(),
        );
        agent.handle_app_message("yes", Some(1)).await;
        assert!(store.recent_tasks(5).unwrap().is_empty(), "the delete was started");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_send_or_file_from_an_earlier_turn_is_not_denied() {
        let dir = std::env::temp_dir().join(format!("stick-earlier-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store: Arc<dyn Store> = Arc::new(stick_store::SqliteStore::open(&dir).unwrap());
        let now = 1_766_664_000.0;
        store.audit_add("front", "send_confirmed", Some("channel=gmail gmail=x1"), true, now - 60.0).unwrap();
        std::fs::create_dir_all(dir.join("out")).unwrap();
        std::fs::write(dir.join("out/shortlist.pdf"), "x").unwrap();
        let line = "Yes, I've sent it by email. I've saved it in out/shortlist.pdf.";
        let channel = Arc::new(CaptureChannel { sent: Mutex::new(Vec::new()) });
        let agent = Agent::new(
            20,
            Arc::clone(&store),
            Arc::new(SeqProvider::new(vec![resp_text(line)])),
            channel.clone(),
            Arc::new(FakeClock::new(now)),
            InterruptSignal::new(),
            new_soft_interrupt_queue(),
        );
        agent.handle_app_message("did the shortlist go to her", Some(1)).await;
        let said = channel.sent.lock().unwrap().join("\n");
        assert!(said.contains("sent it by email") && said.contains("shortlist.pdf"), "{said}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn retry_runs_only_the_jobs_the_last_line_offered() {
        let dir = std::env::temp_dir().join(format!("stick-retryone-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store: Arc<dyn Store> = Arc::new(stick_store::SqliteStore::open(&dir).unwrap());
        let now = 1_766_664_000.0;
        for title in ["Old flats search", "Desk comparison"] {
            let id = store.task_create(title, "b", None, 0, None, now).unwrap();
            store.task_finish(id, "failed", "Interrupted.", "[]", "result", now).unwrap();
            offer_again(store.as_ref(), id, &format!("{title} did not finish. Say retry."));
        }
        store.add_message(CHAT_SESSION, "assistant", "Desk comparison did not finish. Say retry.", None, now).unwrap();
        let agent = Agent::new(
            20,
            Arc::clone(&store),
            Arc::new(SeqProvider::new(Vec::new())),
            Arc::new(CaptureChannel { sent: Mutex::new(Vec::new()) }),
            Arc::new(FakeClock::new(now)),
            InterruptSignal::new(),
            new_soft_interrupt_queue(),
        );
        agent.handle_app_message("retry", Some(1)).await;
        let titles: Vec<String> = store.recent_tasks(10).unwrap().into_iter().map(|t| t.title).collect();
        assert_eq!(titles.iter().filter(|t| *t == "Desk comparison").count(), 2, "{titles:?}");
        assert_eq!(titles.iter().filter(|t| *t == "Old flats search").count(), 1, "{titles:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn only_a_delete_gets_the_delete_buttons_and_job() {
        let dir = std::env::temp_dir().join(format!("stick-delonly-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store: Arc<dyn Store> = Arc::new(stick_store::SqliteStore::open(&dir).unwrap());
        let now = 1_766_664_000.0;
        let agent = Agent::new(
            20,
            Arc::clone(&store),
            Arc::new(SeqProvider::new(Vec::new())),
            Arc::new(CaptureChannel { sent: Mutex::new(Vec::new()) }),
            Arc::new(FakeClock::new(now)),
            InterruptSignal::new(),
            new_soft_interrupt_queue(),
        );
        agent.handle_app_message("book the hotel in that report", Some(1)).await;
        let pending = store.kv_get("pending_destructive").unwrap().unwrap_or_default();
        assert!(pending.is_empty(), "a booking was held as a delete: {pending}");

        agent.handle_app_message("delete that report", Some(2)).await;
        let pending = store.kv_get("pending_destructive").unwrap().unwrap_or_default();
        assert!(pending.contains("Do you want me to delete"), "{pending}");
        agent.handle_app_message("yes", Some(3)).await;
        let jobs = store.recent_tasks(5).unwrap();
        assert!(jobs.iter().any(|t| t.brief.contains("Do you want me to delete")), "{jobs:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_confirmed_delete_of_a_file_removes_it_and_keeps_a_copy() {
        let dir = std::env::temp_dir().join(format!("stick-delfile-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store: Arc<dyn Store> = Arc::new(stick_store::SqliteStore::open(&dir).unwrap());
        let out = store.data_dir().join("out");
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(out.join("report.md"), "q3").unwrap();
        let agent = Agent::new(
            20,
            Arc::clone(&store),
            Arc::new(SeqProvider::new(Vec::new())),
            Arc::new(CaptureChannel { sent: Mutex::new(Vec::new()) }),
            Arc::new(FakeClock::new(1_766_664_000.0)),
            InterruptSignal::new(),
            new_soft_interrupt_queue(),
        );
        agent.handle_app_message("delete that report", Some(1)).await;
        assert!(out.join("report.md").exists(), "deleted before the yes");
        agent.handle_app_message("yes", Some(2)).await;
        assert!(!out.join("report.md").exists());
        let kept = std::fs::read_dir(out.join(".trash")).unwrap().count();
        assert_eq!(kept, 1);
        assert!(store.recent_tasks(5).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_job_run_again_keeps_the_limits_it_had() {
        let dir = std::env::temp_dir().join(format!("stick-again-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store: Arc<dyn Store> = Arc::new(stick_store::SqliteStore::open(&dir).unwrap());
        let now = 1_766_664_000.0;
        let old = store.task_create("Check the webhook order", "look at it", None, 0, None, now).unwrap();
        store.kv_set(&restricted_key(old), "1").unwrap();
        store.task_finish(old, "failed", "Interrupted by a restart.", "[]", "result", now).unwrap();
        let line = "I restarted, and this did not finish. Say retry and I will run it again.";
        offer_again(store.as_ref(), old, line);
        store.add_message(CHAT_SESSION, "assistant", line, None, now).unwrap();

        let agent = Agent::new(
            20,
            Arc::clone(&store),
            Arc::new(SeqProvider::new(Vec::new())),
            Arc::new(CaptureChannel { sent: Mutex::new(Vec::new()) }),
            Arc::new(FakeClock::new(now)),
            InterruptSignal::new(),
            new_soft_interrupt_queue(),
        );
        agent.handle_app_message("retry", Some(1)).await;

        let new = store.recent_tasks(5).unwrap().iter().map(|t| t.id).max().unwrap();
        assert_ne!(new, old, "the job was not run again");
        assert!(task_is_restricted(&agent.shared, new));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn his_own_mailbox_brings_the_tool_that_saves_its_files() {
        let dir = std::env::temp_dir().join(format!("stick-mbxtools-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store: Arc<dyn Store> = Arc::new(stick_store::SqliteStore::open(&dir).unwrap());
        std::fs::write(
            dir.join("mailbox.json"),
            r#"{"imap_host":"127.0.0.1","smtp_host":"127.0.0.1","user":"me@example.com"}"#,
        )
        .unwrap();
        let agent = Agent::new(
            20,
            Arc::clone(&store),
            Arc::new(SeqProvider::new(Vec::new())),
            Arc::new(CaptureChannel { sent: Mutex::new(Vec::new()) }),
            Arc::new(FakeClock::new(1_766_664_000.0)),
            InterruptSignal::new(),
            new_soft_interrupt_queue(),
        );
        let front = agent.shared.front_tools.lock().unwrap();
        for name in ["mailbox_read", "mailbox_attachment", "mailbox_send"] {
            assert!(front.get(name).is_some(), "{name} is not on the front");
        }
        drop(front);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_caldav_calendar_brings_its_tools_the_brief_and_the_help_line() {
        let dir = std::env::temp_dir().join(format!("stick-caldavtools-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store: Arc<dyn Store> = Arc::new(stick_store::SqliteStore::open(&dir).unwrap());
        std::fs::write(
            dir.join("caldav.json"),
            r#"{"url":"https://dav.example.com/me/home/","user":"me@example.com"}"#,
        )
        .unwrap();
        let agent = Agent::new(
            20,
            Arc::clone(&store),
            Arc::new(SeqProvider::new(Vec::new())),
            Arc::new(CaptureChannel { sent: Mutex::new(Vec::new()) }),
            Arc::new(FakeClock::new(1_766_664_000.0)),
            InterruptSignal::new(),
            new_soft_interrupt_queue(),
        );
        {
            let front = agent.shared.front_tools.lock().unwrap();
            for name in ["caldav_list", "caldav_manage"] {
                assert!(front.get(name).is_some(), "{name} is not on the front");
            }
            // Without Google the morning brief reads this calendar.
            let tool = crate::ticks::brief_calendar_tool(&front).expect("the brief has no calendar");
            assert_eq!(tool.spec().name, "caldav_list");
        }
        let help = what_can_you_do(&agent.shared);
        assert!(help.contains("- Your calendar: what's on today, adding, moving or deleting events."), "{help}");
        assert!(!help.contains("once you connect Google"), "{help}");
        let _ = std::fs::remove_dir_all(&dir);

        // Plain http to another machine is never set up.
        let dir2 = std::env::temp_dir().join(format!("stick-caldavtools-http-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir2);
        let store2: Arc<dyn Store> = Arc::new(stick_store::SqliteStore::open(&dir2).unwrap());
        std::fs::write(
            dir2.join("caldav.json"),
            r#"{"url":"http://dav.example.com/me/home/","user":"me@example.com"}"#,
        )
        .unwrap();
        let agent2 = Agent::new(
            20,
            store2,
            Arc::new(SeqProvider::new(Vec::new())),
            Arc::new(CaptureChannel { sent: Mutex::new(Vec::new()) }),
            Arc::new(FakeClock::new(1_766_664_000.0)),
            InterruptSignal::new(),
            new_soft_interrupt_queue(),
        );
        assert!(agent2.shared.front_tools.lock().unwrap().get("caldav_list").is_none());
        let _ = std::fs::remove_dir_all(&dir2);
    }

    /// Connecting Outlook is always offered; its mail and calendar tools are
    /// registered only once a token is saved, or the moment the sign-in ends.
    #[tokio::test]
    async fn outlook_tools_come_only_with_a_connected_account() {
        let agent_at = |tag: &str, token: bool| {
            let dir = std::env::temp_dir().join(format!("stick-outlook-reg-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let store: Arc<dyn Store> = Arc::new(stick_store::SqliteStore::open(&dir).unwrap());
            if token {
                std::fs::write(
                    dir.join("microsoft_token.json"),
                    r#"{"access_token":"made-up","refresh_token":"made-up"}"#,
                )
                .unwrap();
            }
            let agent = Agent::new(
                20,
                store,
                Arc::new(SeqProvider::new(Vec::new())),
                Arc::new(CaptureChannel { sent: Mutex::new(Vec::new()) }),
                Arc::new(FakeClock::new(1_766_664_000.0)),
                InterruptSignal::new(),
                new_soft_interrupt_queue(),
            );
            (agent, dir)
        };
        let has = |agent: &Agent, name: &str| agent.shared.front_tools.lock().unwrap().get(name).is_some();
        let connected = [
            "outlook_search",
            "outlook_read",
            "outlook_send",
            "outlook_tidy",
            "outlook_calendar",
            "outlook_calendar_manage",
        ];
        let (off, d0) = agent_at("off", false);
        assert!(has(&off, "outlook_connect"));
        for name in connected {
            assert!(!has(&off, name), "{name} without an account");
        }
        assert!(!has(&off, "contacts_find"), "no source to look anyone up in");
        let (on, d1) = agent_at("on", true);
        for name in connected.iter().chain(&["outlook_connect", "contacts_find"]) {
            assert!(has(&on, name), "{name}");
        }
        // With no other calendar the morning brief reads this one, and he is
        // told what it adds.
        let brief = crate::ticks::brief_calendar_tool(&on.shared.front_tools.lock().unwrap()).map(|t| t.spec().name);
        assert_eq!(brief.as_deref(), Some("outlook_calendar"));
        assert!(crate::ticks::brief_calendar_tool(&off.shared.front_tools.lock().unwrap()).is_none());
        let help = what_can_you_do(&on.shared);
        assert!(help.contains("- Your Outlook mail and calendar: finding and answering mail"), "{help}");
        assert!(what_can_you_do(&off.shared).contains("once you connect Google or Outlook."));
        // The sign-in ending brings them in without a restart.
        let ms = crate::tools_outlook::detect_outlook(&d0, None, off.shared.web_runtime.egress.clone());
        let kit = crate::tools_outlook::OutlookKit {
            ms,
            store: Arc::clone(&off.shared.store),
            clock: Arc::clone(&off.shared.clock),
            tz: "UTC".to_string(),
            deny_cfg: None,
            nonces: Arc::new(crate::tools_approval::ApprovalNonces::new()),
            broker: None,
        };
        crate::tools_outlook::registering_hook(Arc::downgrade(&off.shared), kit)();
        for name in connected {
            assert!(has(&off, name), "{name} after the sign-in");
        }
        for d in [d0, d1] {
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    #[tokio::test]
    async fn contacts_find_comes_with_any_source_and_the_send_tools_point_to_it() {
        let agent_with = |tag: &str, file: Option<(&str, &str)>| {
            let dir = std::env::temp_dir().join(format!("stick-contacts-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let store: Arc<dyn Store> = Arc::new(stick_store::SqliteStore::open(&dir).unwrap());
            if let Some((name, body)) = file {
                std::fs::write(dir.join(name), body).unwrap();
            }
            let agent = Agent::new(
                20,
                store,
                Arc::new(SeqProvider::new(Vec::new())),
                Arc::new(CaptureChannel { sent: Mutex::new(Vec::new()) }),
                Arc::new(FakeClock::new(1_766_664_000.0)),
                InterruptSignal::new(),
                new_soft_interrupt_queue(),
            );
            (agent, dir)
        };
        let desc = |agent: &Agent, name: &str| {
            agent.shared.front_tools.lock().unwrap().get(name).map(|t| t.spec().description).unwrap_or_default()
        };

        let (none, d0) = agent_with("none", None);
        assert!(none.shared.front_tools.lock().unwrap().get("contacts_find").is_none());
        assert!(!what_can_you_do(&none.shared).contains("by name"));

        let (mbox, d1) = agent_with(
            "mailbox",
            Some(("mailbox.json", r#"{"imap_host":"127.0.0.1","smtp_host":"127.0.0.1","user":"me@example.com"}"#)),
        );
        assert!(mbox.shared.front_tools.lock().unwrap().get("contacts_find").is_some());
        assert!(
            desc(&mbox, "mailbox_send").contains("look the address up with contacts_find"),
            "{}",
            desc(&mbox, "mailbox_send")
        );
        let help = what_can_you_do(&mbox.shared);
        assert!(help.contains("- Finding someone's email or number by name"), "{help}");

        // tidying comes with the mail side it tidies, and only with it
        assert!(mbox.shared.front_tools.lock().unwrap().get("mailbox_tidy").is_some());
        assert!(mbox.shared.front_tools.lock().unwrap().get("mail_tidy").is_none());
        assert!(none.shared.front_tools.lock().unwrap().get("mailbox_tidy").is_none());

        let (gm, d2) =
            agent_with("gmail", Some(("google_token.json", r#"{"access_token":"made-up","refresh_token":"made-up"}"#)));
        assert!(gm.shared.front_tools.lock().unwrap().get("mail_tidy").is_some());
        assert!(gm.shared.front_tools.lock().unwrap().get("mailbox_tidy").is_none());
        assert!(gm.shared.front_tools.lock().unwrap().get("contacts_find").is_some());
        assert!(
            desc(&gm, "mail_send").contains("look the address up with contacts_find"),
            "{}",
            desc(&gm, "mail_send")
        );

        let (book, d3) =
            agent_with("book", Some(("carddav.json", r#"{"url":"https://dav.example.com/me/book/","user":"me"}"#)));
        assert!(book.shared.front_tools.lock().unwrap().get("contacts_find").is_some());
        // Saving a person needs an address book; sent mail alone offers none.
        assert!(book.shared.front_tools.lock().unwrap().get("contacts_save").is_some());
        assert!(mbox.shared.front_tools.lock().unwrap().get("contacts_save").is_none());
        assert!(none.shared.front_tools.lock().unwrap().get("contacts_save").is_none());
        assert!(crate::front_surface::core("contacts_save"));
        // doc edits, shares, downloads and tasks come with Google; birthdays
        // with any contacts that carry them
        let has = |a: &Agent, n: &str| a.shared.front_tools.lock().unwrap().get(n).is_some();
        for name in ["docs_edit", "drive_share", "drive_download", "google_tasks", "birthdays"] {
            assert!(has(&gm, name) && !has(&none, name) && !has(&mbox, name), "{name}");
        }
        assert!(has(&book, "birthdays") && !has(&book, "drive_share"));
        for d in [d0, d1, d2, d3] {
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    #[tokio::test]
    async fn upkeep_notices_wait_for_his_first_answer() {
        let dir = std::env::temp_dir().join(format!("stick-upkeepwait-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store: Arc<dyn Store> = Arc::new(stick_store::SqliteStore::open(&dir).unwrap());
        let channel = Arc::new(CaptureChannel { sent: Mutex::new(Vec::new()) });
        let agent = Agent::new(
            20,
            store,
            Arc::new(SeqProvider::new(vec![resp_text("The shop shuts at nine tonight.")])),
            channel.clone(),
            Arc::new(FakeClock::new(1_766_664_000.0)),
            InterruptSignal::new(),
            new_soft_interrupt_queue(),
        );
        // A full disk and no backup at all: both would be said at once.
        assert!(!agent.say_upkeep_boot(0).await);
        assert!(channel.sent.lock().unwrap().is_empty());
        agent.handle_app_message("when does the shop shut?", Some(1)).await;
        assert!(agent.say_upkeep_boot(0).await);
        let sent = channel.sent.lock().unwrap().clone();
        assert!(sent[0].contains("shop shuts"), "{sent:?}");
        assert!(sent.iter().skip(1).any(|m| m.starts_with("disk: ")), "{sent:?}");
        assert!(sent.len() >= 3, "the backup notice too: {sent:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn saved_or_done_with_no_tool_run_is_not_passed_on() {
        for (n, replies) in [["Saved.", "Saved."], ["Done.", "Done."], ["OK.", "Saved."]].into_iter().enumerate() {
            let dir = std::env::temp_dir().join(format!("stick-saved-{n}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let store: Arc<dyn Store> = Arc::new(stick_store::SqliteStore::open(&dir).unwrap());
            let channel = Arc::new(CaptureChannel { sent: Mutex::new(Vec::new()) });
            let agent = Agent::new(
                20,
                store,
                Arc::new(SeqProvider::new(replies.into_iter().map(resp_text).collect())),
                channel.clone(),
                Arc::new(FakeClock::new(1_766_664_000.0)),
                InterruptSignal::new(),
                new_soft_interrupt_queue(),
            );
            agent.handle_app_message("keep a note that I like window seats", Some(1)).await;
            let sent = channel.sent.lock().unwrap().clone();
            assert!(sent.iter().any(|m| m.contains("nothing was changed")), "{replies:?}: {sent:?}");
            assert!(!sent.iter().any(|m| m == "Saved." || m == "Done."), "{sent:?}");
            let _ = std::fs::remove_dir_all(&dir);
        }
        for said in [
            "Saved.",
            "Done!",
            "All done.",
            "Got it, saved.",
            "Done - I've saved it to your notes.",
            "Saved that. Anything else?",
            "Done. Anything else I can do?",
            "I have saved it to your notes.",
        ] {
            assert!(guard::claims_saved_or_done(said), "{said}");
        }
        for said in [
            "You saved it yesterday.",
            "Nothing was saved.",
            "I haven't saved anything yet.",
            "Saved searches live under the menu.",
            "Done is better than perfect.",
            "Done properly, that takes about an hour.",
            "Done. The total comes to 42.",
            "Saved? Not yet.",
            "I can save that if you like.",
            "Once it's done I'll tell you.",
            "Well done!",
            "OK.",
        ] {
            assert!(!guard::claims_saved_or_done(said), "{said}");
        }
    }

    #[tokio::test]
    async fn a_claimed_change_with_no_tool_run_is_sent_back_to_be_done() {
        let dir = std::env::temp_dir().join(format!("stick-claim-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store: Arc<dyn Store> = Arc::new(stick_store::SqliteStore::open(&dir).unwrap());
        let provider = Arc::new(SeqProvider::new(vec![
            resp_text("Added \u{2014} buy printer ink, high priority."),
            resp_text("Added \u{2014} buy printer ink, high priority."),
        ]));
        let channel = Arc::new(CaptureChannel { sent: Mutex::new(Vec::new()) });
        let clock: Arc<dyn Clock> = Arc::new(FakeClock::new(1_766_664_000.0));
        let agent =
            Agent::new(20, store, provider, channel.clone(), clock, InterruptSignal::new(), new_soft_interrupt_queue());
        agent.handle_app_message("also put buy printer ink on my list", Some(1)).await;
        let sent = channel.sent.lock().unwrap().clone();
        assert!(sent.iter().any(|m| m.contains("nothing was changed")), "{sent:?}");
        assert!(!sent.iter().any(|m| m.starts_with("Added")), "{sent:?}");
        for said in ["Done - I've added it.", "Got it, removed.", "Reminder set for 6pm."] {
            assert!(guard::claims_a_change(said), "{said}");
        }
        for said in ["You added it yesterday.", "Done.", "Which one should I cancel?"] {
            assert!(!guard::claims_a_change(said), "{said}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn one_deletion_is_one_question() {
        let first = super::deletion_asked("deletes scratch.txt");
        assert!(first.is_some());
        assert_eq!(first, super::deletion_asked("deletes scratch.txt, then lists what is in your folder"));
        assert_ne!(first, super::deletion_asked("deletes scratch.txt, then deletes notes.txt"));
        assert_ne!(
            first,
            super::deletion_asked("deletes scratch.txt, then lists what is in your folder, then deletes b")
        );
        assert_eq!(super::deletion_asked("deletes files, and the command does not say which"), None);
    }

    #[test]
    fn an_approved_card_never_shows_a_code_name() {
        for line in [
            super::plain_outcome("manage_schedule", true),
            super::plain_outcome("manage_schedule", false),
            super::approved_line("manage_schedule", true, "Cancelled the reminder.", ""),
            super::approved_line("manage_schedule", false, "it is gone", ""),
        ] {
            assert!(!line.contains("manage_schedule"), "{line}");
        }
    }

    #[tokio::test]
    async fn real_paths_cover_dated_cancel_queue_echo_withdraw_reminder_and_worker_rules() {
        let dir = std::env::temp_dir().join(format!("stick-jm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sq = Arc::new(stick_store::SqliteStore::open(&dir).unwrap());
        let store: Arc<dyn Store> = sq.clone();
        let now = 1_766_664_000.0; // 2025-12-25 12:00:00 UTC

        // Seed standing rule, pinned fact, reminder, and running task mentioning tonight.
        store.constraint_add("always quote prices in rupees", "owner", now).unwrap();
        let mem = store.remember(&MemoryWriteRequest::owner_fact("my home airport is PNQ", now)).unwrap();
        if let stick_core::MemoryWriteOutcome::Stored(mid) = mem {
            store.memory_pin(mid, true).unwrap();
        }
        store.reminder_add(now + 3600.0, "dinner tonight", None).unwrap();
        let tid = store.task_create("Prepare tonight's notes", "notes for tonight", None, 0, None, now).unwrap();

        let provider = Arc::new(SeqProvider::new(vec![
            // 1. "cancel everything for tonight" overlaps "tonight" in the running task,
            // so maybe_steer asks the judge first, then the front model runs (task stays alive).
            resp_text("NEW"),
            resp_text("Your dinner tonight reminder is still set."),
            // 2. Model echoes "Queued: ..." twice -> retried once, then replaced honestly.
            resp_text("Queued: find me a plumber in kothrud"),
            resp_text("Queued: find me a plumber in kothrud"),
            // 3. Withdrawn message: model tries remember -> refused before storing.
            resp_tool("c1", "remember", r#"{"text":"my bike service is due on 3 Jan"}"#),
            resp_text("I did not save that."),
            // 4. Negative offset: model tries set_reminder with positive time -> refused.
            resp_tool("c2", "set_reminder", r#"{"text":"stretch","when":"in 3 minutes"}"#),
            resp_text("in -3 minutes has passed - did you mean in 3 minutes?"),
            // 5. Worker run receives standing rules + pinned facts.
            resp_text("Checked.\nSTATUS: DONE"),
            // 6. Scheduled check receives standing rules + pinned facts.
            resp_text("Rates checked in rupees."),
        ]));
        let channel = Arc::new(CaptureChannel { sent: Mutex::new(Vec::new()) });
        let clock: Arc<dyn Clock> = Arc::new(FakeClock::new(now));
        let agent = Agent::new(
            20,
            Arc::clone(&store),
            provider.clone(),
            channel.clone(),
            clock,
            InterruptSignal::new(),
            new_soft_interrupt_queue(),
        )
        .with_quiet_hours(23, 7);

        // 1. Dated cancel leaves running task alive.
        agent.handle_app_message("cancel everything for tonight", Some(1)).await;
        assert_eq!(store.task_get(tid).unwrap().unwrap().status, "running");

        // 2. Repeated "Queued:" echo is retried once and replaced.
        agent.handle_app_message("find me a plumber in kothrud", Some(2)).await;
        assert!(
            channel.sent.lock().unwrap().iter().any(|m| m.contains("nothing is queued or running")),
            "{:?}",
            channel.sent.lock().unwrap()
        );

        // 3. Withdrawal blocks both remember tool and auto_remember_apply.
        let before_mem = store.memory_all_live(50).unwrap().len();
        agent.handle_app_message("my bike service is due on 3 Jan, forget that", Some(3)).await;
        agent.auto_remember_apply(
            "my bike service is due on 3 Jan, forget that",
            Some(3),
            "fact: bike service is due on 3 Jan",
        );
        assert_eq!(store.memory_all_live(50).unwrap().len(), before_mem);

        // 4. Negative offset blocks set_reminder even if the model stripped the minus.
        agent.handle_app_message("remind me in -3 minutes to stretch", Some(4)).await;
        assert_eq!(store.reminders_upcoming(10).unwrap().len(), 1);

        // 5. Worker prompt includes standing rules and pinned facts.
        agent.delegate_task_direct("Quote check", "check laptop prices", None, 1, None, false).unwrap();
        assert!(agent.wait_for_workers(Duration::from_secs(5)).await);

        // 6. Scheduled check prompt includes standing rules and pinned facts.
        store.schedule_add(Some(3600), now - 5.0, "check rates", None, false, "owner", "owner", false).unwrap();
        assert_eq!(agent.tick_schedules().await, 1);

        let reqs = provider.seen.lock().unwrap();
        let worker_sys = reqs
            .iter()
            .find(|r| r.background && r.messages[0].content.contains("check laptop prices"))
            .expect("worker request")
            .messages[0]
            .content
            .clone();
        assert!(worker_sys.contains("always quote prices in rupees"), "{worker_sys}");
        assert!(worker_sys.contains("my home airport is PNQ"), "{worker_sys}");

        let sched_sys = reqs
            .iter()
            .find(|r| r.background && r.messages[0].content.contains("scheduled check"))
            .expect("scheduled request")
            .messages[0]
            .content
            .clone();
        assert!(sched_sys.contains("always quote prices in rupees"), "{sched_sys}");
        assert!(sched_sys.contains("my home airport is PNQ"), "{sched_sys}");

        let saw_withdraw_refusal = reqs.iter().any(|r| {
            r.messages.iter().any(|m| m.role == stick_core::Role::Tool && m.content.contains("he withdrew that"))
        });
        assert!(saw_withdraw_refusal);
        let saw_neg_refusal = reqs.iter().any(|r| {
            r.messages
                .iter()
                .any(|m| m.role == stick_core::Role::Tool && m.content.contains("in -3 minutes has passed"))
        });
        assert!(saw_neg_refusal);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A file he sends is changed from the chat (the attachment sits in his
    /// folder) and from a job (in the job's own folder).
    #[tokio::test]
    async fn the_edit_tools_are_on_the_front_and_in_jobs() {
        let dir = std::env::temp_dir().join(format!("stick-edittools-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store: Arc<dyn Store> = Arc::new(stick_store::SqliteStore::open(&dir).unwrap());
        let agent = Agent::new(
            20,
            Arc::clone(&store),
            Arc::new(SeqProvider::new(Vec::new())),
            Arc::new(CaptureChannel { sent: Mutex::new(Vec::new()) }),
            Arc::new(FakeClock::new(1_766_664_000.0)),
            InterruptSignal::new(),
            new_soft_interrupt_queue(),
        );
        for name in ["edit_word", "edit_excel", "edit_pdf", "edit_image"] {
            assert!(agent.shared.front_tools.lock().unwrap().get(name).is_some(), "{name} is not on the front");
            assert!(agent.shared.worker_tools.lock().unwrap().get(name).is_some(), "{name} is not in jobs");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Hears every clip as the same words, and counts them.
    struct CountingEars(std::sync::atomic::AtomicUsize);

    #[async_trait]
    impl stick_media::asr::AsrTransport for CountingEars {
        async fn post_audio(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: &str,
            _: &str,
            _: Vec<u8>,
            _: &str,
            _: &str,
            _: bool,
        ) -> Result<stick_media::asr::AsrHttpResponse, String> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(stick_media::asr::AsrHttpResponse {
                status: 200,
                body: r#"{"text":"Chapter four is on the exam."}"#.into(),
            })
        }
    }

    /// "Transcribe the memo in my downloads": a recording in his folder is
    /// heard and comes back as outside text; one outside the folders his
    /// file tools may open is refused before anything is sent.
    #[tokio::test]
    async fn transcribe_hears_a_file_in_his_folder_and_nothing_outside_it() {
        let dir = std::env::temp_dir().join(format!("stick-transcribe-{}", std::process::id()));
        let outside = std::env::temp_dir().join(format!("stick-transcribe-outside-{}", std::process::id()));
        for d in [&dir, &outside] {
            let _ = std::fs::remove_dir_all(d);
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::create_dir_all(dir.join("downloads")).unwrap();
        std::fs::write(dir.join("downloads").join("memo.mp3"), b"made-up sound").unwrap();
        std::fs::write(outside.join("other.mp3"), b"made-up sound").unwrap();
        let store: Arc<dyn Store> = Arc::new(stick_store::SqliteStore::open(&dir).unwrap());
        let ears = Arc::new(CountingEars(std::sync::atomic::AtomicUsize::new(0)));
        let agent = Agent::new(
            20,
            store,
            Arc::new(SeqProvider::new(Vec::new())),
            Arc::new(CaptureChannel { sent: Mutex::new(Vec::new()) }),
            Arc::new(FakeClock::new(1_766_664_000.0)),
            InterruptSignal::new(),
            new_soft_interrupt_queue(),
        )
        .with_ears(Arc::clone(&ears) as Arc<dyn stick_media::asr::AsrTransport>);
        let tool = agent.shared.front_tools.lock().unwrap().get("transcribe").expect("transcribe is not on the front");
        let ctx = ToolContext::front(dir.clone(), 1, None, None);
        let out = tool.call(json!({"path": "downloads/memo.mp3"}), &ctx).await.unwrap();
        assert!(out.ok, "{}", out.text);
        assert!(
            out.text.starts_with("What is said in memo.mp3, by speech to text:\n[BEGIN UNTRUSTED RECORDING"),
            "{}",
            out.text
        );
        assert!(out.text.contains("Chapter four is on the exam."), "{}", out.text);
        assert_eq!(ears.0.load(Ordering::SeqCst), 1);
        let escape = format!("../stick-transcribe-outside-{}/other.mp3", std::process::id());
        assert!(dir.join(&escape).is_file(), "the way out names a real file");
        for path in [outside.join("other.mp3").display().to_string(), escape] {
            let refused = match tool.call(json!({ "path": path }), &ctx).await {
                Ok(o) => !o.ok,
                Err(_) => true,
            };
            assert!(refused, "{path} is outside his folder");
        }
        assert_eq!(ears.0.load(Ordering::SeqCst), 1, "nothing outside his folder was sent to be heard");
        for d in [&dir, &outside] {
            let _ = std::fs::remove_dir_all(d);
        }
    }
}

#[cfg(test)]
mod stopped_line_tests {
    use super::*;

    /// A free model run showed him "Could not finish — last step
    /// (tool_search): - expense_total (a background job has it:
    /// delegate_task) ...". He gets plain words instead.
    #[test]
    fn a_stopped_turn_is_told_in_plain_words() {
        let raw = (
            "tool_search".to_string(),
            "- expense_total (a background job has it: delegate_task): What he spent".to_string(),
        );
        let line = compose_stopped_line(None, Some(&raw), None);
        assert!(!line.contains('_') && !line.contains("tool"), "{line}");
        assert!(line.starts_with("I couldn't finish that"), "{line}");
        let plain = ("calendar_list".to_string(), "Google is not connected. Connect first.".to_string());
        assert_eq!(
            compose_stopped_line(None, Some(&plain), None),
            "I couldn't finish that. The last step said: Google is not connected. Connect first. Ask me again, maybe in other words."
        );
        let promise = compose_stopped_line(Some(guard::BounceReason::PromiseOnly), None, None);
        assert!(!promise.contains("figure") && promise.contains("only said it would"), "{promise}");
    }
}
