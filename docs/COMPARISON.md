# Stick and other open-source agents

Written 2026-12-26 for the Rust version, memory rows measured again on 27 December. The version of this page that measured the Python program, with its long notes per row, is `docs/COMPARISON.md` on the `python-final` branch.

## How to read it

- The question for each row is the one in [VISION.md](VISION.md): does Stick handle this situation from plain words? A peer's command shows that people hit the situation, not that Stick needs the command.
- **Built** and **Partial** rows name the test that fails when the behaviour breaks. `cargo test` also checks that every test named here exists, so a row cannot outlive its proof.
- The tests run against fake models and fake services. They prove what the code does with an answer, not that a given provider, Google, Meta or Home Assistant behaves that way today.
- The **Elsewhere** column is carried over from readings of those projects made between 9 and 19 December 2026. They were not read again for this page.
- There is no score. The old weighted score measured the Python code and does not carry over.

## Where it stands

**124 rows: 114 built, 1 partial, 1 not built, 8 left out on purpose.** The Python program had 140 tools; Rust has all but three, which nothing needed (`messaging_admin`, `project_score`, `use_toolsets`).

Where Stick is strong for its job: free model tiers (pacing, racing, failover), honest reports, approvals that are real controls, secrets kept from the model, and one small process.

Where others are clearly ahead: reach (channels, native model protocols), the depth of skills, and memory scores, and published evals on live models.

## Memory, measured

Two public long-memory test sets, on 27 December. First, search alone: how often a conversation holding the answer is among the first five found.

| Search | LongMemEval-S (470 questions) | LoCoMo (1536 questions) |
|---|---|---|
| Keyword search, as it was on 26 December | 81% | 76% |
| Now, by words only | 96% | 90% |
| Now, by words and meaning | 97% | 90% |

Second, what matters more: whether the answer comes out right. On every fourth LongMemEval question (118), the recalled lines were given to a free Nemotron 120B in one call with no tools, and the same model graded the answers: **80 of 118 right, 68%**. Every turn holding the answer had reached the prompt for 73% of them. It was weakest on advice that should follow his tastes (1 of 8) and on questions that need several old conversations at once (15 of 30).

The same 118 were then put to the whole agent, with its own prompt and tools: **78 right, 66%**. Reading the misses showed Stick's own honesty check replacing right answers about his past with "I have not checked it … that needs a live page". After fixing that, the other 33 misses (those that were not about taste) were asked again of both builds: each got 11 right, so a second try alone moves the score this much and the fix cannot be seen in the total. It can be seen in the replies: of five the old build had replaced, the new one answered three correctly. A line in the prompt asking for advice to fit him was also tried on all 30 taste questions: 6 right with it, 9 without, so it was taken out. The model answering and grading is small and free, so expect these numbers to differ with another.

Nod, Mem0, Supermemory and Hindsight report 93 to 95% on LongMemEval. Those are their own figures, on all the questions, with other models and graders, so they are not a like-for-like comparison, but nothing here shows Stick's memory is as good as theirs. The ranking settings were chosen on every second question and checked on the rest. How to run the search part: `rust/crates/stick-store/examples/recall_bench.rs`.

## Next gaps, most useful first

Checked again on 29 December against Hermes Agent 1.1.0 to 1.1.2 (23 to 27 December), Nod and OpenMausBot, from their release notes and pages. Rows 148 to 152 come from that. nanobot and Hermes Agent were also run on the side-by-side's nine asks with the same free model: on that small model Stick did best (6.5 of 9, against 4 for nanobot and 2 for Hermes Agent), which says little about strong models; see the end of `docs/SIDE-BY-SIDE.md`. Nod and OpenMausBot could not be run that way.

| Gap | Why it matters | Read first |
|---|---|---|
| Questions needing several old conversations, and advice from his tastes (row 18) | The weakest results in the measurement above. Since 28 December an ask for advice looks up his old chats first, and a question about his past that saved facts miss gets a deeper search of the old chats. On a small free model with no key (Qwen2.5 3B, made-up cases): past questions 4 of 4 with the deeper search in three runs, against 2 to 3 of 4 without; advice 0 to 1 of 6 with or without the look-up, so the advice look-up is not shown to help on a model that small. Not yet measured on a bigger model or the public test set | Hindsight, MemMachine |
| Scored runs on bigger live models (row 107) | A small free model now runs behaviour checks on every GitHub run; a bigger one needs a key, left for now by his choice | Nod's evals |

## Features

### Conversation

| # | Feature | Stick | Note | Proof | Elsewhere |
|---|---|---|---|---|---|
| 1 | One endless chat with a rolling summary | Built | Codes and figures a summary drops are put back by code | `test_v32_compaction_preserves_owner_words_across_passes_and_falls_back` `a_code_the_summary_lost_is_put_back` | Hermes: iterative summary with a protected head and a token-budget tail |
| 2 | Fitting a long job into a small context window | Built | Long output is cut head and tail; older steps are summarised as the job nears the model's window; a request refused as too long is folded and sent again | `the_configured_window_is_the_one_jobs_are_fitted_to` `elides_head_and_middle_and_detects_marker` `a_request_refused_as_too_long_is_folded_and_sent_again` | Hermes trims harder, with a protected head and tail |
| 3 | A thought sent as several messages, or a photo album, is one ask | Built | Albums, forwards, cut pastes and lines that queue up are answered once. While it is idle a message waits a second for a next line, longer when it trails off | `a_thought_sent_in_pieces_gets_one_reply` `a_handful_of_forwards_gets_one_reply` `the_pictures_of_an_album_go_to_the_model_together` `two_lines_typed_a_moment_apart_while_idle_get_one_reply` | Hermes merges bursts and albums |
| 4 | Reactions and a sign the message landed | Built |  | `only_a_bare_ping_or_thanks_is_answered_by_a_reaction` `a_denied_win_is_not_celebrated` | Hermes reaction plus typing keepalive |
| 5 | Chat keeps answering while work runs | Built |  | `a_short_question_is_answered_while_a_long_turn_runs` `a_second_request_that_needs_a_tool_does_not_wait_for_the_long_one` | Hermes, nanobot, IronClaw have the same |
| 6 | Steering a running job in plain words | Built |  | `test_v24_v25_steer_overlap_split_and_same_turn_fold` `test_v26_redirect_stops_old_and_starts_new_confirms_both` | Hermes, nanobot (with commands) |
| 7 | Immediate stop | Built | Typed or spoken | `test_v52_stop_cancels_live_worker_targeted_stop_and_ambiguous_question` `a_spoken_stop_does_not_wait_for_the_running_turn_v52` | Hermes |
| 8 | Slash commands | Left out | By design: only /start and /help | `test_v91_slash_words_are_plain_text_not_commands` | Hermes has dozens |
| 9 | His voice rules | Built | `SOUL.md` | `his_voice_rules_in_soul_md_reach_the_model` | Hermes SOUL.md, AstrBot personas |
| 10 | Prompt carries the rules, the date and his notes | Built |  | `the_front_prompt_carries_the_rules_the_date_and_his_notes` | Hermes, OpenClaw |
| 11 | Explicit prompt-cache markers | Built | On Claude: tools, instructions and the conversation. Others cache by prefix on their own | `a_tool_step_goes_back_to_claude_with_its_thinking` | Hermes, OpenClaw |
| 12 | Streaming replies into the chat | Left out | One whole answer in chat; the app gets the text as it lands | `appapi_message_probe_dedupe_sse_deltas_and_whole_telegram` | Hermes, OpenClaw edit a live message |
| 13 | Sessions, side chats, rename, resume | Left out | One conversation | `test_v03_one_conversation_no_sessions_profiles_or_modes` | Hermes, Agent Zero |
| 152 | Several bots as chat contacts, each with its own model and role | Left out | One assistant in one conversation; background jobs do the splitting | `test_v03_one_conversation_no_sessions_profiles_or_modes` | OpenMausBot runs a team of bots in channels, through installed coding CLIs |

### Memory

| # | Feature | Stick | Note | Proof | Elsewhere |
|---|---|---|---|---|---|
| 14 | Facts with a status and a source | Built | Only his own words confirm a fact | `test_v49_v50_six_result_word_gates_and_tentative_trust_mark` `only_his_own_words_ground_a_proposal` | Nod is the closest design |
| 15 | Saying it twice does not store it twice | Built |  | `a_bare_restatement_adds_no_row` `another_wording_of_a_saved_fact_is_the_same` | ZeroClaw token-set dedupe |
| 16 | A changed fact replaces the old one, which is kept as history | Built | By rules, no model call; a change worded unlike the old fact can still leave both | `a_changed_fact_replaces_the_old_one` `two_things_that_are_both_true_are_both_kept` | ZeroClaw conflict marking; Zep bi-temporal |
| 17 | Remembering from what he says, without being asked | Built | Questions and passwords are not stored | `test_v36_tag_question_never_writes_via_auto_remember` `a_password_said_in_passing_is_never_kept` | Hermes forks a review after every turn |
| 18 | Recall | Built | Saved facts by full-text; a light model picks when there are many. Earlier conversation by words and, with a small local model, by meaning, put in front of the model each turn. An ask for advice first looks up what he said in old chats about his own tastes, gear and plans, and the advice is told to follow them. A question about his own past that no saved fact answers sends a light model through the old chats, up to three searches, and its findings go in front of the main model. A question that gathers from several days ("how many times", "in total") gets his best line from each day first | `something_said_long_ago_reaches_the_chat_prompt` `a_gathering_question_is_told_what_was_said_on_each_day` `advice_is_shaped_by_what_he_said_in_old_chats` `a_question_about_his_past_gets_a_deeper_search_of_old_chats` `with_a_model_a_puppy_answers_a_question_about_a_dog` `recall_on_the_fixed_set` | OpenMausBot recalls before every turn; Hindsight fuses four searches |
| 19 | Relative dates stay right later | Built |  | `a_relative_date_is_pinned_and_a_second_weekday_is_not_a_correction` | Not seen tested elsewhere |
| 20 | Nightly consolidation that must quote its source | Built |  | `dream_parse_and_apply_evidence_gate_and_fold_and_recovery` `the_night_pass_runs_once_a_day_after_three` | nanobot dream; Hermes curator |
| 21 | Memory as readable pages with history | Built | Markdown pages per person and topic. Each overwrite keeps the page as it was (20 versions), one can be put back after his tap, and forgetting reaches the old versions too | `vault_slug_render_parse_write_facts_search_scrub_archive` `a_page_keeps_its_earlier_versions_and_one_can_be_put_back` `a_memory_page_is_put_back_after_his_tap` | nanobot commits every consolidation to git |
| 22 | Memory files he can read and edit | Built | With earlier versions | `memfiles_write_read_backup_versions_restore_forget_and_prompt` | Hermes MEMORY.md |
| 23 | Forget that stays forgotten | Built | Gone from saved facts, from search of past chat, from the running summary and from the chat's own record, restarts included; each sentence that held it becomes "[forgotten]" | `a_forgotten_thing_is_not_brought_back` `a_forgotten_thing_stays_forgotten_after_a_restart` `a_forgotten_thing_leaves_the_running_summary_and_the_last_messages` | Hermes tombstones |
| 24 | Secrets are never stored or echoed | Built |  | `a_pasted_key_is_never_stored` `secret_screening_matches_python_rules` | ZeroClaw and IronClaw leak detectors |
| 25 | A small profile always in front | Built | His saved preferences (up to 30) are in every chat turn too, so advice follows his tastes when the ask shares no word with them | `memory_update_appends_and_respects_the_cap_and_refuses_secrets` `a_month_of_chats_is_remembered_right_at_the_end` | Letta core memory |
| 26 | Standing rules and promises | Built |  | `commitment_constraint_plan_and_recipes_work` | No direct equivalent found |
| 27 | Search of old chat | Built | Each hit is dated | `something_said_long_ago_is_found_with_its_date_and_the_reply` `an_older_database_is_indexed_when_opened` | Hermes session search |
| 28 | Memory checks its own recall | Built | Each night 20 kept facts, a different 20 each time, are asked for by their own words; one missing from the search index is put back, and the result is kept | `recall_checks_itself_and_puts_back_a_fact_the_index_lost` | IronClaw and Agent Zero have probes |
| 30 | Importing a WhatsApp chat export | Built | Kept unconfirmed until he agrees | `both_export_styles_parse_and_odd_lines_do_not_fail` `a_chat_export_is_read_after_his_tap_and_kept_unconfirmed` | Others import from rival agents |
| 151 | Looking over what it learned before it is kept | Built | Facts from his own words are kept at once; the rest wait unconfirmed, and asked what it picked up about him it lists them, newest first, for him to keep or drop. Only his own words in that message keep or drop one | `what_it_picked_up_is_listed_and_kept_or_dropped_only_on_his_words` `a_fact_he_says_is_right_is_kept_and_a_forward_keeps_nothing` | Hermes 1.1.2 review dialog; Nod lets him inspect and edit in Settings |

### Jobs and reports

| # | Feature | Stick | Note | Proof | Elsewhere |
|---|---|---|---|---|---|
| 31 | Background jobs, several at once | Built |  | `test_v18_v19_v20_v21_v22_parallel_workers_ack_status_and_one_delivery` | Hermes delegate with depth and child limits |
| 32 | Parallel jobs share what they find | Built |  | `siblings_share_findings_and_keep_their_own_status` | Hermes kanban |
| 33 | A report says done, partly or blocked | Built |  | `test_v70_out_of_steps_writes_final_report_and_fallback` `honesty_status_failed_can_do_and_compare_title` | nanobot passes the runner's own end state |
| 34 | Jobs survive a restart | Built |  | `jobs_cut_off_by_a_restart_are_resumed_or_said_v63` `a_job_cut_in_its_first_step_has_something_to_resume_from_v63` | OpenClaw, Hermes, IronClaw |
| 35 | Status, retry, list, stop | Built |  | `retry_runs_only_the_jobs_the_last_line_offered` `test_v23_stuck_or_waiting_says_so_with_cause` | Hermes, nanobot |
| 36 | Done only when something was done | Built |  | `test_v12_v13_v14_empty_done_and_promise_bounce_once_then_fallback` `saved_or_done_with_no_tool_run_is_not_passed_on` | Hermes, ZeroClaw procedures |
| 37 | Jobs that start their own jobs | Left out | One level on purpose, for a small box |  | Hermes orchestrator mode |
| 145 | A long job says it is still going | Built | After 15 minutes and after an hour | `a_long_job_says_it_is_still_going` | Not measured |
| 146 | Three refusals in a row stop the job | Built |  | `three_refusals_in_a_row_stop_the_job` | Not measured |

### Time and triggers

| # | Feature | Stick | Note | Proof | Elsewhere |
|---|---|---|---|---|---|
| 38 | One-off reminders in his time zone | Built | If the model only talks about a plain reminder, it is set from his words | `parses_plain_word_schedules_and_reminders` `a_reminder_the_model_only_talked_about_is_written` | Hermes, nanobot cron |
| 39 | Repeating schedules in plain words | Built |  | `cron_names_aliases_clamping_dst_and_cadence_words` | Hermes, NanoClaw, IronClaw |
| 40 | A slot missed while down is handled | Built |  | `clockskew_and_backonline_behaviors` `a_reminder_still_fires_after_the_clock_moves_and_the_upkeep_waits` | Hermes missed-run handling |
| 41 | Listing, moving, cancelling | Built |  | `manage_schedule_moves_and_cancels_one_off_reminders` `manage_schedule_refuses_workers_and_cards_delete` | Hermes, NullClaw |
| 42 | Watching a page or topic | Built | Speaks only on a real change | `watches_noise_mask_rule_trigger_and_stop_by_words` | changedetection.io goes much further |
| 43 | Checking in on its own, with quiet hours | Built |  | `heartbeat_and_brief_behaviors` `quiet_hours_hold_flush_urgent_and_missing_clock` | OpenClaw, IronClaw heartbeat |
| 44 | Long goals worked over days | Built |  | `goals_and_checkpoint_v63` `keep_at_it_is_started_and_stopped_in_chat_v63` | Hermes, nanobot |
| 45 | Open promises and follow-ups | Built |  | `person_due_and_done` | Hermes todo and kanban |
| 46 | Signed inbound webhooks | Built | Off until a secret is set | `only_a_signed_fresh_new_delivery_starts_a_job` | Hermes |
| 148 | Offering a reminder for a deadline he mentions | Built | "My rent is due on the 5th" gets "Should I remind you before then?" when the turn set nothing; nothing is set until he says yes. English word patterns | `a_deadline_he_mentions_gets_an_offer_of_a_reminder_and_nothing_set` | Hermes 1.1 suggests scheduled jobs from what he mentions, saved only on approval; Nod prepares work on its own |
| 149 | Offering a schedule for a task he keeps asking for | Built | The same short ask at about the same hour on two earlier days gets one offer to send it every day; nothing is set until he says yes. Only the same words count | `the_same_ask_on_three_days_gets_one_offer_to_send_it_daily` | Hermes 1.1.2 offers to schedule a task worth repeating |

### Approvals and security

| # | Feature | Stick | Note | Proof | Elsewhere |
|---|---|---|---|---|---|
| 47 | Approval cards with standing permission | Built |  | `test_approval_cards_standing_rules_secondfactor_and_revoke` | Hermes, ZeroClaw, goose |
| 48 | Judging a shell command before it runs | Built |  | `corpus_cases_match_verdict_rule_and_reason_tokens` `tiers_and_modes` | OpenHands and Hermes guards |
| 150 | Allow, ask or deny per tool, down to one recipient | Built | Tools and paths can be switched off, an approval card can become a standing allow, and "always ask me before X" in plain words holds six everyday kinds of step for his yes. Not per recipient | `test_approval_cards_standing_rules_secondfactor_and_revoke` `a_step_he_asked_to_be_asked_about_waits_for_his_yes` | Hermes 1.1 `approvals.tools` per tool, recipient or action |
| 49 | Shell confinement | Built | Needs bubblewrap, landlock or firejail on the box; without one, risky commands are refused or wait for his approval | `test_v30_shell_sandbox_enforcement_is_never_deferred` | NullClaw, nanobot |
| 50 | Secrets the model never sees | Built |  | `browser_secrets_fill_only_on_allowed_origin_never_leak_and_block_screenshots` `the_store_is_encrypted_and_an_unreadable_one_is_never_lost` | ZeroClaw capability interface; Nod |
| 51 | Injection screening | Built |  | `redteam_core_attacks_and_emoji_conjunct_safety` `owner_loads_while_product_and_project_refuse_injection` | Hermes, IronClaw |
| 52 | Secrets redacted on the way out | Built |  | `secrets_do_not_leave_by_any_redaction_path` `a_key_in_a_jobs_answer_is_neither_sent_nor_kept` | ZeroClaw entropy detector |
| 53 | No reaching private network addresses | Built |  | `metadata_private_and_mapped_addresses` `a_redirect_to_the_metadata_address_is_refused_and_never_fetched` | OpenClaw, IronClaw, Hermes |
| 54 | Only the owner, paired by code | Built |  | `a_fresh_install_is_paired_and_set_up_from_the_chat` `many_guessers_burn_the_code` | Hermes, OpenClaw, ZeroClaw |
| 55 | Records he can ask about | Built |  | `a_chat_change_is_logged_and_named_when_he_asks_why` `why_is_answered_from_the_records` | ZeroClaw, NullClaw audit |
| 56 | A second factor for what cannot be undone | Built | Authenticator code on a one-time page | `consent_secondfactor_and_vaultgate_enforce_fail_closed_rules` `no_authenticator_refuses_and_says_so` | ZeroClaw OTP and WebAuthn |
| 57 | Sandboxed WASM tools | Built |  | `a_module_runs_and_returns_its_value` `a_module_that_wants_more_than_a_log_line_is_refused_by_name` `a_module_cannot_take_all_the_memory` | IronClaw, Moltis |
| 58 | Paths it may never touch | Built |  | `denies_ssh_data_private_files_and_allows_out_and_sibling` | NullClaw, Moltis |
| 59 | Checking what a tool call sends out | Built |  | `domain_url_upload_and_inspect` `netpolicy_and_egress_guard_destinations_ssrf_and_log` | goose egress inspector |
| 60 | Keys kept away from commands | Built | Stripped from a command's environment. A command that needs a key sends its request through a gateway on the box, writing `{{secret:NAME}}` where the key goes; the key is put in only for the site it is saved for, public sites only, and blanked out of the answer | `test_shell_env_scrub_reroute_timeout_and_stop_gen` `a_command_uses_a_key_through_the_gateway_without_ever_seeing_it` `a_command_with_the_network_is_told_where_the_gateway_is_and_one_without_is_not` | NanoClaw credential gateway |
| 132 | Outside text cannot pose as instructions | Built |  | `forwarded_words_are_handed_over_as_someone_elses` `search_files_reports_total_and_omitted_and_wraps_untrusted` | Hermes, IronClaw |

### Tools

| # | Feature | Stick | Note | Proof | Elsewhere |
|---|---|---|---|---|---|
| 61 | The chat model sees only what it needs | Built |  | `the_front_dispatches_and_the_workers_do_the_work` | Hermes tool search |
| 63 | MCP client | Built | A new server's tools wait for his approval | `agent_wires_mcp_approvals_standing_rules_secrets_dead_server_and_shutdown` | Hermes, OpenClaw |
| 147 | Hosted tool servers that need a sign-in | Built | He asks for it in plain words and gets a link; after signing in he pastes back the address his browser landed on. The server's sign-in is found from its own metadata, Stick registers itself, the code is traded with a PKCE check, and the token is kept in the secret store and refreshed when it runs out | `a_hosted_server_behind_a_sign_in_is_connected_from_a_pasted_address` `he_signs_in_to_a_hosted_tool_server_from_the_chat_and_its_tools_appear` | goose, nanobot, OpenMausBot |
| 64 | Lending tools to another agent over MCP | Built | Read-only tools, off by default | `only_the_token_gets_in_and_a_web_page_never_does` `only_named_read_only_tools_are_lent_and_lines_become_spans` | Hermes, OpenClaw, goose |
| 65 | Web search with fallbacks | Built | Works with no key | `failover_order_and_cooldown` `the_keyless_engine_layer_answers_and_cools_a_dead_engine` | Hermes; most others need a key |
| 66 | Reading a page | Built | A link he asks about is read before the model answers | `the_article_is_read_and_the_chrome_is_gone` `a_linked_page_is_read_before_the_model_answers` | Hermes |
| 67 | Documents in and out (PDF, Word, Excel, slides) | Built |  | `docs_pdf_xlsx_pptx_roundtrip_and_docedit` `edit_document_appends_slide_to_pptx` | Hermes, Agent Zero |
| 68 | Skills it writes and reuses | Built |  | `skills_save_read_manage_and_lint_secrets` `real_work_is_drafted_once_and_trivial_work_is_not` | Hermes skills hub is far larger |
| 69 | Browser | Built | Needs Chromium on the box | `browser_registers_all_21_tools_and_blocks_ssrf_redirects_and_consent` `browser_tabs_downloads_links_and_low_ram_guard` | Hermes, OpenClaw go further |
| 70 | Phone and desktop control | Left out | His decision | `test_v08_no_phone_or_desktop_control_tools_in_live_agent` | Mika, OpenClaw nodes |
| 71 | Running and editing code | Built |  | `test_codepatch_editset_checkpoints_and_codeexec` `a_script_runs_on_a_copy_and_a_broken_one_stops_at_three` | Hermes has Docker and remote backends |
| 72 | Image generation and reading pictures | Built | Needs a provider that does it | `image_generate_writes_file_waits_on_limit_and_refuses_empty` `a_refused_picture_is_taken_out_and_the_call_retried` | Hermes, nanobot |
| 73 | Voice notes in and out | Built | Through a Groq, OpenAI or compatible endpoint, or on Stick's own computer with no service: whisper.cpp hears, espeak-ng or Piper speaks | `a_voice_note_is_shown_back_read_in_latin_and_answered_by_voice` `a_long_voice_note_is_heard_in_pieces` `a_voice_note_is_heard_on_this_computer_with_no_service_or_key` `a_reply_is_spoken_on_this_computer_with_no_service_or_key` | Hermes streams speech; Iva uses Deepgram |
| 74 | Mail, calendar, drive, docs | Built | Google sign-in, or any IMAP mailbox | `google_workspace_units_and_loopback_mocks` `imap_read_only_invariants_rfc2047_and_approval_gate` `mutating_google_tools_require_approval_card_before_sending` | OpenClaw, Iva |
| 75 | Plugins and lifecycle hooks | Built | His own commands run before a tool (and can stop it), after it, and when a message arrives, set in `hooks:`; MCP and WASM remain the ways to add tools | `a_check_he_set_up_stops_a_tool_before_it_writes_anything` `a_hook_sees_no_keys_neither_from_the_environment_nor_in_what_it_is_sent` | OpenClaw, Hermes, Claude Code |
| 76 | Undoing a file change | Built |  | `what_a_job_changed_can_be_undone` `restore_file_guards_external_edits_and_send_download_rejects_traversal` | Hermes checkpoints |
| 77 | Todos and a board | Built | The board is in the app | `a_todo_can_be_added_and_finished_from_the_chat` | Hermes kanban |
| 78 | Questions about his own documents | Built |  | `read_document_and_documents_grounding_work` `named_doc_warns_when_silent_and_marks_other_file` | AstrBot knowledge base |
| 79 | Agent-to-agent protocols | Built | Stick asks other agents he lists in `agents:` over A2A (v0.3 and v1.0), waits for their task and keeps their answer as data; with the app API on, agents holding his app token can ask Stick at `/a2a`, and its card is at `/.well-known/agent-card.json` | `stick_asks_another_agent_and_waits_for_its_answer` `a_newer_agent_is_reached_with_the_new_method_and_its_words_stay_data` `another_agent_asks_stick_over_a2a_and_gets_its_reply` | goose ACP, NullClaw A2A |
| 80 | Saved workflows with parameters | Built |  | `commitment_constraint_plan_and_recipes_work` | goose recipes |
| 81 | Home devices (Home Assistant) | Built | Listed devices only, each change after his tap | `reads_and_writes_only_what_is_configured` `a_home_device_changes_only_after_his_tap` | Moltis; NullClaw also drives hardware |

### Models and cost

| # | Feature | Stick | Note | Proof | Elsewhere |
|---|---|---|---|---|---|
| 82 | Provider chain with cooldowns and failover | Built |  | `fails_over_on_429_and_skips_cooling_provider_until_expiry` `classifies_daily_cap_and_permanent_400` | OpenClaw, Hermes, ZeroClaw |
| 83 | Pacing free tiers | Built | Learns the rate from 429s | `a_429_halves_the_rate_once_a_window_and_successes_restore_it` `keys_under_one_account_share_its_rate` | Hermes tracks limit headers |
| 84 | Racing a slow provider | Built | A second one starts after 5 s of silence | `a_silent_front_provider_is_raced_by_the_second` `a_server_with_no_first_byte_is_dropped_for_the_next_one` | Not found in the others |
| 85 | A light model for side tasks | Built |  | `a_side_task_goes_to_the_light_model_and_does_not_think` | PicoClaw routing |
| 86 | Daily caps and usage | Built |  | `quiet_jobs_stop_at_the_daily_cap` `a_daily_budget_he_set_is_kept` `usage_caps_unpriced_notices_digest_and_yesterday_fix_v66` | ZeroClaw, goose |
| 87 | Native Anthropic, Gemini, Bedrock protocols | Partial | Claude through its own API with the official SDK, tried against a stand-in server only. Gemini and Bedrock through OpenAI-style endpoints only; Gemini's tool-call signatures are kept and sent back, with the documented stand-in for steps another model took, so its newer models can take more than one tool step | `gemini_signatures_come_back_as_sent_and_a_missing_one_gets_the_stand_in` `a_tool_step_goes_back_to_claude_with_its_thinking` `thinking_it_will_not_take_back_is_left_out_and_sent_again` `a_busy_or_declining_claude_is_an_error_the_chain_acts_on` | Hermes, ZeroClaw |
| 88 | Finding out what a model can do | Built | Prices, context window and whether it sees pictures come from the models.dev catalogue, found by the provider's name or the address it is served from; what he wrote in the config always wins | `parse_lookup_cache_and_preserve_on_bad_response` `the_catalogue_fills_what_the_config_left_out_and_never_overrides_it` `a_model_window_left_out_of_the_config_comes_from_the_catalogue` | Hermes uses models.dev |
| 89 | Several keys per provider | Built |  | `groups_key_pool_and_formats_exhaustion_report_with_date` `daily_exhaustion_benches_key_and_emits_single_event_even_as_only_key` | Hermes credential pool |

### Channels and delivery

| # | Feature | Stick | Note | Proof | Elsewhere |
|---|---|---|---|---|---|
| 91 | Telegram | Built | The front door | `e2e_allowlist_stop_words_failover_cooldown_and_reply` `splits_astral_emoji_by_utf16_units` | All of the large ones |
| 92 | WhatsApp (Meta Cloud API) | Built | Off until its credentials exist | `only_signed_messages_from_his_number_get_in` | Hermes, nanobot |
| 93 | Other channels | Left out |  | `test_v04_one_owner_no_team_profiles_or_plugin_marketplace` | OpenClaw has about thirty |
| 94 | Group chats | Built | No tools and nothing private there | `a_group_turn_has_no_tools_and_nothing_private` `an_uninvited_group_is_told_to_him_once` | Hermes, OpenClaw |
| 95 | Replies and files arrive, or he is told | Built |  | `delivery_rules_v59_v60_v61_v62` `telegram_errors_are_plain_and_doubt_is_accurate` | Hermes delivery ledger |
| 96 | Formatting that survives Telegram | Built |  | `outgoing_text_strips_internal_markers_and_escapes_html` | Iva uses rich messages |
| 97 | Files too big for chat | Built | One-file link when a public address is set | `a_file_link_serves_one_file_until_it_expires` | Not measured |
| 143 | Editing a sent message | Built | An edit replaces one still waiting. After an answer, the old words stay in the record marked as edited, the new words become his latest message, and the model is told it is an edit, so it knows what it already did | `an_edit_of_a_message_still_waiting_takes_its_place` `an_edited_message_is_put_to_the_model_as_an_edit` `an_edit_after_the_answer_reaches_the_model_in_its_new_words` | nanobot rewinds from the edit |

### Running it

| # | Feature | Stick | Note | Proof | Elsewhere |
|---|---|---|---|---|---|
| 99 | Doctor and health | Built |  | `check_and_repair_dry_run_vs_fix_and_safety_skipped` `reports_down_missing_key_loops_and_never_leaks_secret` | OpenClaw, ZeroClaw repair flows |
| 100 | Backups | Built | Checked and rotated on the box, and once a night an encrypted copy of the database and his notes pages goes to his own chat without a sound. The key is sent once, as its own file, the night it is made; his API keys never travel. `stick restore-backup` opens a copy | `backups_classify_verdicts_rotate_restore_and_boot_line` `a_weekly_backup_comes_due_is_taken_and_then_waits` `a_nightly_copy_of_his_memory_reaches_his_chat_and_opens_with_the_key` | Hermes, OpenClaw |
| 101 | Updating itself from chat | Built | After his tap | `nothing_is_asked_of_the_server_until_the_card_is_tapped` `the_outcome_is_told_once` | nanobot has recovery steps |
| 102 | Logs and traces | Built | OTLP export optional | `a_long_line_is_shortened_and_still_parses` `only_named_read_only_tools_are_lent_and_lines_become_spans` | nanobot Langfuse; OpenClaw OTel |
| 103 | Nothing lost or run twice across a crash | Built |  | `a_message_sent_again_after_a_crash_is_not_acted_on_twice` `a_held_question_that_began_to_act_is_never_run_again` | Hermes turn recovery |
| 104 | A broken config is rolled back | Built |  | `snapshots_rolls_back_broken_yaml_and_reads_note_once` `loads_repo_config_example_yaml` | Hermes, OpenClaw |
| 105 | Setting up from the chat | Built |  | `a_fresh_install_without_a_model_key_asks_for_one` | Hermes setup wizards |
| 106 | Small always-on server | Built | One process with a memory limit | `test_v06_rust_unit_is_one_bounded_process_for_a_small_vps` | NanoClaw, IronClaw use containers |
| 107 | Tests and evals | Built | Tests against fake models and services, and a fixed recall set. One scored memory run on a live model. On every GitHub run a small free model, with no key, answers advice, past-question and five everyday behaviour checks; it found a false "sent" claim, now fixed. Scored runs on a bigger model (Qwen 4 35B on NVIDIA's free API, started by hand, key kept in a repository secret): everyday 13 of 14, advice from his tastes 5 of 6, past questions 4 of 4. Not run on every change, and the free tier's slowness cut some answers short | `recall_on_the_fixed_set` `a_front_turn_on_nvidia_asks_a_thinking_model_not_to_think` | Nod publishes evals |
| 109 | Several users or profiles | Left out | One owner | `test_v04_one_owner_no_team_profiles_or_plugin_marketplace` | Hermes |
| 110 | Web app | Built | Off by default | `test_v84_app_is_present_but_off_by_default_and_never_steals_chat` | Hermes, AstrBot dashboards |
| 141 | An update waits for running jobs | Built | After his tap it waits for running jobs, up to 30 minutes, then restarts; a job still running then is resumed | `an_update_waits_for_a_running_job` `jobs_cut_off_by_a_restart_are_resumed_or_said_v63` | Hermes waits |
| 142 | Compacting an idle chat before the cache expires | Built |  | `a_quiet_chat_is_folded_once_at_the_cache_edge` | Hermes |

### Personal assistant

| # | Feature | Stick | Note | Proof | Elsewhere |
|---|---|---|---|---|---|
| 111 | Day, week, month roll-ups | Built |  | `day_bounds_hash_week_and_gate_fail_closed` | Iva nightly cards |
| 112 | The people in his life | Built | Up to twelve are in the chat prompt | `people_ensure_facts_promises_due_merge_split` `the_people_in_his_life_reach_the_chat_prompt` | Iva contact cards |
| 113 | Decisions with their history | Built |  | `test_v37_decisions_ledger_supersedes_and_keeps_both` | Iva |
| 115 | A photo of a page becomes a document | Built |  | `a_photo_to_put_in_a_doc_comes_back_as_a_word_file` | Iva uses the model's vision |
| 117 | Quiet hours | Built |  | `quiet_hours_run_his_times_and_only_delay_ours` | Bryti |
| 121 | Daily brief | Built |  | `the_brief_is_not_capped_and_keeps_what_it_could_not_show` | Iva |
| 126 | Acting from his own Telegram account | Not built | Ban risk |  | Iva, flagged at-your-own-risk |

## Projects read

Hermes Agent, OpenClaw, nanobot, ZeroClaw, PicoClaw, NullClaw, NanoClaw, IronClaw, Moltis, Mika, Agent Zero, AstrBot, goose, Nod, OpenHands SDK, Iva, Bryti, humux, OpenMausBot and a long tail of smaller ones. How deeply each was read is recorded in the old page.

## Borrowing

Parts of Stick's Python version were adapted from other projects' code (among them nanobot's transcription and sandbox, and browser-use's page reading), and the Rust port was made from that version. What came from where, under which licence, is in `PROVENANCE.md`, `docs/PROVENANCE.md` and `NOTICE`. The work since 26 December added no third-party code. The installer downloads one third-party model, potion-base-8M (MIT, Minish Lab), for search by meaning. Anything copied later gets its licence and credit recorded in the same change; a GPL or AGPL source would change what Stick as a whole can be released under.
