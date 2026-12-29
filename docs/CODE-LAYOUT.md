# Where things live in the code

All of Stick is the Rust workspace in `rust/`. One formatting style covers every file (`rust/rustfmt.toml`, checked on
every push), and the workspace builds with no warnings.

## Crates

| Crate | What it holds |
|---|---|
| `stick` | The program itself: start-up, the supervised background loops, `doctor` and other commands |
| `stick-agent` | The agent: one message from arrival to checked reply, background jobs, and every tool |
| `stick-core` | Shared types and traits, config loading, the clock, time zones and dates |
| `stick-llm` | The model chain: OpenAI-style and Claude providers, failover, cooldowns, usage |
| `stick-store` | The SQLite store: messages, memory, reminders, schedules, tasks |
| `stick-knowledge` | Memory files, people, prompts and the owner's notes page |
| `stick-safety` | Secrets, redaction, the shell gate, injection and risk checks |
| `stick-web` | Keyless web search, guarded page reading, page watches |
| `stick-media` | Speech in and out, vision, PDFs, Word, sheets, slides |
| `stick-integrations` | Browser over CDP, the app API, A2A, mail, calendar and other services |
| `stick-telegram`, `stick-whatsapp` | The chat channels |
| `stick-upkeep` | Backups, disk and other upkeep jobs |

## Inside `stick-agent/src`

Module names in the code stay as they were (`crate::tools_files`, `crate::guard` and so on); the folders only group the
files, each one named in `lib.rs` with its path.

| Folder | What it holds |
|---|---|
| `lib.rs` | The `Agent` type, its shared state and builders, and dispatch of each incoming event |
| `reply/` | One owner message: `turn.rs` runs the reply loop; `guard.rs`, `evidence.rs` and `foodcheck.rs` check a reply before it goes; `lookup.rs`, `compact.rs`, `quicklane.rs`, `together.rs`, `beside.rs` and the rest shape the turn |
| `memory/` | `recollect.rs` (what is recalled for a message, the deeper search of old chats) and `memorize.rs` (facts kept from his words) |
| `jobs/` | Background work: `worker.rs` (a job's loop), `results.rs` (what a finished job sends), `cards.rs` (approval cards and button presses), checkpoints, code edits |
| `timed/` | `ticks.rs` (reminders, schedules, the morning brief), cron parsing, quiet hours, watches, the heartbeat |
| `safety/` | The shell sandbox and its ladder, the key gate, the commit guard, memory pressure |
| `tools/` | Every tool, one file per family (`everyday.rs`, `files.rs`, `browser.rs`, `google.rs`, `doctools.rs` for PDF, Word, sheets and slides, ...) |
| `tools.rs` | The tool registry and the core tools (memory, reminders, files) |
| `settings.rs`, `firstrun.rs`, `hooks.rs`, `groupchat.rs` | Settings, first-run setup, his own hooks, group chats |

## Tests

Unit tests sit beside the code they test. Whole-agent tests are in `stick-agent/tests/` (`phase2.rs` to `phase7.rs`,
with a stand-in model); `taste_eval.rs` holds the checks that run on a free real model on GitHub. `docs/TESTED.md` says
what each area was tested with and how deeply.
