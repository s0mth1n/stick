# Stick in Rust: what is done

Last updated: 27 Dec 2026. On `main`. The newest work is committed here but
not yet pushed to GitHub, so CI and the portable build have not run on it.
How Stick compares with other agents, row by row: [docs/COMPARISON.md](../docs/COMPARISON.md).

**Read this first:** nothing here has run against real Telegram or a real
server. "Works" below means it passed against a fake Telegram. A real model has
now been tried: NVIDIA's Nemotron 120B answered six of six test messages
correctly. Nothing is called perfect.

| Mark | Meaning |
| --- | --- |
| ✅ | Works, checked end to end with the fake Telegram and fake model |
| 🟡 | Built, checked only by code tests |
| 🟠 | Partly done, or has a known fault |
| ⬜ | Not done |

## Chatting on Telegram

| | What |
| --- | --- |
| ✅ | Replies to you; strangers are ignored |
| ✅ | Long replies are split to fit Telegram |
| ✅ | "typing…" while an answer is being written |
| ✅ | Emoji reactions (❤ thanks, 👀 work started, 💯 done, 😢 failed) |
| ✅ | "stop" acts at once, even while a command is running |
| ✅ | Messages are read while a turn runs; yours are answered in order |
| 🟡 | Two lines typed a moment apart get one reply: while idle a message waits a second for a next line |
| 🟡 | An edit of a message already answered reaches the model in its new words; until 27 Dec the record kept the old words and the new ones were lost |
| ✅ | Forwarded messages are labelled as someone else's words |
| ✅ | You hear something when the model is down, and get told when it is back |
| 🟡 | A short question is answered while a long reply is still being written |
| 🟡 | A second request that stands on its own gets its own turn beside a long one; one that leans on the first waits, with 👀 |
| 🟡 | A question held while every model was down is answered by itself when one is back, once |
| 🟡 | "Pause everything" stops schedules, watches and check-ins until you say resume, restarts included |
| 🟡 | WhatsApp as a second door, off unless you switch it on (checked against a fake Meta only) |
| 🟡 | "Why did you say that?" is answered from the record, without asking a model |
| 🟡 | A file over Telegram's 50 MB gets an hour-long link, if the app is served on a public address |
| 🟡 | Signed incoming webhooks start a job (`STICK_HOOK_SECRET`; off without it) |
| 🟡 | A video, sticker, location, contact or poll it cannot read is said so, not dropped |
| 🟡 | A secure-form link is offered only where its page is actually served |
| 🟡 | A spoken "stop" in a short voice note acts at once |

## Files, pictures, voice

| | What |
| --- | --- |
| ✅ | Files you send are saved and their text reaches the model |
| ✅ | A hostile file name cannot leave the inbox folder |
| ✅ | Pictures reach a model marked `vision: true`, with metadata removed |
| ✅ | PDF, spreadsheet and slides are made and sent to you |
| 🟡 | Voice notes are transcribed (never tried with a real speech service) |
| 🟡 | A voice note is answered by voice when `voice.tts_base_url` is set; "voice off" stops it (never tried with a real speech service) |
| 🟡 | What was heard is shown back when a time, amount or name could be wrong; Hindi script is read as Latin letters |
| 🟡 | "Put this in a doc" under a photo sends a Word file or PDF, with unread spots marked (fake model only) |
| 🟡 | It says when the page runs past an edge of the photo, and which edge (made-up photos only) |
| 🟡 | Photos sent together under "put this in a doc" become one file, a page per photo in order (fake model only) |
| 🟡 | A Hindi or Hinglish message is answered in it |

## Jobs, commands, reminders

| | What |
| --- | --- |
| ✅ | Background jobs: start, list, stop, result delivered |
| ✅ | A job that fails is reported as failed |
| ✅ | Background commands: start, status, list, stop, told when done |
| ✅ | Reminders fire; memory survives a restart |
| ✅ | A hard kill recovers; a second copy refuses to start |
| 🟡 | A stop from the service manager (SIGTERM) is a clean shutdown; until 27 Dec only Ctrl-C was, so every `systemctl restart` read as a kill |
| ✅ | After a restart you are told which background commands were lost |
| 🟡 | The restart message no longer claims an exit status it has no record of |
| 🟡 | After a clean stop of five minutes or more it says so, and whether the server itself restarted; restarts that keep coming are counted ("3 restarts in the last hour") |
| 🟡 | A job cut off by a restart carries on from where it was, or is reported; one caught mid-send is not redone |
| 🟡 | "Keep at this until I say stop" works from chat |
| 🟡 | Voice notes over two minutes are heard a minute at a time |
| 🟡 | Notes about a person or project come in when your message mentions them |
| 🟡 | Jobs keep copies before writing, so "undo what that job changed" works |
| 🟡 | Multi-step jobs leave a draft how-to you can approve with a card |
| 🟡 | Every tool call a job makes is in the action log |
| 🟡 | A quiet chat is summarised just before the provider's prompt cache expires |
| 🟡 | A chat turn stops after 4 minutes and a job after 30, so a hung call cannot block you |
| 🟡 | Reminders can be cancelled and moved, repeats changed, and everyday time phrases are read |

## Safety

| | What |
| --- | --- |
| ✅ | Approval cards; only your tap counts |
| ✅ | Deleting something unrecoverable needs an authenticator, or is refused with the reason |
| ✅ | Dangerous commands are refused outright |
| 🟡 | Test commands given to the code tools run in the shell sandbox with its checks (until 26 Dec they ran unchecked, with your keys visible) |
| ✅ | Command checking matches Python on 1597 test commands, apart from two sentences Python fails to parse |
| 🟡 | Sandbox works on an Ubuntu 24.04 container; background commands not yet tried inside it |
| 🟡 | A key pasted into the chat is redacted before it is stored |
| 🟡 | An approval card expires after 30 minutes and then runs nothing |
| 🟡 | A background job gets no card for a command reaching outside what you asked |
| 🟡 | Home devices through Home Assistant: every change waits for your tap (never tried on a real hub) |
| 🟡 | A hostile repository runs nothing through hooks, submodules, filters or fetches, and a link in it or in a job's folder carries no file tool outside |
| 🟡 | A job's answer is redacted before it is kept or sent |

## Memory

| | What |
| --- | --- |
| ✅ | Facts are saved from plain chat, without asking (this was switched off until today) |
| ✅ | A newer fact retires the older one ("I moved to Pune") |
| 🟡 | The retired fact also leaves your notes page, which is read into recall (until 27 Dec it stayed there) |
| ✅ | Each message gets your standing rules, kept-for-good facts and the facts that match it (before: only the 12 newest) |
| ✅ | Conversation older than 60 messages is kept as a running summary |
| ✅ | Recall answers 21 of 21 on the old Python recall test, with nothing invented |
| ✅ | Old Python chats, memory and reminders carry over |
| ✅ | A WhatsApp chat export you send is learned from after a card, as unconfirmed memory (tried with a real model) |
| ✅ | A group you switch on gets answers when you @mention or reply to the bot there, with no tools and none of your memory (tried with a real model) |
| 🟡 | Earlier talk is searched by words and meaning before every answer, and what bears on it is put in front of the model, dated (measured on two public test sets, see `docs/COMPARISON.md`) |
| 🟡 | "Forget" also removes it from search of past chat, the running summary and the chat's own record (until 27 Dec the last two could still hold it) |
| 🟡 | Search by meaning: every fact is read while they are few; past that a light model picks the ones that answer (tried with 308 made-up facts) |
| 🟡 | Nightly tidy-up of memory: it could never start until 26 Dec, now fixed; code tests only |
| 🟡 | Each night it asks recall for 20 kept facts by their own words, and puts back any the search index lost |
| ✅ | "Tomorrow" and "next Friday" are stored with the real date beside your words |
| ✅ | 20 sample corrections come out the same as in Python |
| ✅ | You can edit your profile notes by chat (`memory_file`) |
| 🟡 | Vault, people, groups, timeline, memory files: merged (ported by `freebuff`) |
| 🟡 | Notes pages keep their last 20 versions; one can be put back after a card, and "forget" clears the page and its old versions |
| 🟡 | After a turn it looks back for a preference you showed, keeping it as tentative and only with your own words as proof |
| 🟡 | A stale fact (a price, a schedule) is offered for updating once, then not for 90 days |
| 🟡 | On Sundays it names promises of yours open for over a week |
| 🟡 | The five built-in how-to guides ship inside the binary (until 26 Dec, morning, they were missing) |

How well facts are picked out of a message depends on the model. Tried with one
real model on made-up messages (recall, corrections, forgetting, forwarded text,
passwords, a long chat); "what did I ask first?" was still answered wrongly.

## Tools

| | What |
| --- | --- |
| ✅ | Each message now carries 60 tool descriptions instead of 99, like Python, so it costs about half as much of a free quota |
| ✅ | Messaging someone else for you: nothing leaves until you tap the card |
| 🟡 | Google mail, calendar, Drive, weather, money, skills, code review, memory and people tools: code tests pass |
| ✅ | Turning something on asks first, including when "undo" would turn it back on |
| 🟡 | Photos of receipts are read and checked (`read_receipt`) |
| 🟠 | Google tools have never run against a real account |
| 🟡 | Web search and page reading: tried on the real internet on 26 Dec. DuckDuckGo and Keenable did not answer from this laptop; the fallback engines did |
| 🟡 | Flight and price tables read cell by cell from a fetched page; the model never writes a number (tried on made-up pages, not real travel sites) |
| 🟡 | Review findings are fixed one at a time, or as a branch of commits |
| 🟡 | A small wasm tool that can only log, inside the shell's sandbox, with its memory capped |
| 🟡 | Several files changed as one on a single card (`edit_code_set`), finding a tool by what it does (`tool_search`), and refusing a how-to guide that could talk the agent into harm |
| 🟡 | A map of a project, a job in its own git worktree, a review before a push, a repository's own rules checked, a script proved on a throwaway copy |

## Upkeep and deployment

| | What |
| --- | --- |
| ✅ | One 19 MB binary that runs on Debian 11 and Ubuntu 24.04 |
| 🟡 | A model's context window and whether it sees pictures are read from the models.dev catalogue when the config leaves them out (tried on a saved catalogue) |
| 🟡 | Install script, systemd unit, rollback, database backup before replacing Python (tried into a temporary folder, not a real server) |
| 🟡 | "Update yourself" waits for running jobs, up to 30 minutes, before it restarts |
| 🟡 | Disk guards, config rollback, crash notes, key rotation, folder permissions |
| 🟡 | A chat line that meets a full disk is held, and written back in its place once there is room, restarts included |
| 🟡 | `doctor` lists model keys by pool, naming empty variables, and counts saved secrets too short to be masked, without their names |
| 🟡 | Weekly database backup, nightly clean-up, weekly usage summary (none of these ran until 26 Dec) |
| 🟡 | Each message is offered only the everyday tools (35, about half the old size); the rest are named in one line and offered for six turns once a search finds them. His mail, calendar, Drive and the sign-in tools, which were registered but never offered, can now be reached |
| 🟡 | A command can call an API with one of his saved keys through a gateway on the box (`$STICK_KEYS`) without the key entering its environment or output (tried against a stand-in API) |
| 🟡 | A nightly encrypted copy of the database and his notes pages sent silently to his chat, the key sent once; `stick restore-backup` opens it (tried with a stand-in chat, not real Telegram) |
| 🟡 | Turns, finished and failed jobs and provider errors are counted each day; until 27 Dec nothing counted them, so the weekly summary and the doctor always said 0 turns |
| ⬜ | Trial run on your server with your bot |
| 🟡 | Ask it to update itself: a card, then a root service pulls a root-owned checkout and rebuilds (run by hand in a container; the systemd trigger has never fired on a real server) |
| 🟡 | With no owner set at install, it answers nobody until sent a one-time code from the server, then asks its setup questions in the chat |
| 🟡 | WhatsApp switched on or off, and who may use it, by asking; its keys are only entered on the server |
| 🟡 | Traces to an OTLP collector (`telemetry.otlp_endpoint`); off by default, code tests only |
| 🟡 | Named read-only tools lent to another agent program over MCP, loopback and token only (`STICK_MCP_TOKEN`); off by default, code tests only |
| 🟡 | A hosted tool server that needs a sign-in sends him a link in the chat; he pastes back the address his browser lands on, and the token is kept and refreshed (tried against a fake sign-in server only) |

## Added late on 26 Dec (code tests only, fake model)

| | What |
| --- | --- |
| 🟡 | Free providers are paced: the rate is learned from "too many requests", keys under one account share it, and daily budgets you set are kept |
| 🟡 | A silent provider is dropped early, and a second one is raced after 5 seconds |
| 🟡 | A changed fact replaces the old one, by rules, without a model call |
| 🟡 | A tool call the model typed out as text is run; a cut-off answer is asked for again |
| 🟡 | A link you ask about is read before the model answers |
| 🟡 | A plain "remind me" the model only talked about is set from your own words |
| 🟡 | A long job says it is still going; three refused cards in a row stop it |
| 🟡 | The people in your life are in the chat prompt |
| 🟡 | A long job is summarised as it nears the model's window (the `context:` setting was never read, so this only happened after a provider refused) |

## Added on 27 Dec (code tests only, fake model)

| | What |
| --- | --- |
| 🟡 | Recall grows with the model's window, up to about 12,000 tokens; small on a model with a daily token budget |
| 🟡 | Albums, forwards, cut pastes and queued lines get one reply; an edited message is read as an edit |
| 🟡 | Claude through its own API, with prompt caching (never run against the real service: no key here) |

## Ported but never switched on (found 26 Dec, night)

About 250 functions were ported and nothing called them. The serious ones:

| | What | State |
| --- | --- | --- |
| ✅ | The full instructions to the model (rules, today's date, your memory files) were replaced by a one-paragraph stub | Fixed |
| ✅ | Secrets were sent to the model provider as typed | Fixed |
| ✅ | Saved logins: stored unencrypted, and Python's encrypted file read as empty | Fixed |
| ✅ | Log lines kept credentials nobody had registered | Fixed |
| ✅ | Model calls were never counted, so the daily budget never stopped anything | Fixed |
| ✅ | No command history, no self-check of the server | Fixed |
| 🟡 | The web browser: no browser tool was connected at all | Connected; the driver checked against a real Chromium 159. The server needs Chromium installed |
| 🟡 | External tool servers (MCP) listed in the config were ignored | Connected, with approval cards |
| ✅ | A blocked job never resumed when you said the access was in place | Fixed |
| ✅ | A request the model called too long failed instead of being shortened | Fixed |
| ✅ | After a crash it did not say how long it had been down | Fixed |
| ✅ | With no model that can see pictures, sending one broke the turn | Fixed |
| 🟡 | Your settings for switched-off tools, the shell, web search, network rules and speech were ignored | Applied |
| 🟡 | A job's answer could read out its folder path | Removed; the file name stays |
| 🟡 | The memory guard watched the whole server's RAM, not the service's own cap (`Python` too) | Fixed in `Rust` |
| 🟡 | `SOUL.md`, your voice rules, was never created or sent to the model | Fixed |
| 🟡 | Hinglish was not recognised, so replies were not asked for in it | Fixed |
| 🟡 | "The worker is running" sentences reached you | Fixed |
| 🟡 | Voice notes: no spoken answer, no echo of what was heard, no Latin letters | Fixed |
| 🟡 | A photo to "put in a doc" was only described | Fixed |
| 🟡 | Weeks of chat were never folded, and naming a known person again was not noted | Fixed |

Still missing from that list, all small:

- Old files are not indexed by asking; only files you send are.
- Spoken replies use only a speech service; the free local voices were not ported.


The check for uncalled functions goes by name, so one that shares its name with
another can still hide.

## Found on 26 Dec while carrying over old fixes, and fixed

| | What |
| --- | --- |
| ✅ | After any restart, every reminder and the upkeep were held for good: the clock check mistook the restart for a wrong clock |
| ✅ | A message cut off by a crash was dropped without a word, and a group message could be dropped because a private one had the same number |
| 🟡 | A job waiting for memory or a free slot was never started, or was written off at a restart |
| 🟡 | A limited job (from a webhook) got the browser and outside tools back after a resume, retry or restart |
| 🟡 | A dead Telegram poller was reported as healthy: the last poll time was never recorded |
| 🟡 | A long log line was cut mid-way and could not be read |
| 🟡 | An unknown time zone was used as UTC without telling you |
| 🟡 | Silence in a voice note could be written down as words |
| 🟡 | To-dos and projects could be listed but never added or finished |

## Found with a real model and fixed

| | What |
| --- | --- |
| ✅ | A set reminder was reported as "not recorded", and links were replaced as "misattributed" |
| ✅ | A reminder for "in 2 hours" could fire immediately |
| ✅ | "I'll tell you when it ends" after starting a command was sent back as an empty promise |

## Last real-model run

Forwarded orders were refused, rapid messages were all answered, files were read,
strangers got silence, and a job killed half way ran again and delivered its file.
Fixed from that run and re-run: an essay job gave up because web search was
unreachable, and a job restarted in its first step was written off and reported
twice.

A second run, on reminders: "cancel that" added a second reminder instead of
cancelling, and moving one to Friday got nowhere. Both fixed and re-run. Reading
the code then showed that a job set for a time inside quiet hours was skipped,
and a one-off lost; it now runs at your time.

Fixed since, covered by tests but not re-run with a model: a job waiting on a slow
command, "why did you say that", a false "Saved"/"Done"/"Completed", an address
such as example.org being cut in half in a reply.

## Memory use (measured 26 Dec, this laptop)

| | Rust | Python |
| --- | --- | --- |
| Idle after one chat | 22 MB | 116 MB |
| 8 agents working | 30 MB (94 MB with their 8 shell commands) | not measured |

## The name

The old name is gone from the files. An install made under the old name is no
longer upgraded by itself: its folders, database and settings would have to be
renamed by hand first. Git history and old branches still carry the old name.

## Left out on purpose (for now)

Phone app and its API, developer-only scoring tools, rehearsal, desktop and
phone control. See `PORT.md`.

## Not done yet

- Pairing for unknown senders (approved from the phone app, which is left out).
- `Python`'s project score, and page watching's extras.
- Speaking as your own Telegram account (userbot), agent-to-agent protocols, the
  shared key gateway for several installs. All are off by default in `Python`.
- The 95 rules in `docs/VISION.md`: 88 are ticked with a test. The other 7
  (V07, V31, V73, V90, V92, V94, V95) are principles no single test can prove.
- In a group it sees only messages that @mention it or reply to it, so it cannot
  summarise talk it was not part of.
- `messaging_admin` (switching channels on by chat) and Python plugins.
  Channels and settings are set on the server.
- Old branches from the `Python` days: their fixes are carried over, one by one
  (`rust/WIP_AUDIT.md` on branch `work/rust-agy5` says which were skipped).

## Python

Removed from `main` on 26 Dec. The branch `python-final` keeps the last state
with it, as the reference for anything still to port. The old phone app embedded
that code, so it builds only from there.

## Numbers

- Tests: 712 passing, 0 failing.
- Code: about 165,000 lines of Rust, tests included; the Python it replaced was about 186,000.

## How to deploy

See `DEPLOY.md`.
