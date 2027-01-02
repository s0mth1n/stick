# Where Stick stands (2 January 2027)

Work on Stick was paused on 30 December and picked up again on 1 January. This page says where it stands and how to pick it up after a break.

## What came in on 1 and 2 January

On main, each with its tests: the start of each model request kept the same from message to message so a provider's prompt cache is hit, with cached tokens counted in the usage report; location pins, contact cards, videos, round video notes and YouTube links sent in Telegram; editing Word, Excel and PDF files he sends into a new copy; inbox clean-up (archive, delete, label, mark, move, unsubscribe) from one card, for Gmail and his own mailbox; home control for lights, scenes, blinds, fans, locks, the alarm and media; photo edits; Outlook mail, calendar and contacts over Microsoft Graph; his own files and the PC itself (volume, lock, clipboard, processes, the trash); long recordings in any format written up in the background; every connected calendar in "what's on today"; personal logs with totals, streaks and charts; trips and parcels read from booking and order mails; Google Docs editing, Drive sharing and downloads, Google Tasks, Google Contacts and birthdays; adding apps like GitHub and Notion from the chat, with a small GitHub tool; QR codes in photos; voice replies in their own language; named lists with read-later; bills and subscriptions tracked from mail with a weekly review; RSS and Atom feeds with a digest; long PDFs and EPUB books written up in the background; meeting times and invites on Outlook and CalDAV; page watches read through the browser when a page is built by scripts; backups of his folders to a disk or Drive; and Spotify. Before that, on 1 January: mail over TLS, cc, bcc, files and threaded replies for his mailbox, a CalDAV calendar, contacts by name, screen control on Wayland, jobs that wait out a model outage, and several screen steps at once.

Many of these talk to services that were only tried against stand-in servers on the test machine: Outlook, Google's new calls, GitHub, Spotify, Home Assistant, carriers' tracking pages, YouTube captions, feeds and CardDAV. docs/TESTED.md says which.

## What it is

Stick is a personal assistant that talks over Telegram and runs on one small computer. The current program is the Rust workspace in `rust/`. The Python program in `backend/` is the older version it replaced, and the Android app in `android/` is built but has never been run on a phone.

## What is built and how far it is tested

- [docs/CAN-DO.md](docs/CAN-DO.md) lists what Stick can and can't do. Every "Missing" item there is built. What is not built is left out on purpose: phone calls and texts, control of a phone, and paying for things.
- [docs/TESTED.md](docs/TESTED.md) says how each part was tested and how deeply: automated tests, live runs on real models, and what was only tried against a stand-in.
- [docs/COMPARISON.md](docs/COMPARISON.md) compares Stick with other open-source assistants. Of 124 rows, 114 are built, 1 is partial, 1 is not built and 8 are left out on purpose.
- [docs/SIDE-BY-SIDE.md](docs/SIDE-BY-SIDE.md) has the head-to-head runs against other agents and the hosted-model scores.
- [PROVENANCE.md](PROVENANCE.md) credits every idea taken from another project.

The full test suite passes on main, apart from one test that only passes when it is not run as root (`tools_verifycode::tests::a_script_runs_on_a_copy_and_a_broken_one_stops_at_three`). The GitHub `ci` workflow passes on main.

## Latest real-model results (NVIDIA's free API, run on GitHub)

- **Qwen 4 35B, on 2 January's main (after the new tools up to the apps and QR codes):** everyday checks 14 of 14, questions about his past 4 of 4 with the deeper search (3 of 4 without it, the miss being the free tier saying no model was reachable), advice that uses what he said before 6 of 6, and the side-by-side run passed.

- **Qwen 4 35B, on 1 January's main (morning):** everyday checks 13 of 14, questions about his past 4 of 4, advice that uses what he said before 6 of 6, and the side-by-side run passed. The everyday miss was Stick's own diet check misreading a curly apostrophe, and the side-by-side showed a PDF refused five times for its text coming under another field name. Both were fixed.
- **Qwen 4 35B, rerun on 1 January's main (afternoon, with those fixes):** advice 5 of 6, everyday 11 of 14, past questions 3 of 4, and the side-by-side run passed, with the Manali packing list made and the diet check passing. Three everyday misses and the past-question miss were NVIDIA's free tier answering that no model was reachable, not a wrong answer. The advice miss (the model said it didn't know his book taste right after it was looked up) is now caught and asked again; that fix has not been rerun on the hosted model.
- **GLM 5.3 Flash, partial (30 December; a full rerun was started on 1 January):** the advice run scored 5 of 6 with the look-up and 0 of 6 without it. The sixth timed out because the free tier was slow. The other three runs (everyday, past questions, side by side) were cancelled when work paused, so GLM is unmeasured there.

## Unfinished

- **Branch `where-looked`, a stale copy.** It is an earlier copy of work that is already on main as `where-looked-2`. Nothing in it needs merging.
- **Branch `bench-recall-many`, not merged and not meant to be.** It holds a benchmark workflow that would download the LongMemEval set. That download is not allowed in this setup.
- **Row 87 in COMPARISON (native Gemini and Bedrock) is partial.** It has only been tried against a stand-in server.
- **LongMemEval memory score:** not measured.
- **Android app:** never run on a phone.
- **Models on the newest tools:** the 2 January hosted run was before bills, feeds, books, meetings, backups and Spotify landed. None of the hosted checks exercise those tools yet.
- **Reminders by place** ("remind me when I get home") are not built. They would need either his Home Assistant phone app's location or following a live location he shares; both touch his phone's location, so it is his call.

## What only the owner can do

- Add a Gemini or Bedrock key as a GitHub repository secret, if row 87 should be tested for real. The NVIDIA key is already a secret.
- Run the Android app on a phone.
- Decide whether phone calls and texts, phone control or payments should ever come in. Today they are left out by choice.
- Connect Google again once, so the token carries the new permissions (mail clean-up, Drive, Tasks, contacts). Until then those tools say so and the rest keep working.
- To use Outlook: register an app in Microsoft Entra with public client flows on, add the delegated Mail.ReadWrite, Mail.Send, Calendars.ReadWrite, Contacts.Read and offline_access permissions, and put its client id in STICK_MS_CLIENT_ID.
- To use GitHub: make a token and enter it through Stick's secure link as GITHUB_TOKEN (needs public_base_url set on the box).
- Set `pc.folders` to the folders Stick may reach on his computer, and install zbar-tools (QR codes), ffmpeg (videos and long recordings) and espeak-ng (voices in more languages) if they aren't there.
- Try screen control on a real Wayland desktop; it was only tested against stand-ins.
- To use Spotify: create an app at developer.spotify.com with `http://127.0.0.1:8977/callback` as its redirect, put its client id in STICK_SPOTIFY_CLIENT_ID, and say "connect Spotify". Playback needs Premium.
- For encrypted backups, set a backup password through the secure link and keep it safe: without it the backup can't be opened.
- Say whether reminders by place should come in, and how (Home Assistant's phone app or a shared live location).

## How to pick it up again

1. Build and test from `rust/`: `cargo test --locked --no-fail-fast`. Expect only the root-only failure named above when run as root.
2. Rerun the hosted-model checks from the Actions tab (workflow `hosted-model.yml`, model `qwen/qwen4-35b-a3b` or `z-ai/glm-5.3-flash`, which `both`) at a quiet hour, when the free tier answers fast.
3. After each round, update docs/TESTED.md, docs/CAN-DO.md and PROVENANCE.md.
