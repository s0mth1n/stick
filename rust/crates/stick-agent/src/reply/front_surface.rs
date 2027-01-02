//! What the front model is offered. It dispatches: shell, file, document and
//! code work belong to the workers, who have those tools. Every schema here is
//! paid for on every message, on a free tier (VISION V94), so only the tools
//! used day to day are offered in full. The rest are named in one prompt line
//! and offered once `tool_search` finds them, for a few turns after.

/// Offered on every message.
const CORE: &[&str] = &[
    "change",
    "convert",
    "date_math",
    "day_view",
    "delegate_task",
    "documents",
    "forget",
    "his_things",
    "history_search",
    "list_reminders",
    "list_schedules",
    "list_tasks",
    "manage_schedule",
    "maps",
    "mark_new_topic",
    "memory_update",
    "note_task",
    "person",
    "recall",
    "redirect_task",
    "remember",
    "request_secret",
    "resume_task",
    "schedule_task",
    "send_person",
    "set_reminder",
    "speak",
    "standing_rules",
    "stop_task",
    "task_status",
    "todo",
    "tool_search",
    "watch",
    "watch_local",
    "watch_mail",
    "watch_list",
    "watch_stop",
    "weather",
    "web_search",
    // offered only when the message is about them (filtered by the caller)
    "chat_import",
    "group_chats",
    "home_control",
    "home_turn_off",
    "home_turn_on",
    // registered only once he has connected the account or server they need
    "connect_tool_server",
    "google_connect",
    "calendar_list",
    "caldav_list",
    "caldav_manage",
    "contacts_find",
    "contacts_save",
    "mail_read",
    "mail_search",
    "mailbox_read",
    "mailbox_attachment",
    "mailbox_search",
];

/// Named in the prompt, offered in full once found.
const LATER: &[&str] = &[
    "agent_settings",
    "commitment",
    "constraint",
    "decisions",
    "delegate_group",
    "device_status",
    "fact_history",
    "generate_password",
    "goal",
    "group_digest",
    "group_memory",
    "group_state",
    "incident_ack",
    "memory_age",
    "memory_export",
    "memory_file",
    "memory_pin",
    "memory_refresh",
    "memory_review",
    "memory_timeline",
    "people_audit",
    "recall_why",
    "recipe_list",
    "recipe_run",
    "recipe_save",
    "record_decision",
    "service_set",
    "skills_admin",
    "update_self",
    "work_state",
    // registered only once his Google account or mailbox is connected
    "calendar_freebusy",
    "calendar_manage",
    "docs_create",
    "docs_read",
    "docs_structure",
    "drive_list",
    "drive_read",
    "drive_search",
    "drive_upload",
    // his bills and subscriptions, read from his mail (tracking only), and
    // the weekly review
    "bills",
    "weekly_review",
    // more of his Google account: doc edits, Drive shares and downloads, his
    // Google Tasks; and coming birthdays from whichever contacts are connected
    "birthdays",
    "docs_edit",
    "drive_download",
    "drive_share",
    "google_tasks",
    // change a file he sent; the attachment is in his folder, which jobs can't reach
    "edit_excel",
    "edit_image",
    "edit_pdf",
    "edit_word",
    "mail_attachment",
    "mail_draft",
    "mail_send",
    "mail_tidy",
    "mailbox_send",
    "mailbox_tidy",
    // his Microsoft account: connecting, then his Outlook mail and calendar
    "outlook_calendar",
    "outlook_calendar_manage",
    "outlook_connect",
    // a time to meet, on Outlook (his and others' free/busy) or CalDAV (his own)
    "outlook_free_time",
    "caldav_free_time",
    "outlook_read",
    "outlook_search",
    "outlook_send",
    "outlook_tidy",
    // his own computer: his files in the folders he named, and the PC itself
    "pc_files",
    "pc_system",
    // a recording already in his folder, heard and written up
    "transcribe",
    // his trips and parcels, read from his booking and order mails
    "parcels",
    "trips",
    // his home hub: home_control reads a device and sets a thermostat too
    "home_devices",
    "home_set_temperature",
    "home_state",
    // his own logs (runs, water, study hours, weight) and charts of anything
    "make_chart",
    "personal_log",
    // adding and removing apps from the chat; his GitHub once his key is saved
    "add_tool_server",
    "remove_tool_server",
    "github",
    "github_comment",
    "github_watch",
    // his named lists: shopping, packing, read later
    "lists",
    // the feeds he follows, and a long book or document written up
    "book_notes",
    "feeds",
    // backups of his folders (only with pc.folders set), and his Spotify:
    // connecting is always there, playing once he is connected
    "pc_backup",
    "spotify",
    "spotify_connect",
];

/// Turns a found tool stays offered after the turn that found it.
pub(crate) const KEEP_TURNS: u32 = 6;

/// Reachable from the front at all: offered now, or once found.
pub(crate) fn offered(name: &str) -> bool {
    name.starts_with("mcp__") || name.starts_with("plugin__") || CORE.contains(&name) || LATER.contains(&name)
}

/// Offered in full on every message.
pub(crate) fn core(name: &str) -> bool {
    name.starts_with("mcp__") || name.starts_with("plugin__") || CORE.contains(&name)
}

/// Found by a search, not offered until then.
pub(crate) fn later(name: &str) -> bool {
    LATER.contains(&name)
}

#[cfg(test)]
mod tests {
    use super::offered;

    #[test]
    fn everyday_tools_are_offered_and_the_rest_wait_to_be_found() {
        for name in ["delegate_task", "remember", "set_reminder", "stop_task", "tool_search"] {
            assert!(super::core(name), "{name}");
        }
        // his mail, calendar and sign-ins were registered on the front but never offered
        // "what am I watching?" had no tool to answer it (sandbox run)
        assert!(super::core("watch_list"));
        // "what have you picked up about me?" can be found and answered
        assert!(super::later("memory_review"));
        for name in
            ["google_connect", "connect_tool_server", "mail_search", "calendar_list", "mailbox_search", "home_turn_on"]
        {
            assert!(super::core(name), "{name}");
        }
        // "dim the bedroom": one home tool does lights, scenes, blinds, locks and media
        assert!(super::core("home_control"));
        for name in ["home_devices", "home_state", "home_set_temperature"] {
            assert!(super::later(name) && offered(name), "{name}");
        }
        // a calendar that is not Google is read and changed from the front
        for name in ["caldav_list", "caldav_manage"] {
            assert!(super::core(name), "{name}");
        }
        // "mail Priya the agenda": her address is looked up before anything is drafted
        assert!(super::core("contacts_find"));
        // a forwarded contact card can be saved, and a video link summarised
        assert!(super::core("contacts_save") && !super::core("video_captions"));
        // a file in his own mailbox can be saved as soon as it is read
        for name in ["mailbox_read", "mailbox_attachment"] {
            assert!(super::core(name), "{name}");
        }
        // "archive these newsletters" finds the tidy tools next to the mail ones
        for name in ["mail_tidy", "mailbox_tidy"] {
            assert!(super::later(name) && offered(name), "{name}");
        }
        for name in ["update_self", "memory_export", "recipe_save", "mail_send", "drive_search", "calendar_manage"] {
            assert!(!super::core(name) && super::later(name) && offered(name), "{name}");
        }
        for name in super::CORE.iter().chain(super::LATER) {
            assert!(!(super::CORE.contains(name) && super::LATER.contains(name)), "{name} is in both");
        }
    }

    /// Outlook is found by a search, so the schemas every message pays for
    /// stay where they were.
    #[test]
    fn outlook_waits_to_be_found() {
        for name in [
            "outlook_connect",
            "outlook_search",
            "outlook_read",
            "outlook_send",
            "outlook_tidy",
            "outlook_calendar",
            "outlook_calendar_manage",
        ] {
            assert!(super::later(name) && offered(name) && !super::core(name), "{name}");
        }
    }

    /// "find 30 minutes with Priya": free time on Outlook or CalDAV is found
    /// by a search, so what every message carries stays under its cap.
    #[test]
    fn a_time_to_meet_waits_to_be_found() {
        for name in ["outlook_free_time", "caldav_free_time"] {
            assert!(super::later(name) && offered(name) && !super::core(name), "{name}");
        }
    }

    /// "send me resume.pdf from my laptop", "what's using the CPU": found by a
    /// search, so the tools sent with every message stay under their cap.
    #[test]
    fn his_computer_tools_wait_to_be_found() {
        for name in ["pc_files", "pc_system"] {
            assert!(super::later(name) && offered(name) && !super::core(name), "{name}");
        }
    }

    /// "back up my College folder to Drive every night", "play some lofi",
    /// "connect Spotify": found by a search, so no message pays for them.
    #[test]
    fn backups_and_spotify_wait_to_be_found() {
        for name in ["pc_backup", "spotify", "spotify_connect"] {
            assert!(super::later(name) && offered(name) && !super::core(name), "{name}");
        }
    }

    /// "transcribe the lecture in my downloads": found by a search, so no
    /// message pays for its schema.
    #[test]
    fn a_recording_in_his_folder_can_be_transcribed_once_found() {
        assert!(super::later("transcribe") && offered("transcribe") && !super::core("transcribe"));
    }

    /// "log 5 km run", "chart my spending": found by a search, so the tools
    /// sent with every message stay under their cap.
    #[test]
    fn his_logs_and_charts_wait_to_be_found() {
        for name in ["personal_log", "make_chart"] {
            assert!(super::later(name) && offered(name) && !super::core(name), "{name}");
        }
    }

    /// "add milk to my shopping list", "save this to read later": found by a
    /// search, so the tools sent with every message stay under their cap.
    #[test]
    fn his_lists_wait_to_be_found() {
        assert!(super::later("lists") && offered("lists") && !super::core("lists"));
    }

    /// "follow the Rust blog", "write up this book": found by a search, so
    /// the schemas sent with every message stay under their cap.
    #[test]
    fn feeds_and_book_notes_wait_to_be_found() {
        for name in ["feeds", "book_notes"] {
            assert!(super::later(name) && offered(name) && !super::core(name), "{name}");
        }
    }

    /// "is my flight on time?", "where's my Amazon order?": found by a
    /// search, so the schemas sent with every message stay under their cap.
    #[test]
    fn trips_and_parcels_wait_to_be_found() {
        for name in ["trips", "parcels"] {
            assert!(super::later(name) && offered(name) && !super::core(name), "{name}");
        }
    }

    /// "what subscriptions am I paying for?", "give me a Sunday recap":
    /// found by a search, so the schemas sent with every message stay under
    /// their cap.
    #[test]
    fn bills_and_the_weekly_review_wait_to_be_found() {
        for name in ["bills", "weekly_review"] {
            assert!(super::later(name) && offered(name) && !super::core(name), "{name}");
        }
    }

    /// "share this with ravi@...", "add buy milk to my Google Tasks", "when is
    /// Priya's birthday?": found by a search, so no message pays for them.
    #[test]
    fn more_google_and_birthdays_wait_to_be_found() {
        for name in ["docs_edit", "drive_share", "drive_download", "google_tasks", "birthdays"] {
            assert!(super::later(name) && offered(name) && !super::core(name), "{name}");
        }
    }

    /// "connect Notion", "what PRs are waiting on me": found by a search, so
    /// no message pays for their schemas.
    #[test]
    fn apps_and_github_wait_to_be_found() {
        for name in ["add_tool_server", "remove_tool_server", "github", "github_comment", "github_watch"] {
            assert!(super::later(name) && offered(name) && !super::core(name), "{name}");
        }
    }

    #[test]
    fn a_file_he_sent_can_be_edited_from_the_chat() {
        for name in ["edit_word", "edit_excel", "edit_pdf", "edit_image"] {
            assert!(super::later(name) && offered(name), "{name}");
        }
    }

    #[test]
    fn the_front_dispatches_and_the_workers_do_the_work() {
        for name in ["delegate_task", "remember", "web_search", "mcp__notes__add"] {
            assert!(offered(name), "{name}");
        }
        for name in ["shell", "pdf", "edit_code", "set_setting", "watch_add"] {
            assert!(!offered(name), "{name}");
        }
    }
}
