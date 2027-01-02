# Stick Rust Tool Inventory

Comparison against the Python reference in `backend/stick/tools.py` (~141 declared tools).

## Build Status

`cargo build` and `cargo test` could not be executed in this environment (file-only editing session). Run the build/test script next (for example `cargo test -p stick-agent`).

## Registration Architecture

All newly ported tools live in new modules under `rust/crates/stick-agent/src/`:

- `tools_approval.rs` — shared single-use, args-bound owner approval nonce helper (`ApprovalNonces`), untrusted output wrapper, RFC 3986 encoder, secret detector, and local-day parser.
- `tools_everyday.rs` — Group 1 (10 tools).
- `tools_files.rs`, `tools_office_edit.rs` and `tools_photo_edit.rs` — Group 2 (10 tools).
- `tools_google.rs` — Group 3 (21 conditional tools).
- `tools_money.rs` — Group 4 (9 tools).
- `tools_skills.rs` — Group 5 (8 tools).
- `tools_extra.rs` — single `register(shared)` entry point wired into `lib.rs` at `Agent::new`, `rebind_ops`, and `with_config`.

Every mutating external action (`pc_files` move/rename/trash, `pc_system` kill, `mail_send`, `mailbox_send`, `mail_tidy`, `mailbox_tidy`, `outlook_send`, `outlook_tidy`, `outlook_calendar_manage`, `calendar_manage`, `caldav_manage`, `contacts_save`, `drive_upload`, `docs_create`, `sheet_create`, `sheet_update`) and sensitive local action (`manage_schedule` `delete`/`resume`/`done`, `schedule_task` from worker, `set_setting` when `settings::card_for` returns `Some`, `edit_code`, `verify` when `risk::needs_ask`) gates through `ApprovalNonces`:

- Mint a 32-byte CSPRNG nonce (`stick_safety::crypto::random_hex(32)`) bound strictly to `(tool_name, clean_args)`.
- Strip any model-supplied `__stick_approved_nonce` before matching or running.
- Pass `risk_tier: risk::CONSENT` and empty `action_key` so Telegram never displays an "Always allow" button.
- Consume the nonce on first valid use; expired (15 min), mismatched, or replayed nonces fail closed.

No changes were made to `bgjob.rs`, `doctools.rs`, `tools.rs`, outgoing message guards, or `Cargo.toml`.

## Ported in This Pass (54 tools)

### Group 1 — Everyday (`tools_everyday.rs`, 10 tools)
| Tool | Roles | Notes |
| --- | --- | --- |
| `date_math` | front, worker | Pure `stick_core::dates` arithmetic (weekday, between, add/shift/plus/minus) matching Python phrasing. |
| `convert` | front, worker | Units offline via `stick_web::world::convert`; currencies live via `open.er-api.com` through `WebRuntime.egress`. |
| `weather` | front, worker | Open-Meteo geocoding + forecast via `WebRuntime.egress`, formatted with `stick_web::world::weather_line`, wrapped untrusted. `place` may also be "lat, lon" (a pin he shared), which skips the place lookup. |
| `maps` | front, worker | Nominatim geocode + OSRM driving route + haversine fallback via `WebRuntime.egress`, wrapped untrusted. A place given as "lat, lon" (a pin he shared) is taken as it is, named by a Nominatim reverse lookup when it answers. |
| `video_captions` | front (found with tool_search; `web_fetch` on a YouTube link does the same), worker | A YouTube link's captions: the watch page's player key, the player endpoint's caption tracks (the asked language, then English, written before automatic), the track read in either caption format with a time stamp each minute; only the video site's own host, through `WebRuntime.egress`; wrapped untrusted; says so when there are none. |
| `day_view` | front | Combines reminders, active schedules, open commitments, open todos, and Google Calendar when connected; names unreadable sources explicitly. |
| `schedule_task` | front, worker | Uses `parse_when_simple` / `cron_next` + `store.schedule_add` with 20-active-job cap; worker calls require approval card. |
| `manage_schedule` | front | Refuses workers. Supports `list`, `pause`, `resume`, `delete`, `done`, `move`. Word-overlap + time-of-day matching with ambiguity refusal. Cards `delete`/`resume`/`done`. Tracks paused jobs in `paused_schedules` KV. **Limitation:** `action="change"` refuses honestly because `Store` trait lacks `schedule_set_cadence` (no duplicate job is created). |
| `set_setting` | front | Wraps `crate::settings` (`set`, `undo`, `list`), updates live `cfg_snapshot`; cards widening changes (`shell`, `browser`, `allowlist`). |
| `agent_settings` | front | Reads/writes `chat_settings` KV (`model`, `reasoning_level`, `fast`) and `quiet_hours` (via `settings::apply` when `loaded_from` is set, else KV + `cfg_snapshot`). |
| `react` | front, worker | Validates emoji per Python `_reaction_refusal` (incl. invisible Unicode), calls `channel.react`. |

### Group 2 — Files & Documents (`tools_files.rs`, `tools_office_edit.rs`, `tools_photo_edit.rs`, 10 tools)
| Tool | Roles | Notes |
| --- | --- | --- |
| `read_document` | front, worker | Path-confined + `deny::refuse`, uses `stick_media::docread::read_document` + `unreadable_reason`, wrapped untrusted. |
| `search_files` | front, worker | Recursive case-insensitive substring walk skipping symlinks, binary/large files, `.git`/`target`/`node_modules`; reports total vs shown/omitted counts, wrapped untrusted. |
| `documents` | front, worker | Uses `stick_media::docanswer::{passages, ground, said}`; checks optional `claims` array and reports grounded vs NOT grounded per claim with citations. |
| `edit_document` | front, worker | Appends a slide to `.pptx` via `stick_media::docedit::edit_document_append_slide`; snapshots first via `checkpoints::snapshot` and reports rebuild note. |
| `edit_word` | front (found by search), worker | `tools_office_edit.rs`. Changes a `.docx` via `stick_media::officeedit::edit_docx`: find-and-replace across runs (body, headers, footers, notes), add paragraphs after a matching paragraph or at the end (copying the next body paragraph's style, never a heading's), remove a paragraph. Writes a new file next to the original (or in `out/` for a chat attachment) and never the original; a change matching nothing makes no file. |
| `edit_excel` | front (found by search), worker | `tools_office_edit.rs`. Changes one sheet of an `.xlsx` via `stick_media::officeedit::edit_xlsx`: set cells (number, text, `=` formula, empty clears), append rows with the style of the row above, add a Total row of `SUM` formulas with the sum cached. Other sheets, styles and formulas kept; recalculation on open; stale `calcChain.xml` dropped. New file, original untouched. |
| `edit_pdf` | front (found by search), worker | `tools_office_edit.rs`. Via `stick_media::pdfedit` (lopdf): merge, extract, split, delete pages, rotate, list form fields, fill ordinary fields. Signature fields and boxes that sign, certify or agree are left for him and named. New files, originals untouched. |
| `edit_image` | front (found by search), worker | `tools_photo_edit.rs`. Changes a JPG or PNG via `stick_media::photoedit` (the `image` crate): steps in order, each one of crop (a box as parts of the picture or pixels, or the middle to a shape like 1:1), quarter turns, flip, resize (width, height or longest side), fit under a size (JPEG quality 90 down to 40, then 80% smaller each round), convert to JPG or PNG, brightness, contrast, black and white, blur (whole or a box), pixelate a box, combine with other photos (row, column, grid). EXIF orientation applied first; the copy is written with no EXIF, so no GPS. A step it can't do (words on the photo, WebP, odd angles) is named. New file in `out/` for a chat attachment, original untouched; nothing done makes no file. |
| `restore_file` | front, worker | Restores one file in `out/` from `checkpoints/index.json` + `objects/<ref>`; refuses overwriting external edits unless `force=true` (snapshots current file first). |
| `send_download` | front, worker | Copies finished download from `data_dir/downloads/<name>` atomically into `work_dir`; rejects slashes, `..`, dotfiles, `.crdownload`, `.tmp`, escaping symlinks. |
| `pc_files` | front (found by search), worker; only when `pc.folders` is set | `tools/pc.rs`. His own files, only inside the folders named in `pc.folders`: `find` (words in the path or a `*.pdf` pattern, kind, `newer_than_days`, `older_than_days`, `larger_than_mb`, sort), `list`, `info`, `send` (a copy into `work_dir`, recorded as a produced file, 50 MB cap), `move`, `rename`, `trash`. Paths are resolved (links, `~`) before the inside-the-folders check; `..` is refused outright; `.ssh`, keyrings, password stores, browser and mail profiles, `.env`/key files (`secretpaths::is_inside_secret`), Stick's own data folder and `deny::refuse` stay out even inside a named folder, and the walk never follows a link. Move, rename and trash go on one `ApprovalNonces` card listing the resolved paths; the trash is the freedesktop one (`stick_integrations::pc::trash_file`: `info/<name>.trashinfo` made first with `create_new`, then a rename into `files/`; a file on another drive is left where it is). Listings come back wrapped untrusted. |
| `pc_system` | front (found by search), worker; only where computer control is on (same gate as `computer`) | `tools/pc.rs` over `stick_integrations::pc::Pc`. `processes` (from /proc, two samples a quarter second apart), `kill` (pid or name; one card naming each pid and program; refuses pid 1, its own pid and its parent; on the tap the pid must still name the same program; SIGTERM, `force` for SIGKILL), `volume` (wpctl, else pactl, else amixer), `lock` (loginctl lock-session, else xdg-screensaver), `notify` (notify-send), `open` (xdg-open; only http/https links or files inside his folders, and on a card once the turn has read outside text), `clipboard_read` (wl-paste, else xclip, else xsel; wrapped untrusted), `clipboard_write` (refuses secrets), `disk` (df), `battery` (/sys/class/power_supply). A missing program gives an "install X" line. |

### Group 3 — Google & Mailbox (`tools_google.rs`, 21 conditional tools)
- **`google_connect`** (front): offered **only** when `GOOGLE_CLIENT_ID` and `GOOGLE_CLIENT_SECRET` are configured. Never echoes the OAuth code back.
- **Google Workspace** (front): offered **only** when `data_dir/google_token.json` exists with a non-empty access or refresh token.
  - Mail: `mail_search`, `mail_read`, `mail_draft`, `mail_send` (always carded; supports `draft_id`, `reply_to`, `cc`, `bcc`; verifies `SENT` label on read-back).
  - Calendar: `calendar_list`, `calendar_freebusy` (with `duration` gap filtering + blind-calendar warnings), `calendar_manage` (always carded; card uses `gcal::notify_words`; enforces recurring `scope: one|following|all`; supports `create`, `update`, `delete` incl. `following` RRULE cut, `respond`).
  - Drive: `drive_search`, `drive_list`, `drive_read`, `drive_upload` (always carded; confines local path + `deny::refuse`; never overwrites; supports target `folder` id; reads back name + size).
  - Docs: `docs_read`, `docs_structure`, `docs_create` (always carded; verifies read-back).
  - Sheets: `sheet_read`, `sheet_create` (always carded; validates shape + optional initial rows with read-back), `sheet_update` (always carded; validates shape + reads back `UNFORMATTED_VALUE`).
- **Generic Mailbox** (front): `mailbox_search`, `mailbox_read` (lists attachments by number), `mailbox_attachment` (saves one attachment into `downloads/`, read-only on the server: EXAMINE and BODY.PEEK), `mailbox_send` (always carded; takes `cc`, `bcc` and `attach`, each address its own RCPT TO, Bcc never written into the message, any list entry that is not an address refused before the card; `reply_to_uid` reads that message read-only, sets In-Reply-To and References, defaults the subject to `Re: <subject>` and the recipient to its Reply-To or From, says on the card that it is a reply and to which subject, and refuses if the message at that number changed before the tap). Offered **only** when configured via `data_dir/mailbox.json` or `STICK_MAILBOX_*` env vars **and** both IMAP/SMTP hosts are loopback.
- **Mail tidy** (front, later; `tools/mailtidy.rs`): `mailbox_tidy` (his own mailbox) and `mail_tidy` (Gmail) take `query` (IMAP SEARCH words, or Gmail search words) or `ids` (the numbers `mailbox_search` printed, or Gmail ids), and one `action`: `read`, `unread`, `flag`, `move` (with `folder`), `archive`, `delete`, `unsubscribe`, plus `label` (with `folder`) on Gmail. The search runs first and one card lists how many matched (at most 500, the newest), a few senders and subjects, where they go, and the batches of 50 when there are more; the matched UIDs (with the folder's UIDVALIDITY) or Gmail ids are bound into the card and the tap acts on exactly those, never a fresh search. IMAP: EXAMINE and UID SEARCH/FETCH (BODY.PEEK) before the card; after the tap SELECT, UID STORE of \Seen/\Flagged, UID MOVE, or UID COPY plus \Deleted with UID EXPUNGE of those UIDs only when UIDPLUS is offered (else left marked and said so); archive goes to the `\Archive` folder, delete to `\Trash` (or their usual names), never a bare EXPUNGE or CLOSE, checked by `check_tidy_command`. Gmail: `messages.batchModify` (archive removes INBOX, delete adds TRASH, a missing label is made only after the tap); needs the `gmail.modify` scope, asked for by new connections, and a token known to lack it gets a plain connect-again message with the consent link instead of a card. `unsubscribe` reads only the newest match's List-Unsubscribe header: an RFC 8058 one-click https address gets one POST through the guarded `Egress` (no redirects, no private addresses), a mailto gets one short mail through the usual send path; no other link in a mail is opened. Registered only with its mail side connected.
- **CalDAV calendar** (front, `tools/caldav.rs` over `stick_integrations::caldav`): `caldav_list` (REPORT calendar-query with a time-range through the guarded `Egress`, declared for the collection's host, redirects refused; one line per event in his zone with both ends, weekday and id; TZID, UTC and all-day dates; daily and weekly RRULEs expanded with INTERVAL, COUNT, UNTIL, BYDAY and EXDATE, any other rule listed once and said so), `caldav_manage` (always carded; `add` PUTs a new object with `If-None-Match: *`, `move` and `delete` read the event first and bind its ETag into the card, then PUT or DELETE with `If-Match`; a repeating event only as a whole series with `series: true`). Offered **only** when configured via `data_dir/caldav.json` (`url`, `user`, `secret_name`) or `STICK_CALDAV_URL`, `STICK_CALDAV_USER`, `STICK_CALDAV_SECRET`, and the url is https or plain http to a loopback host. The password is the named secret, resolved through `stick_safety::secrets` scoped to the collection's host. The morning brief reads `caldav_list` when `calendar_list` is not registered.
- **Contacts** (front, `tools/contacts.rs` over `stick_integrations::contacts`): `contacts_find` (read-only, no card): a person's emails and phone numbers by name, part of a name or a nickname, each marked with where it came from. Sources, each used only when set up: a CardDAV address book (`data_dir/carddav.json` with `url`, `user`, `secret_name`, or `STICK_CARDDAV_URL`, `STICK_CARDDAV_USER`, `STICK_CARDDAV_SECRET`; https or plain http to loopback; password from the named secret scoped to the collection's host; a REPORT addressbook-query through the guarded `Egress`, redirects refused; FN, N, NICKNAME, EMAIL, TEL and ORG read), and the From/To/Cc headers of his last 50 sent mails (Gmail `format=metadata`, or his mailbox's Sent folder with EXAMINE and `BODY.PEEK[HEADER.FIELDS (FROM TO CC)]`; never message text; his own From addresses left out). Matching is case-insensitive on the start of any name or nickname word; at most 5 people shown; when more than one fits, a line outside the untrusted wrapper says so and to ask him. Registered when any one source is there. `mail_send` and `mailbox_send` say to look an address up with it when he names a person without one. `contacts_save` (always carded; registered only with an address book): one new person (name, phones, emails, org) as a vCard 3.0, PUT with `If-None-Match: *` after his tap; before the card it searches the book and says so instead when a number or email is already there.

- **Trips and parcels** (front, found by search; `tools/itinerary.rs` over `stick_integrations::itinerary`; registered only when Gmail, his own mailbox or Outlook is connected; both read-only): `trips` (flights, trains, buses, hotel stays, event tickets) and `parcels` (orders and shipments), `action` `list` (default) or `status`, `query` to narrow, `day` (YYYY-MM-DD) for one day. Booking and order mails of the last 90 days are read from each connected source (Gmail search by sender domains and booking words, then `format=full`; IMAP EXAMINE, `SEARCH SINCE`, headers of the newest 80 with BODY.PEEK and only the relevant ones read whole; Graph `$search` with the HTML body), one read kept for 5 minutes. schema.org JSON-LD and microdata come first (FlightReservation, TrainReservation, BusReservation, LodgingReservation, EventReservation, ParcelDelivery, Order); without them one table of plain-text patterns covers IRCTC, IndiGo, Air India, Akasa, Emirates, Amazon.in, Flipkart, Myntra, Delhivery, Blue Dart, Ekart and India Post. Each line keeps the mail id and sender; a sender whose domain is not in the table but names a company that is is marked as a lookalike and gets no offer or brief line. Times are shown in his zone, with the local time where the airport's zone differs. `status` builds the page from the table and the item's own number (never a link from the mail): plain HTML through the guarded fetch, a script-built page through `browser_open` when it is registered, and the link alone for a sign-in or CAPTCHA page. `trips` offers a web check-in reminder (what the mail or markup says, else the airline's usual 48 h, else 24 h) and a leave-now reminder as text only; `set_reminder` sets one after his yes. The morning brief adds one short line on a day with a trip or a parcel due.
- **Microsoft account: Outlook mail, calendar and contacts** (front, all found by search; `tools/outlook.rs` over `stick_integrations::microsoft`, Microsoft Graph v1.0 through the guarded `Egress`, declared for the one host each request goes to, redirects refused, token sent only over https or to loopback). `outlook_connect` is always registered: OAuth 2.0 device code flow against `login.microsoftonline.com/{STICK_MS_TENANT}` (default `common`; `consumers` for a personal account only), with his own app's id in `STICK_MS_CLIENT_ID` (stick.env, or `env:` in config.yaml; Stick ships none, and no client secret or password is used). `start` asks for a code and gives him the code and Microsoft's page; a background poller at the interval Microsoft asks for (slowed on `slow_down`, stopped on decline, expiry or a newer code) saves the token and registers the tools below at once; `check` polls once. Scopes: `offline_access Mail.ReadWrite Mail.Send Calendars.ReadWrite Contacts.Read`. The token is kept like Google's, in `data_dir/microsoft_token.json` (0600), its values registered with the redactor, refreshed a minute before it runs out and once on a 401, the new refresh token saved. With no client id the tool says what to register, which permissions, and where to put the id. Registered only once connected:
  - `outlook_search` (Graph `$search`, or the newest in the inbox; one line per message with date in his zone, sender, subject, preview, id; wrapped as untrusted) and `outlook_read` (sender, To, Cc, Reply-To, subject, the body as text via `Prefer: outlook.body-content-type="text"`, attachments by name and size, all inside the untrusted wrapper).
  - `outlook_send` (always carded; `to`, `cc`, `bcc`, `subject`, `body`, `attach` up to 3 MB in all as file attachments; `reply_to` reads the message first, sends to its Reply-To or From with `Re: <subject>`, says so on the card, and goes out through `/messages/{id}/reply` so it stays in the conversation; new mail through `/sendMail` with `saveToSentItems`). Every address is checked before the card; the card binds the resolved recipients and subject.
  - `outlook_tidy` (always carded; `archive`, `move` to a named top-level folder, `read`, `unread`, `delete` to Deleted Items; picks up to 50 by `query` or `message_ids`; the found ids are bound into the card and only those change).
  - `outlook_calendar` (`/me/calendarView` in UTC, lines in his zone with weekday and id, all-day events as dates; the same line shape as `caldav_list`) and `outlook_calendar_manage` (always carded; `add`, `move` keeping the length unless `end` is given, `cancel`; `move` and `cancel` read the event first and bind its `@odata.etag` into the card, then PATCH or DELETE with `If-Match`, and a 412 is said plainly with nothing changed; a whole series only with `series: true`; the cancel card says when the people invited will be told).
  - `contacts_find` also reads his Outlook contacts (up to 200) as a source.
  - The morning brief reads `outlook_calendar` when neither `calendar_list` nor `caldav_list` is registered, and "what can you do" names Outlook once it is connected.

### Group 4 — Money & Plans (`tools_money.rs`, 9 tools)
| Tool | Roles | Notes |
| --- | --- | --- |
| `expense_sheet` | front, worker | Confines every path + `deny::refuse`. Reads text docs via `docread` and receipt photos via vision `Provider` when `supports_vision()` is true (otherwise marks row `[check]`, never guesses). Applies saved vendor currency only when unprinted. Exact `Dec` totals per currency (never summed across currencies). Writes CSV atomically. |
| `expense_total` | front, worker | Reads both extended and `receipt::write_sheet` CSV formats. Filters by `month` and/or `category`. Exact `Dec` arithmetic per currency; lists excluded rows and currency source counts. |
| `receipt_currency` | front, worker | Validates 3-letter ISO code, stores `receipt_currency:<vendor_key>` KV, updates non-printed vendor rows in sheet without overwriting printed currencies. |
| `commitment` | front | Refuses workers and secrets. `add`/`done`/`cancel`/`list` via `Store` trait; refuses ambiguous `find` matches. |
| `constraint` | front | Refuses workers and secrets. `add`/`remove`/`list` via `Store` trait; passes `owner=false` on remove; refuses ambiguous `find` matches. |
| `plan_update` | front, worker | Stores/updates per-task/chat checklist in KV and renders `[x]` / `[ ]`. |
| `recipe_save` | front | KV-backed (`recipes:registry`). Requires explicit `steps` (returns honest message if omitted because `lib.rs` does not capture per-turn tool logs). Rejects recursive `recipe_run`. |
| `recipe_run` | front | Recursive `{arg}` substitution in string values only. Dispatches through `front_tools` `ToolRegistry` (preserving deny/egress checks). Stops immediately at first failed step and logs per-step output in `recipes:runs` KV. |
| `recipe_list` | front | Lists saved recipes with step count, required argument, uses, and last status. |

### His logs and charts (`tools/log.rs`, `tools/chart.rs`, 2 tools)
| Tool | Roles | Notes |
| --- | --- | --- |
| `personal_log` | front (found by search), worker | His own logs ("log 5 km run", "weight 71.2"), rows in `log_entries` (`stick_store::logs`), counted on his day. `add` (category, amount, unit, note, `when`: today, yesterday, a weekday, `YYYY-MM-DD`), `list`, `total` (today, week, month, year, last week, last month, all, or `from`/`to`), `streak` (days in a row; still standing until today ends), `undo` (the newest entry), `delete` (by id, on an `ApprovalNonces` card), `categories`. Categories fold for case and plural; each keeps its first unit and another unit is refused. Weight-like logs are read as latest/low/high, not summed. A message written to the log is kept out of the fact extractor, the turn review and the nightly tidy. A nudge to log is `set_reminder`. "Logged ..." and "you ran N km this month" claims are checked against what the tool said (`evidence::log_claim_line`). |
| `make_chart` | front (found by search), worker | Bar, line or pie from `labels` + `series` (or one `values` list), or straight from a log (`log`: category, by day/week/month, period). `png` (default): drawn on an `image` buffer by `stick_media::chart` (no rasteriser or font crate in the build; a built-in 5x7 capital font draws the labels, and the exact figures come back as a caption). `xlsx`: a sheet with a native chart part over its own cells (`sheetwrite::build_xlsx_with_chart`). `pptx`: a slide with the chart picture (`slidewrite::pptx_with_pictures`). The file goes to `work_dir` and is sent with the reply. |

### Group 5 — Skills & Code Help (`tools_skills.rs`, 8 tools)
| Tool | Roles | Notes |
| --- | --- | --- |
| `skill_read` | front, worker | Reads `data_dir/skills/learned/` and `bundled/`, checks disabled KV and lint/secret/injection gate, wraps learned skill body untrusted, tracks uses in KV. |
| `skill_save` | front, worker | Validates name/description/body, screens secrets and injection text, enforces 40-file cap (drops oldest), writes atomically. |
| `skill_manage` | front, worker | `create`, `edit`, `patch` (exact unique body match) with same lint/secret/injection gate. |
| `use_toolsets` | front, worker | Validates against Python `TOOLSETS` map, enforces one-way `disable` per scope in `ToolsetState`. **Limitation:** `lib.rs::run_front_loop` is not yet filtering offered specs by `ToolsetState`. |
| `tool_search` | front, worker | Searches live front + worker specs with Python-style keyword hints and `[group, role]` tags. |
| `edit_code` | front, worker | Refuses multi-file args (`paths`/`files`/`path_list`/`targets`). Plans via `codepatch::plan`, requires approval card showing unified diff, applies with snapshot + syntax-check rollback, runs optional `test` command via `codepatch::run_tests`. |
| `verify` | front, worker | Runs `deny::refuse_command`, `egress::inspect_shell`, `unconfined::refusal`, `risk::classify_shell` (cards if `risk::needs_ask`, refuses `BLOCK`), executes via `run_shell_raw`, logs to `task_event_add` and `last_verify` KV. |
| `command_history` | front, worker | Reads and renders `cmdhist:recent` KV per `cmdhist.py`. **Limitation:** `ShellTool` in `tools.rs` was not modified to append to `cmdhist:recent`, so only entries written to that KV appear. |

## Already Ported Prior to This Pass (Untouched)

Existing tools registered in `lib.rs`, `tools.rs`, `web_tools.rs`, `bgjob.rs`, `doctools.rs`, `watches.rs`:

- Core & files: `write_file`, `read_file`, `list_files`, `file_done`, `ask_document`
- Shell & code: `shell`, `execute_code`, `code_patch`, `edit_set`, `task_changes`, `explain_command`, `start_command`, `command_status`, `stop_command`, `list_commands`
- Docs & voice: `pdf`, `spreadsheet`, `slides`, `speak` (conditional)
- Web: `web_search`, `web_fetch`, `web_research`, `world_facts`, `watch_add`, `watch_list`, `watch_stop`
- Memory & decisions: `remember`, `recall`, `forget`, `fact_history`, `record_decision`, `decisions`, `history_search`
- Tasks & ops: `delegate_task`, `list_tasks`, `task_status`, `stop_task`, `note_task`, `redirect_task`, `resume_task`, `need_access`, `wait_note`, `handback`, `work_state`, `standing_rules`, `request_secret`, `generate_password`
- Scheduling & incidents: `set_reminder`, `list_reminders`, `schedule_job`, `list_schedules`, `incidents_list`, `incident_ack`
- Home hub (only when Home Assistant is set up, and on the front only with a message about home): `home_control` (lights: on, off, brightness, white, colour; scenes and scripts; blinds and position; fan speed; lock, unlock, open; alarm arm and disarm; media play, pause, next, previous, volume, play a link, and status with what is playing), `home_turn_on`, `home_turn_off`; found by tool search: `home_devices`, `home_state`, `home_set_temperature`. Locks, garages, gates and the alarm wait for his tap every time

## Skipped (Why)

- **Owned by another worker (do not touch):** `memory_update`, `memory_file`, `memory_list`, `memory_pin`, `memory_age`, `memory_refresh`, `memory_export`, `memory_timeline`, `people_audit`, `person`, `group_state`, `group_memory`, `group_digest`, `his_things`.
- **Remote TLS IMAP/SMTP (`mailbox_*` on non-loopback hosts):** `tokio-rustls` is not in `rust/Cargo.toml`; `PlainImapTransport` and `PlainSmtpTransport` fail closed for non-loopback hosts, so `mailbox_*` is only offered for loopback relays (for example Proton Bridge, a local TLS tunnel, or tests).
- **Phone control (`phone_*`):** Out of scope (phone app / ADB control, not Telegram VPS backend).
- **Browser automation (`browser_*`):** Not wired in this pass (CDP lifecycle hooks are not connected in `lib.rs`).
- **Plugins / WASM (`plugin__*`, `wasm_tool`):** Plugin loader and WASM runtime are not yet ported.

## Still Missing (Compared to ~141 Python Tools)

- **People / messaging / recall diagnostics / misc:** `send_person`, `recall_why`, `mark_new_topic`, `follow_up`, `briefcase`, `delegate_group`, `device_status`.
- **Admin / lifecycle:** `skills_admin`, `skill_hub`, `messaging_admin`, `service_set`, `change`, `project_score`, `repeat_command`, `worktree`.
- **Code review / hygiene / patch export:** `edit_code_set`, `export_patch`, `verify_code`, `review_code`, `fix_finding`, `review_change`, `fix_change_finding`, `hygiene_sweep`, `hygiene_gate`, `hygiene_fix`, `fix_batch`, `review_conventions`, `propose_conventions`, `pre_push_review`.
- **Files / media extras:** `read_receipt` (standalone; receipt parsing is wired inside `expense_sheet`), `project_map`, `image_generate`.
- **Dynamic families:** `browser_*`, `phone_*`, `mcp__*`, `plugin__*`, `wasm_tool`.

## Follow-Up Integration Hooks

1. Add `Store::schedule_set_cadence` and `Store::schedules_all` so `manage_schedule change` mutates repeat cadence in place and `list`/`resume` see schedules paused before this build.
2. Have `ShellTool` (`tools.rs`) append redacted run/refusal rows to `cmdhist:recent` KV for `command_history`.
3. Capture per-turn tool calls in `lib.rs` if `recipe_save` without explicit `steps` is needed.
4. Filter `run_front_loop` offered specs using `ToolsetState` for runtime enforcement of `use_toolsets`.
5. Add `tokio-rustls` if remote TLS IMAP/SMTP is needed without a local tunnel.
6. Confirm a vision-capable provider is wired for `expense_sheet` photo transcription (non-vision setups safely mark image rows `[check]`).
