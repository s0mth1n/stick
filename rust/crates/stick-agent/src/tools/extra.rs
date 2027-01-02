//! Single registration entry point wiring all extended tool modules
//! (`tools_everyday`, `tools_files`, `tools_google`, `tools_money`,
//! `tools_skills`) into `AgentShared` with minimal edits to `lib.rs`.

#![deny(unsafe_code)]

use crate::tools::ApprovalBroker;
use crate::tools_approval::ApprovalNonces;
use crate::tools_desktop;
use crate::tools_everyday::{self, ConfigAccess};
use crate::tools_files;
use crate::tools_google;
use crate::tools_home;
use crate::tools_memory;
use crate::tools_money::{self, ToolRunner};
use crate::tools_office_edit;
use crate::tools_skills;
use crate::{AgentShared, WeakAgentOps};
use async_trait::async_trait;
use serde_json::Value;
use std::sync::{Arc, Weak};
use stick_core::{Config, Tool, ToolContext, ToolError, ToolOutput};

struct WeakAgentCfg(Weak<AgentShared>);

impl ConfigAccess for WeakAgentCfg {
    fn get_config(&self) -> Option<Config> {
        let shared = self.0.upgrade()?;
        let g = shared.cfg_snapshot.lock().unwrap_or_else(|e| e.into_inner());
        g.clone()
    }

    fn set_config(&self, cfg: Config) {
        if let Some(shared) = self.0.upgrade() {
            *shared.cfg_snapshot.lock().unwrap_or_else(|e| e.into_inner()) = Some(cfg);
        }
    }
}

struct WeakAgentRunner(Weak<AgentShared>);

#[async_trait]
impl ToolRunner for WeakAgentRunner {
    async fn run_tool(&self, name: &str, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let Some(shared) = self.0.upgrade() else {
            return Err(ToolError::Failed("agent is shutting down".to_string()));
        };
        let reg = shared.front_tools.lock().unwrap_or_else(|e| e.into_inner()).clone();
        reg.dispatch(name, args, ctx).await
    }
}

/// Register all ported extended tools onto `front_tools` and `worker_tools`.
/// Safe to call from `Agent::new`, `rebind_ops`, and `with_config`.
/// Never holds more than one mutex lock at a time.
pub(crate) fn register(shared: &Arc<AgentShared>) {
    crate::tools_group::register(shared);
    crate::tools_owner::register(shared);
    crate::tools_code::register(shared);
    crate::tools_browser::register(shared);
    shared.front_tools.lock().unwrap_or_else(|e| e.into_inner()).register(Arc::new(
        crate::tools::RepeatCommandTool::new(
            shared.shell_config(),
            Arc::clone(&shared.store),
            Arc::new(crate::WeakAgentOps(Arc::downgrade(shared))),
        ),
    ));
    let broker: Arc<dyn ApprovalBroker> = Arc::new(WeakAgentOps(Arc::downgrade(shared)));
    let cfg_access: Arc<dyn ConfigAccess> = Arc::new(WeakAgentCfg(Arc::downgrade(shared)));
    let runner: Arc<dyn ToolRunner> = Arc::new(WeakAgentRunner(Arc::downgrade(shared)));
    let nonces = Arc::new(ApprovalNonces::new());
    let sh_cfg = shared.shell_config();
    let cfg_opt = shared.cfg_snapshot.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let tz = shared.timezone.clone();
    let data_dir = shared.store.data_dir().to_path_buf();
    tools_skills::seed_bundled(&data_dir);
    // His personal logs and charts, on the front and for jobs.
    crate::tools_log::register(shared, &nonces, &broker);
    // His named lists (shopping, packing, read later), kept as to-do projects.
    crate::tools_lists::register(shared, &nonces, &broker);
    // The feeds he follows, and what is new on them.
    crate::tools_feeds::register(shared);

    let google = tools_google::detect_google(&data_dir, cfg_opt.as_ref());
    let mailbox = tools_google::detect_mailbox(&data_dir, cfg_opt.as_ref());
    // A calendar on any CalDAV server, through the same guarded web client
    // the web tools use.
    let caldav = crate::tools_caldav::detect_caldav(&data_dir, cfg_opt.as_ref()).map(|acct| {
        let egress = match cfg_opt.as_ref() {
            Some(cfg) if !cfg.net_allow.is_empty() || !cfg.net_deny.is_empty() => {
                let policy = stick_web::netpolicy::Policy::new(cfg.net_allow.iter(), cfg.net_deny.iter()).with_env();
                stick_web::egress::Egress::system(policy).with_log(&data_dir)
            }
            _ => shared.web_runtime.egress.clone(),
        };
        stick_integrations::caldav::CalDav::new(acct, egress)
    });
    // His Microsoft account (Outlook mail, calendar, contacts), through the
    // same guarded web client.
    let outlook = {
        let egress = match cfg_opt.as_ref() {
            Some(cfg) if !cfg.net_allow.is_empty() || !cfg.net_deny.is_empty() => {
                let policy = stick_web::netpolicy::Policy::new(cfg.net_allow.iter(), cfg.net_deny.iter()).with_env();
                stick_web::egress::Egress::system(policy).with_log(&data_dir)
            }
            _ => shared.web_runtime.egress.clone(),
        };
        crate::tools_outlook::detect_outlook(&data_dir, cfg_opt.as_ref(), egress)
    };
    let outlook_kit = crate::tools_outlook::OutlookKit {
        ms: outlook.clone(),
        store: Arc::clone(&shared.store),
        clock: Arc::clone(&shared.clock),
        tz: tz.clone(),
        deny_cfg: shared.deny_cfg.clone(),
        nonces: Arc::clone(&nonces),
        broker: Some(Arc::clone(&broker)),
    };
    let gmail_on = google.is_connected;
    // Where a one-click unsubscribe is posted from: the same guarded web
    // client as the web tools, under his network policy.
    let unsub_net = {
        let egress = match cfg_opt.as_ref() {
            Some(cfg) if !cfg.net_allow.is_empty() || !cfg.net_deny.is_empty() => {
                let policy = stick_web::netpolicy::Policy::new(cfg.net_allow.iter(), cfg.net_deny.iter()).with_env();
                stick_web::egress::Egress::system(policy).with_log(&data_dir)
            }
            _ => shared.web_runtime.egress.clone(),
        };
        crate::tools_mailtidy::UnsubNet::new(Some(egress))
    };
    // Finding a person's address by name: his CardDAV address book, and the
    // people he wrote to in his sent Gmail or his own mailbox's Sent folder.
    let address_book;
    let contacts = {
        let book = crate::tools_contacts::detect_carddav(&data_dir, cfg_opt.as_ref()).map(|acct| {
            let egress = match cfg_opt.as_ref() {
                Some(cfg) if !cfg.net_allow.is_empty() || !cfg.net_deny.is_empty() => {
                    let policy =
                        stick_web::netpolicy::Policy::new(cfg.net_allow.iter(), cfg.net_deny.iter()).with_env();
                    stick_web::egress::Egress::system(policy).with_log(&data_dir)
                }
                _ => shared.web_runtime.egress.clone(),
            };
            stick_integrations::contacts::CardDav::new(acct, egress)
        });
        address_book = book.clone();
        crate::tools_contacts::ContactsFindTool::new(book, gmail_on.then(|| google.auth.clone()), mailbox.clone())
            .with_outlook(outlook.is_connected().then(|| outlook.clone()))
            .with_google_contacts(gmail_on.then(|| google.auth.clone()))
    };
    // Coming birthdays, from whichever of his contacts are connected.
    let birthday_sources = crate::tools_gmore::BirthdaySources {
        google: gmail_on.then(|| google.auth.clone()),
        book: address_book.clone(),
        outlook: outlook.is_connected().then(|| outlook.clone()),
        ..Default::default()
    };

    // His trips and parcels, read from whichever mail is connected.
    {
        let weak = Arc::downgrade(shared);
        let kit = crate::tools_itinerary::Kit::new(
            gmail_on.then(|| google.auth.clone()),
            mailbox.clone(),
            outlook.is_connected().then(|| outlook.clone()),
            Arc::clone(&shared.clock),
            &tz,
        )
        .with_web(shared.web_runtime.egress.clone())
        .with_browser(Arc::new(move || {
            weak.upgrade().and_then(|s| s.front_tools.lock().unwrap_or_else(|e| e.into_inner()).get("browser_open"))
        }));
        let mut front = shared.front_tools.lock().unwrap_or_else(|e| e.into_inner());
        for tool in crate::tools_itinerary::tools(kit) {
            front.register(tool);
        }
        // His bills and subscriptions, from the same mail, for tracking only.
        let bills = crate::tools_bills::Kit::new(
            gmail_on.then(|| google.auth.clone()),
            mailbox.clone(),
            outlook.is_connected().then(|| outlook.clone()),
            Arc::clone(&shared.clock),
            &tz,
        );
        for tool in crate::tools_bills::tools(bills) {
            front.register(tool);
        }
    }

    // His home devices, only when a hub is configured.
    let home = cfg_opt.as_ref().and_then(|cfg| {
        let token = std::env::var(&cfg.home_token_env).unwrap_or_default();
        let policy = stick_web::netpolicy::Policy::new(cfg.net_allow.iter(), cfg.net_deny.iter()).with_env();
        stick_integrations::home::Hub::new(&cfg.home_base_url, &token, cfg.home_entities.clone(), policy)
    });
    if let Some(hub) = home {
        let tools = tools_home::all(Arc::new(hub), &nonces, &broker, &shared.store);
        for registry in [&shared.front_tools, &shared.worker_tools] {
            let mut registry = registry.lock().unwrap_or_else(|e| e.into_inner());
            for tool in &tools {
                registry.register(Arc::clone(tool));
            }
        }
    }

    // A recording already in his folder, heard and written up.
    shared
        .front_tools
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .register(Arc::new(crate::recording::TranscribeTool::new(shared)));
    // A long document or book in his folder, written up in the background.
    shared
        .front_tools
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .register(Arc::new(crate::booknotes::BookNotesTool::new(shared)));

    // The screen of the computer Stick runs on, when it has one.
    let display = cfg_opt.as_ref().and_then(|cfg| {
        tools_desktop::screen_from(&cfg.desktop_display, &|k| std::env::var(k).ok(), &tools_desktop::on_path)
    });
    // His own files, only in the folders he named; and the computer itself
    // (processes, volume, lock, clipboard...) wherever the screen is worked.
    let folders = crate::tools_pc::Folders::new(cfg_opt.as_ref().map(|c| c.pc_folders.as_slice()).unwrap_or(&[]));
    let mut pc_tools: Vec<Arc<dyn Tool>> = Vec::new();
    if !folders.is_empty() {
        pc_tools.push(Arc::new(crate::tools_pc::PcFilesTool::new(
            folders.clone(),
            shared.deny_cfg.clone(),
            Arc::clone(&nonces),
            Arc::clone(&broker),
        )));
    }
    if display.is_some() {
        pc_tools.push(Arc::new(crate::tools_pc::PcSystemTool::new(
            stick_integrations::pc::Pc::new(),
            folders.clone(),
            shared.deny_cfg.clone(),
            Arc::clone(&nonces),
            Arc::clone(&broker),
        )));
    }
    // Backups of those folders, to a disk he names or his Drive.
    if !folders.is_empty() {
        let drive = google.is_connected.then(|| crate::tools_backup::DriveKit::new(google.auth.clone()));
        pc_tools.push(Arc::new(crate::tools_backup::PcBackupTool::new(
            folders.clone(),
            shared.deny_cfg.clone(),
            Arc::clone(&shared.store),
            Arc::clone(&shared.clock),
            tz.clone(),
            Arc::clone(&nonces),
            Arc::clone(&broker),
            drive,
        )));
    }
    for tool in &pc_tools {
        for registry in [&shared.front_tools, &shared.worker_tools] {
            registry.lock().unwrap_or_else(|e| e.into_inner()).register(Arc::clone(tool));
        }
    }
    if let Some(display) = display {
        let can_see = cfg_opt.as_ref().is_some_and(|c| c.providers.iter().any(|p| p.vision));
        let tool: Arc<dyn Tool> =
            Arc::new(tools_desktop::ComputerTool::new(display, can_see, Arc::clone(&nonces), Arc::clone(&broker)));
        for registry in [&shared.front_tools, &shared.worker_tools] {
            registry.lock().unwrap_or_else(|e| e.into_inner()).register(Arc::clone(&tool));
        }
    }

    // Group 1: Everyday
    let date_math: Arc<dyn Tool> = Arc::new(tools_everyday::DateMathTool::new(Arc::clone(&shared.clock), tz.clone()));
    let convert: Arc<dyn Tool> = Arc::new(tools_everyday::ConvertTool::new(Arc::clone(&shared.web_runtime)));
    let weather: Arc<dyn Tool> =
        Arc::new(tools_everyday::WeatherTool::new(Arc::clone(&shared.web_runtime)).with_timezone(&tz));
    let maps: Arc<dyn Tool> = Arc::new(tools_everyday::MapsTool::new(Arc::clone(&shared.web_runtime)));
    let video_captions: Arc<dyn Tool> =
        Arc::new(crate::tools_youtube::VideoCaptionsTool::new(shared.web_runtime.egress.clone()));
    let day_view = Arc::new(
        tools_everyday::DayViewTool::new(
            Arc::clone(&shared.store),
            Arc::clone(&shared.clock),
            tz.clone(),
            if google.is_connected { Some(google.auth.clone()) } else { None },
        )
        .with_other_calendars({
            // his CalDAV and Outlook calendars, as the morning brief finds them
            let weak = Arc::downgrade(shared);
            Arc::new(move || {
                weak.upgrade()
                    .map(|s| crate::ticks::calendar_tools(&s.front_tools.lock().unwrap_or_else(|e| e.into_inner())))
                    .unwrap_or_default()
            })
        }),
    );
    let schedule_task: Arc<dyn Tool> = Arc::new(tools_everyday::ScheduleTaskTool::new(
        Arc::clone(&shared.store),
        Arc::clone(&shared.clock),
        tz.clone(),
        Arc::clone(&nonces),
        Some(Arc::clone(&broker)),
    ));
    let manage_schedule = Arc::new(tools_everyday::ManageScheduleTool::new(
        Arc::clone(&shared.store),
        Arc::clone(&shared.clock),
        tz.clone(),
        Arc::clone(&nonces),
        Some(Arc::clone(&broker)),
    ));
    let set_setting = Arc::new(tools_everyday::SetSettingTool::new(
        Arc::clone(&shared.store),
        Arc::clone(&cfg_access),
        Arc::clone(&nonces),
        Some(Arc::clone(&broker)),
    ));
    let agent_settings =
        Arc::new(tools_everyday::AgentSettingsTool::new(Arc::clone(&shared.store), Arc::clone(&cfg_access)));
    let goal: Arc<dyn Tool> =
        Arc::new(tools_everyday::GoalTool::new(Arc::clone(&shared.store), Arc::clone(&shared.clock)));
    let react: Arc<dyn Tool> = Arc::new(tools_everyday::ReactTool::new(Arc::clone(&shared.channel)));

    // Group 2: Files & Documents
    let read_document: Arc<dyn Tool> = Arc::new(tools_files::ReadDocumentTool::new(shared.deny_cfg.clone()));
    let search_files: Arc<dyn Tool> = Arc::new(tools_files::SearchFilesTool::new(shared.deny_cfg.clone()));
    let documents: Arc<dyn Tool> = Arc::new(tools_files::DocumentsTool::new(Arc::clone(&shared.store)));
    let edit_document: Arc<dyn Tool> = Arc::new(tools_files::EditDocumentTool::new(shared.deny_cfg.clone()));
    let edit_word: Arc<dyn Tool> = Arc::new(tools_office_edit::EditWordTool::new(shared.deny_cfg.clone()));
    let edit_excel: Arc<dyn Tool> = Arc::new(tools_office_edit::EditExcelTool::new(shared.deny_cfg.clone()));
    let edit_pdf: Arc<dyn Tool> = Arc::new(tools_office_edit::EditPdfTool::new(shared.deny_cfg.clone()));
    let edit_image: Arc<dyn Tool> = Arc::new(crate::tools_photo_edit::EditImageTool::new(shared.deny_cfg.clone()));
    let restore_file: Arc<dyn Tool> = Arc::new(tools_files::RestoreFileTool::new(tz.clone()));
    let send_download: Arc<dyn Tool> = Arc::new(tools_files::SendDownloadTool);

    // Group 4: Money & Plans
    let read_receipt: Arc<dyn Tool> = Arc::new(tools_money::ReadReceiptTool(tools_money::ExpenseSheetTool::new(
        Arc::clone(&shared.store),
        Arc::clone(&shared.provider),
        shared.deny_cfg.clone(),
    )));
    let expense_sheet: Arc<dyn Tool> = Arc::new(tools_money::ExpenseSheetTool::new(
        Arc::clone(&shared.store),
        Arc::clone(&shared.provider),
        shared.deny_cfg.clone(),
    ));
    let expense_total: Arc<dyn Tool> = Arc::new(tools_money::ExpenseTotalTool::new(shared.deny_cfg.clone()));
    let receipt_currency: Arc<dyn Tool> =
        Arc::new(tools_money::ReceiptCurrencyTool::new(Arc::clone(&shared.store), shared.deny_cfg.clone()));
    let commitment =
        Arc::new(tools_money::CommitmentTool::new(Arc::clone(&shared.store), Arc::clone(&shared.clock), tz.clone()));
    let constraint = Arc::new(tools_money::ConstraintTool::new(Arc::clone(&shared.store), Arc::clone(&shared.clock)));
    let plan_update: Arc<dyn Tool> = Arc::new(tools_money::PlanUpdateTool::new(Arc::clone(&shared.store)));
    let recipe_save = Arc::new(tools_money::RecipeSaveTool::new(Arc::clone(&shared.store), Arc::clone(&shared.clock)));
    let recipe_run =
        Arc::new(tools_money::RecipeRunTool::new(Arc::clone(&shared.store), Arc::clone(&shared.clock), runner));
    let recipe_list = Arc::new(tools_money::RecipeListTool::new(Arc::clone(&shared.store)));

    // Group 5: Skills & Code Help
    let skill_read: Arc<dyn Tool> = Arc::new(tools_skills::SkillReadTool::new(Arc::clone(&shared.store)));
    let skill_save: Arc<dyn Tool> = Arc::new(tools_skills::SkillSaveTool);
    let skill_manage: Arc<dyn Tool> =
        Arc::new(tools_skills::SkillManageTool::new(Arc::clone(&nonces), Some(Arc::clone(&broker))));
    let edit_code: Arc<dyn Tool> =
        Arc::new(tools_skills::EditCodeTool::new(sh_cfg.clone(), Arc::clone(&nonces), Some(Arc::clone(&broker))));
    let edit_code_set: Arc<dyn Tool> =
        Arc::new(tools_skills::EditCodeSetTool::new(sh_cfg.clone(), Arc::clone(&nonces), Some(Arc::clone(&broker))));
    let verify: Arc<dyn Tool> =
        Arc::new(tools_skills::VerifyTool::new(sh_cfg, Arc::clone(&shared.store), Arc::clone(&shared.clock)));
    let command_history: Arc<dyn Tool> =
        Arc::new(tools_skills::CommandHistoryTool::new(Arc::clone(&shared.store), tz.clone()));

    let todo: Arc<dyn Tool> =
        Arc::new(crate::tools_todo::TodoTool::new(Arc::clone(&shared.store), Arc::clone(&shared.clock)));
    shared.front_tools.lock().unwrap_or_else(|e| e.into_inner()).register(todo);
    let update: Arc<dyn Tool> = Arc::new(
        crate::tools_update::UpdateTool::new(crate::tools_update::settings_dir(), Some(Arc::clone(&broker)))
            .with_jobs(Arc::clone(&shared.store)),
    );
    shared.front_tools.lock().unwrap_or_else(|e| e.into_inner()).register(update);

    // Register on front_tools.
    {
        let mut front = shared.front_tools.lock().unwrap_or_else(|e| e.into_inner());
        front.register(Arc::clone(&date_math));
        front.register(Arc::clone(&convert));
        front.register(Arc::clone(&weather));
        front.register(Arc::clone(&maps));
        front.register(Arc::clone(&video_captions));
        front.register(day_view);
        front.register(Arc::clone(&schedule_task));
        front.register(manage_schedule);
        front.register(set_setting);
        front.register(agent_settings);
        front.register(goal);
        front.register(Arc::clone(&react));

        front.register(Arc::clone(&read_document));
        front.register(Arc::clone(&search_files));
        front.register(Arc::clone(&documents));
        front.register(Arc::clone(&edit_document));
        front.register(Arc::clone(&edit_word));
        front.register(Arc::clone(&edit_excel));
        front.register(Arc::clone(&edit_pdf));
        front.register(Arc::clone(&edit_image));
        front.register(Arc::clone(&restore_file));
        front.register(Arc::clone(&send_download));

        front.register(Arc::clone(&read_receipt));
        front.register(Arc::clone(&expense_sheet));
        front.register(Arc::clone(&expense_total));
        front.register(Arc::clone(&receipt_currency));
        front.register(commitment);
        front.register(constraint);
        front.register(Arc::clone(&plan_update));
        front.register(recipe_save);
        front.register(recipe_run);
        front.register(recipe_list);

        front.register(Arc::clone(&skill_read));
        front.register(Arc::clone(&skill_save));
        front.register(Arc::clone(&skill_manage));
        front.register(Arc::clone(&edit_code));
        front.register(Arc::clone(&edit_code_set));
        front.register(Arc::clone(&verify));
        front.register(Arc::clone(&command_history));

        // Group 3: Google Workspace (ONLY when connected / client configured)
        if google.has_client {
            front.register(Arc::new(tools_google::GoogleConnectTool::new(google.auth.clone())));
        }
        if google.is_connected {
            let auth = google.auth;
            front.register(Arc::new(tools_google::MailSearchTool::new(auth.clone())));
            front.register(Arc::new(tools_google::LearnWritingTool::new(auth.clone())));
            front.register(Arc::new(tools_google::MailReadTool::new(auth.clone())));
            front.register(Arc::new(tools_google::MailAttachmentTool::new(auth.clone())));
            front.register(Arc::new(tools_google::MailDraftTool::new(auth.clone(), shared.deny_cfg.clone())));
            front.register(Arc::new(crate::tools_mailtidy::MailTidyTool::new(
                auth.clone(),
                Arc::clone(&nonces),
                Some(Arc::clone(&broker)),
                unsub_net.clone(),
            )));
            front.register(Arc::new(tools_google::MailSendTool::new(
                auth.clone(),
                Arc::clone(&shared.store),
                Arc::clone(&shared.clock),
                shared.deny_cfg.clone(),
                Arc::clone(&nonces),
                Some(Arc::clone(&broker)),
            )));
            front.register(Arc::new(tools_google::CalendarListTool::new(
                auth.clone(),
                Arc::clone(&shared.clock),
                tz.clone(),
            )));
            front.register(Arc::new(tools_google::CalendarFreebusyTool::new(auth.clone(), tz.clone())));
            front.register(Arc::new(tools_google::CalendarManageTool::new(
                auth.clone(),
                tz.clone(),
                Arc::clone(&nonces),
                Some(Arc::clone(&broker)),
            )));
            front.register(Arc::new(tools_google::DriveSearchTool::new(auth.clone())));
            front.register(Arc::new(tools_google::DriveListTool::new(auth.clone())));
            front.register(Arc::new(tools_google::DriveReadTool::new(auth.clone())));
            front.register(Arc::new(tools_google::DriveUploadTool::new(
                auth.clone(),
                shared.deny_cfg.clone(),
                Arc::clone(&nonces),
                Some(Arc::clone(&broker)),
            )));
            front.register(Arc::new(tools_google::DocsReadTool::new(auth.clone())));
            front.register(Arc::new(tools_google::DocsStructureTool::new(auth.clone())));
            front.register(Arc::new(tools_google::DocsCreateTool::new(
                auth.clone(),
                Arc::clone(&nonces),
                Some(Arc::clone(&broker)),
            )));
            // Docs edits, Drive shares and downloads, and his Google Tasks.
            for tool in crate::tools_gmore::google_tools(&auth, &nonces, &broker) {
                front.register(tool);
            }
            front.register(Arc::new(tools_google::SheetReadTool::new(auth.clone())));
            front.register(Arc::new(tools_google::SheetCreateTool::new(
                auth.clone(),
                Arc::clone(&nonces),
                Some(Arc::clone(&broker)),
            )));
            front.register(Arc::new(tools_google::SheetUpdateTool::new(
                auth,
                Arc::clone(&nonces),
                Some(Arc::clone(&broker)),
            )));
        }
        // His Microsoft account: connecting is always offered; the mail and
        // calendar tools come on once he is connected, at start or the
        // moment the sign-in finishes.
        {
            let on_connected = crate::tools_outlook::registering_hook(Arc::downgrade(shared), outlook_kit.clone());
            front.register(Arc::new(crate::tools_outlook::OutlookConnectTool::new(outlook.clone(), on_connected)));
            if outlook.is_connected() {
                for t in outlook_kit.connected_tools() {
                    front.register(t);
                }
            }
        }
        // His Spotify: connecting is always offered; playing, searching and
        // his playlists come on once he is connected, at start or the moment
        // the sign-in finishes. The client id is his own app's.
        {
            let client_id = crate::tools_google::env_map_with_cfg(cfg_opt.as_ref())
                .get(stick_integrations::spotify::CLIENT_ID_ENV)
                .cloned()
                .unwrap_or_default();
            let sp =
                stick_integrations::spotify::Spotify::new(&client_id, &data_dir, shared.web_runtime.egress.clone());
            let on_connected = crate::tools_spotify::registering_hook(
                Arc::downgrade(shared),
                sp.clone(),
                Arc::clone(&nonces),
                Arc::clone(&broker),
            );
            if sp.has_client() && sp.is_connected() {
                front.register(Arc::new(crate::tools_spotify::SpotifyTool::new(
                    sp.clone(),
                    Arc::clone(&nonces),
                    Arc::clone(&broker),
                )));
            }
            front.register(Arc::new(crate::tools_spotify::SpotifyConnectTool::new(sp, on_connected)));
        }
        // Looking a person up by name (ONLY when a source is there).
        if contacts.has_source() {
            front.register(Arc::new(contacts));
        }
        if birthday_sources.any() {
            front.register(Arc::new(crate::tools_gmore::BirthdaysTool::new(
                birthday_sources,
                Arc::clone(&shared.clock),
                tz.clone(),
            )));
        }
        // Saving a person to his address book, after his tap (ONLY with one).
        if let Some(book) = address_book {
            front.register(Arc::new(crate::tools_contacts::ContactsSaveTool::new(
                book,
                Arc::clone(&nonces),
                Some(Arc::clone(&broker)),
            )));
        }
        // His CalDAV calendar (ONLY when configured).
        if let Some(cal) = caldav {
            front.register(Arc::new(crate::tools_caldav::CalDavListTool::new(
                cal.clone(),
                Arc::clone(&shared.clock),
                tz.clone(),
            )));
            front.register(Arc::new(crate::tools_caldav::CalDavFreeTimeTool::new(
                cal.clone(),
                Arc::clone(&shared.clock),
                tz.clone(),
                Some(Arc::clone(&shared.store)),
            )));
            front.register(Arc::new(crate::tools_caldav::CalDavManageTool::new(
                cal,
                Arc::clone(&shared.clock),
                tz.clone(),
                Arc::clone(&nonces),
                Some(Arc::clone(&broker)),
            )));
        }
        // Group 3: Loopback IMAP/SMTP mailbox (ONLY when configured & loopback)
        if let Some(acct) = mailbox {
            if !gmail_on {
                front.register(Arc::new(tools_google::LearnWritingTool::from_mailbox(acct.clone())));
            }
            front.register(Arc::new(tools_google::MailboxSearchTool::new(acct.clone())));
            front.register(Arc::new(tools_google::MailboxReadTool::new(acct.clone())));
            front.register(Arc::new(tools_google::MailboxAttachmentTool::new(acct.clone())));
            front.register(Arc::new(crate::tools_mailtidy::MailboxTidyTool::new(
                acct.clone(),
                Arc::clone(&nonces),
                Some(Arc::clone(&broker)),
                unsub_net,
            )));
            front.register(Arc::new(tools_google::MailboxSendTool::new(
                acct,
                Arc::clone(&shared.store),
                Arc::clone(&shared.clock),
                shared.deny_cfg.clone(),
                nonces,
                Some(broker),
            )));
        }
    }

    // Register worker-eligible tools on worker_tools.
    {
        let mut worker = shared.worker_tools.lock().unwrap_or_else(|e| e.into_inner());
        worker.register(date_math);
        worker.register(convert);
        worker.register(weather);
        worker.register(video_captions);
        worker.register(maps);
        worker.register(schedule_task);
        worker.register(react);

        worker.register(read_document);
        worker.register(search_files);
        worker.register(documents);
        worker.register(edit_document);
        worker.register(edit_word);
        worker.register(edit_excel);
        worker.register(edit_pdf);
        worker.register(edit_image);
        worker.register(restore_file);
        worker.register(send_download);

        worker.register(read_receipt);
        worker.register(expense_sheet);
        worker.register(expense_total);
        worker.register(receipt_currency);
        worker.register(plan_update);

        worker.register(skill_read);
        worker.register(skill_save);
        worker.register(skill_manage);
        worker.register(edit_code);
        worker.register(edit_code_set);
        worker.register(verify);
        worker.register(command_history);
    }

    tools_memory::register(shared);
    crate::tools_send::register(shared);
    crate::tables::register(shared);
    crate::tools_search::register(shared);
    crate::tools_import::register(shared);
    crate::groupchat::register(shared);
    // adding apps from the chat; GitHub's own tools once his key is saved
    crate::tools_apps::register(shared);
    crate::tools_github::register(shared);
}
