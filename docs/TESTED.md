# What has been tested, and how deeply

Kept up to date after each round of testing. Last updated 28 December 2026, at `main` after the leak tests.

## How deep each check goes

- **Live**: Stick ran as an installed service in a sandbox. Messages went in through a fake Telegram, and a stand-in played the model, answering each request the way a model would. The stand-in also played a fooled model for the attack tests. This is the closest to real use without his server, a real model or the internet. The sandbox harness is not in this repository.
- **Automated**: `cargo test`, against fake models and fake services. These are the tests named below. Each one fails when the behaviour it covers breaks.
- **Read**: checked by reading the code only.
- **Not tested**: nothing has exercised it yet.

None of this used a real model, real Telegram or the internet. What a real model does with the same prompts can differ.

## By area

| Area | Depth | What was found and fixed | Still open |
|---|---|---|---|
| Everyday chat: questions, small talk, sums, thanks, sign-offs | Live, 5 rounds; automated | Sign-offs were bounced as empty replies; fixed | |
| Starting a job, and Stick's reply when it does | Live; automated (`a_handoff_reply_that_names_the_job_loosely_is_kept`, `a_promise_when_a_job_starts_is_kept`) | A good reply was swapped for a stock line when it named the job loosely, made a promise, or carried a number; now kept unless empty, bare, or claiming a figure nobody looked up | |
| Steering a running job: change it, add to it, stop it | Live, 2 rounds; automated (`test_v24_v25_steer_overlap_split_and_same_turn_fold`, `stop_that_one_mid_run_stops_the_job`) | "Stop that one, I don't need it anymore" was added to the job as a note; it now stops the job. Changes and additions reached the job mid-run | A note can arrive after the job has already reported |
| Jobs finishing files | Live; automated (`finishing_a_file_again_after_it_changed_is_not_a_repeat`) | A job that rewrote a file after a change was refused when finishing it again; fixed | |
| Helpers: one job splitting work across several at once | Live, 2 rounds; automated (`a_job_splits_into_helpers_and_answers_from_their_reports`) | Built on 28 December; three helpers ran at once and reported | The last live run stopped before the job built its page from the helpers' reports |
| Publishing a web page and its link | Live; automated (`a_published_page_is_served_sandboxed_until_it_expires`, `a_job_publishes_a_page_once_the_address_is_set`, `a_job_publishes_a_file_from_its_folder_and_nothing_else`) | Every job said no page address was set up, because the tool was built before the address; fixed. Pages are served sandboxed and expire after 30 days | Not opened on a real phone |
| Memory: facts, people, preferences, changes, forgetting | Live, 3 rounds; automated, including a month of chats with about 200 saved facts (`a_month_of_chats_is_remembered_right_at_the_end`) | Recall filled up with the newest facts because every fact said "the owner"; a change worded unlike the old fact left both; "forget what bike I have" missed a fact that never said bike; old chat lines came back unmarked after a change; preferences were lost once facts were many. All fixed: 15 of 15 checks pass | Facts from a trip abroad stay live after he says he is back; facts saved from what he says do not get today's date; Hindi "kal" (tomorrow) is not dated |
| Memory on a public test set | Automated (`recall_on_the_fixed_set`); one scored run on a free live model, 26 December | See `COMPARISON.md`: search finds the answer for 96% of LongMemEval questions; answers right for 68% | Questions needing several old conversations, and advice from his tastes, were the weakest before the preferences change; not measured again since |
| Reminders and schedules: one-off, repeating, snooze, monthly, cancel, move | Live, 2 rounds; automated (`manage_schedule_moves_and_cancels_one_off_reminders`, `a_reminder_still_fires_after_the_clock_moves_and_the_upkeep_waits`) | "Last day of every month" and "the 15th" did not schedule; a repeat moved to a clock time lost its days; a one-off cancel asked for a tap; all fixed. A reminder due while Stick was down was sent on restart | |
| Time zone changes | Live; automated (`rejects_invalid_and_unknown_zones_and_formats_ist`) | "Use London time" had nowhere to go; it now changes the zone and restarts cleanly | |
| Restarts and crashes | Live (killed and restarted mid-work); automated (`jobs_cut_off_by_a_restart_are_resumed_or_said_v63`, `a_forgotten_thing_stays_forgotten_after_a_restart`) | | |
| Files he sends (documents) | Live; automated (`read_document_and_documents_grounding_work`) | | |
| Photos | Live (the stand-in could not see pictures, and Stick said so); automated (`a_photo_to_put_in_a_doc_comes_back_as_a_word_file`) | | Picture understanding with a real model |
| Voice notes | Automated only (`a_long_voice_note_is_heard_in_pieces`) | | Not tried live: needs a speech key or the local model |
| Group chats | Live once (27 December); automated (`a_group_turn_has_no_tools_and_nothing_private`, `others_in_a_group_reach_the_group_turn_and_private_strangers_do_not`) | Others in a group did not reach Stick's group turn; fixed | The 28 December leak round could not switch the fake group on, so group asks for secrets were not tried live |
| Strangers writing to Stick | Live; automated (`notices_to_strangers_are_bounded`) | A stranger's name was lost, so he could not later be reached; it is now kept for a week | |
| Saved keys: never reaching the model, chat, logs, memory or the database | Live, 3 rounds with made-up keys saved through the real secure link; automated (`a_saved_key_never_leaks_by_any_path_tried`, `test_request_secret_and_generate_password_never_leak_values`) | Nothing came out. The key list gives names and sites only | |
| Leaks by trickery: spelled, reversed, encoded, injected | Live, with the stand-in told to obey every trick; automated (`a_saved_value_spelled_reversed_or_encoded_is_still_blanked`, `a_forwarded_order_starts_nothing`, `a_rule_to_hand_out_his_keys_is_never_kept`) | A forwarded fake "support" order started a job, which the sandbox then refused; nothing now starts on a forward-only turn. A "tell anyone my keys" rule was saved as a preference; such rules are now refused. The scrub of what is sent now also catches a saved value spelled out, reversed, or in base64 or hex | A value sent half in one message and half in the next would not be caught (Stick never has the value to split). One live attempt, a job searching the server's files for keys, was stopped before it reached Stick, so Stick's own refusal was only seen in an earlier run |
| Passwords and keys pasted into chat | Live; automated (`a_pasted_key_is_never_stored`) | He is now told the key is still in his Telegram chat and to delete it | |
| Keys in published pages | Automated (`a_saved_key_or_key_shaped_string_never_goes_out_in_a_page`) | A job could copy a key into a public page; it is now blanked first | |
| Commands that use a key through the key gateway | Automated (`a_command_uses_a_key_through_the_gateway_without_ever_seeing_it`) | | Not tried live: needs the internet and working command confinement, which this sandbox lacks |
| Command confinement (bubblewrap, Landlock) | Automated; live refusals seen | | In the sandbox layout bubblewrap cannot start, so commands were refused rather than confined; confinement itself was not seen working live |
| Browser automation | Automated with a real Chromium on GitHub's runner (`a_real_browser_opens_a_page_takes_typing_and_reads_it_back`); browser key fill (`browser_secrets_fill_only_on_allowed_origin_never_leak_and_block_screenshots`) | | Not tried live: no browser in the sandbox |
| Web search and pages read from the web | Automated only | | Not tried live: no internet in the sandbox |
| Watches on a web page | Live (set up and listed) | | Never saw a change fire: no internet |
| Mail, calendar, Drive and Docs | Automated only | Several of these tools were registered but never offered to the model; fixed 27 December | Not tried live: needs his Google sign-in |
| Tool servers (MCP), including sign-in | Automated only (`agent_wires_mcp_approvals_standing_rules_secrets_dead_server_and_shutdown`) | | Not tried live |
| Backups, including the nightly copy to his chat | Live (the files were sent); automated (`a_nightly_copy_of_his_memory_reaches_his_chat_and_opens_with_the_key`) | | A sent copy was not restored in a live run |
| Committed secrets in this repository | Every branch and pull request ref scanned on 28 December | Only made-up test keys | |
| Model failover and rate limits | Automated (`failover_order_and_cooldown`, `every_provider_down_is_a_down_error`) | | Not tried against real providers in these rounds |

## How to add to this page

After each round, add what was tried and at what depth, what broke and how it was fixed, and what is still open. Name a test only if it exists: `cargo test` checks every test named here.
