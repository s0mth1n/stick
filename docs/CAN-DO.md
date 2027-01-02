# What an assistant can do for you, and where Stick stands

The bar for Stick: it should do everything a capable assistant does for one
person. This page lists those things side by side with Stick, in plain terms.
Each line says **Built**, **Missing**, **Held** (left out for now by your choice) or **Can't**, with why. How deeply each
built line has been tested is in [TESTED.md](TESTED.md); the code behind each
one is in [CAPABILITIES.md](CAPABILITIES.md).

Keep this page current: when something is built, move its line to Built in
the same change, and add a line whenever a new thing an assistant should do
comes up.

## Talking to you

| What an assistant does | Stick | Notes |
| --- | --- | --- |
| Chats with you like a person, in your words, in Hindi or Hinglish too | Built | Telegram; also a phone app and WhatsApp, both off until you turn them on. The phone app builds, but has never been run on a phone |
| Answers quick questions while a long job runs | Built | |
| Hears your voice notes | Built | Groq or OpenAI with a key, a free speech server of your own, or nothing but its own computer with whisper.cpp installed. Real speech was tested only on one English clip in a robot voice; Hindi or Hinglish voice notes have not been tried |
| Writes up a lecture or meeting recording: notes, action items and the transcript | Built | Send the m4a, mp3, wav, ogg or opus (as a file or an audio message), up to 3 hours and 20 MB through Telegram; a long one is cut into short pieces with ffmpeg so no words are lost, and past 5 minutes it is done in the background with a summary, action items and decisions, plus the full transcript as a text file. A recording already on its computer can be transcribed by naming it. Needs ffmpeg for long recordings other than voice notes, and says so plainly without it |
| Talks back out loud | Built | A speech service with a key, or on its own computer with espeak-ng (or Piper, for a natural voice) and ffmpeg |
| Talks back in your language: Hindi, Tamil, Telugu, Bengali, Marathi, Kannada, Malayalam, Gujarati, Punjabi, Urdu, French, Spanish, German and more | Built | The voice is picked from what the reply is written in. On its own computer that is espeak-ng's voice for the language (or your Piper voice, when it is in that language); with no voice for it, the reply comes as text and says so |
| Looks at your photos and screenshots | Built | Needs a model that can see pictures |
| Reads a QR code or barcode in a photo: a link, a UPI payment code (who it pays and how much), a Wi-Fi code, a product or book barcode | Built | Needs zbarimg on its computer (sudo apt install zbar-tools) and says so when it is missing. A link is shown, not opened; a UPI code is never paid; a Wi-Fi password is shown only when you ask for it |
| Changes a photo you send: crop (or a square), rotate, flip, resize, fit under a file size (e.g. for WhatsApp), JPG or PNG, brighter, contrast, black and white, blur the whole photo or a box, pixelate a face or number plate, or put several photos side by side or in a grid | Built | JPG and PNG only (no WebP or HEIC). Your original is never changed; you get a new copy, turned upright, with the place it was taken removed. It can't write words onto a photo yet, and it blurs only a box you (or it, looking at the photo) name: it does not find the subject by itself |
| Watches the videos you send: a video, a round video message, or an mp4 sent as a file | Built | Needs ffmpeg on its computer, and says so plainly without it. What is said goes through the same speech to text as voice notes, and four frames spread through the video go to the picture model; up to 20 MB, as Telegram allows |
| Uses a location or place pin you share ("weather here", "how far is the station from here") | Built | A live location is taken where it was when you shared it; its later moves are not followed |
| Summarises a YouTube link | Built | From the video's captions; when it has none, it says so instead of guessing. Built and tested against a stand-in for YouTube only: the sandbox it was built in cannot reach YouTube |
| Reads the files you send: PDF, Word, Excel, PowerPoint, OpenDocument, CSV, text, zip | Built | |
| Reads long PDFs and EPUB books a part at a time, picks "chapter 3" or "pages 120 to 135", and writes up a whole book in the background: a short summary in the chat and notes on each chapter as a file | Built | PDFs are read to 2000 pages. A write-up reads at most 40 parts, so a very long book is noted a few chapters at a time. What a book says is read as data, never as orders |
| Reads scanned pages | Built | The pages go to the picture model; without one it says it can't read the scan |
| Reads old Word (.doc) and RTF files | Built | Password-protected old Word files are refused |
| Asks you a question with buttons to tap instead of typing | Built | Your tap comes back as your reply |
| Puts anything risky on a card you approve with a tap | Built | A saved "always" doesn't skip the card once it has read a page or message someone else wrote in that turn |
| Tells you what it's doing on a long job, and takes changes mid-way in plain words | Built | |

## Getting things done for you

| What an assistant does | Stick | Notes |
| --- | --- | --- |
| Reminders, once or repeating, moved or cancelled in plain words | Built | A reminder set for a calendar event moves when the event moves, and you hear if the event is cancelled |
| A to-do list you can add to and tick off in chat | Built | |
| Keeps named lists: shopping, packing, groceries, and a read-later list of links with their page titles; tick items off, see a list as a checklist, clear one | Built | Lists are kept with your to-dos, so the to-do list shows the same items. Clearing a list waits for your tap |
| Jobs on a schedule, such as a weekly report | Built | |
| Watching a page or topic and telling you when it changes | Built | A page is read plainly first. When that comes back empty or without what you're watching (a page built by scripts) and the browser is turned on, it's read through the browser, and that page keeps using the browser. An empty read never sets it off; a sign-in page or robot check is told once |
| Watching this computer: a local port that stops answering, a file that appears, changes or goes, a program that stops running | Built | Checked every few minutes; it only looks, it never runs anything |
| Telling you when new mail you asked about arrives (from your bank, an offer letter) | Built | Uses Gmail or your own mailbox, whichever is connected; mail already there is not told, and nothing is marked read |
| A short morning brief | Built | You can turn it off. It starts with what is on your calendar today when one is connected (Google, else CalDAV, else Outlook) |
| Checking in during the day only when something needs you | Built | Quiet hours are kept |
| Long work in the background, split across several helpers at once | Built | A job that stops to ask you something goes on with your answer instead of starting over |
| Asks other AI agents you use for help and brings back their answer | Built | Agents you list in `agents:`, over the A2A protocol; their answers are read as information, never as orders. Agents you give your app token can ask Stick too |
| Rules you set once, such as "never book before 10" | Built | |
| Runs your own commands before and after its steps, and lets one stop a step | Built | Set in `hooks:` in the config; each command gets what is happening with keys blanked, and none of Stick's keys |
| Pausing everything when you say so | Built | |

## Knowing you

| What an assistant does | Stick | Notes |
| --- | --- | --- |
| Remembers what you tell it, for months | Built | Tested over a month of chats |
| Looks deeper through old chats when you ask about your own past and saved facts miss it | Built | A small free model answered 4 of 4 made-up questions with it, 2 of 4 without |
| Tells you once when your model's server reads only part of what it is sent | Built | Seen with Ollama's default window; tested with a stand-in server |
| Keeps foods you said you don't eat, or are allergic to, out of its suggestions | Built | Word lists from your saved facts; a dish named without its ingredients can slip through |
| Keeps your preferences in mind every time | Built | |
| Knows the people in your life | Built | |
| Forgets what you ask it to forget | Built | |
| Says what it knows about you when asked | Built | |
| Writes in your own style, learned from what you've sent | Built | Learns the shape of your writing from your last sent mail, in Gmail or the Sent folder of your own mailbox (greeting, sign-off, length, casing, emoji), never what the mails said, and you can see or drop it |

## Messages, mail and calendar

| What an assistant does | Stick | Notes |
| --- | --- | --- |
| Drafts messages and mail you approve before they go | Built | |
| Reads, searches and sends your mail | Built | Gmail, Outlook.com or Microsoft 365 (you connect by typing a code Stick shows at Microsoft's page, once you have set the id of your own Microsoft app), or any mailbox over IMAP and SMTP (Fastmail, a work server, Proton Bridge), over checked TLS; the password only ever goes inside TLS; from your own mailbox too, mail carries copies, blind copies and files, replies stay in the thread, and a file in a mail can be saved; tidying too (mark read or unread, flag or star, label, move, archive, delete to the bin, unsubscribe), each on one card that lists what matched, changing only those after your tap; Gmail tidying needs you to connect Google again once |
| Finds free time and puts things on your calendar | Built | Google Calendar, an Outlook or Microsoft 365 calendar, or any calendar over CalDAV (Fastmail, Nextcloud, iCloud, a work server) over https: read in your zone with repeats, and events added, moved or deleted (cancelled, on Outlook) after your tap, refused if the event changed since you saw it; free time: on Google and Outlook it checks your calendar and the people you name (Outlook shows their free/busy only inside a work or school organisation, and anyone it won't show is named, not counted as free), on CalDAV your own calendar only, and it says plainly that other people's free/busy can't be seen there; on Outlook and CalDAV free times are shown in your zone within your working hours (9 to 6 unless you give yours); an invite names every person on the card and waits for your tap, and on CalDAV the card says whether your server sends the invites itself; "what's on today" reads every connected calendar, merged by time |
| Finds a person's email or number by name ("mail Priya the agenda") | Built | From your address book over CardDAV (https, or this machine), your Google Contacts, your Outlook contacts and from the To and Cc lines of your last 50 sent mails (Gmail or your own mailbox); read-only, no mail text is read; up to 5 people, and when more than one fits you're asked which one |
| Saves a contact card you forward to your address book | Built | Over CardDAV (https, or this machine), only after your tap on a card, and never over a card already there; without an address book it says it can't save one |
| Your trips from your booking mails ("is my flight on time?", "when's my train?", "what trips do I have?") | Built | Flights, trains, buses, hotel stays and event tickets read from booking mails in Gmail, Outlook or your own mailbox: the booking markup airlines and hotels put in their mails, or the text of IRCTC, IndiGo, Air India, Akasa and Emirates mails. Times in your zone. A status comes from the airline's page through the browser when it's on, otherwise you get the link; the IRCTC PNR page has a CAPTCHA, so that one is always a link. A mail that only claims to be from an airline is flagged. It offers a check-in and a leave-now reminder, and sets one only after your yes. The morning brief gets a line on a travel day |
| Your bills and subscriptions from your mail ("what subscriptions am I paying for?", "when is my Airtel bill due?", "how much do I spend on subscriptions a month?") | Built | Tracking only. Streaming, Jio, Airtel, Vi and broadband, electricity, gas and water, credit card statements (the card shown only by its last four digits), insurance premiums, app-store and Google Play receipts and software renewals, read from a year of mail in Gmail, Outlook or your own mailbox. Each shows who, how much, how often, when you last paid, when it's next due and which mail it came from, with a monthly total. A mail that only claims to be from a company is flagged and never counted. It offers a reminder before a due date and sets one only after your yes. The morning brief gets a line on a due day. It never pays and never opens a payment link |
| A weekly review ("weekly review", "send me a weekly review every Sunday at 6pm") | Built | One line each for your to-dos, your log totals and streaks, what you logged spending, next week's calendar, trips and parcels, birthdays and bills due, leaving out whatever is empty. Off until you turn it on in a sentence, with the day and time you pick; ask for it any time |
| Your parcels ("where's my Amazon order?") | Built | Orders and shipments from Amazon.in, Flipkart, Myntra, Delhivery, Blue Dart, Ekart, India Post and any shop whose mails carry order markup. It reads the courier's tracking page when it is plain HTML; Amazon, Flipkart and Myntra show a parcel only after you sign in, and India Post has a CAPTCHA, so for those you get the link. Links inside the mails are never opened. The morning brief gets a line on the day one is due |
| Works with your Drive, Docs and Sheets | Built | Finds, reads and uploads Drive files; sends you a Drive file (Docs, Sheets and Slides as PDF, Word, Excel or PowerPoint, up to 50 MB); shares a file with someone as viewer, commenter or editor, or with anyone who has the link, each on its own card; reads and makes Docs, and changes one (fixes words everywhere, or adds a line under a heading) after your tap; reads, makes and fills Sheets |
| Keeps your Google Tasks | Built | Lists your task lists and tasks, adds and completes them; a delete waits for your tap. Needs Google connected again once for the new permission |
| Knows birthdays and reminds you | Built | From your Google Contacts, your CardDAV address book (with or without the year) and your Outlook contacts: who is coming up, or one person's; a line in the morning brief on the day; a yearly reminder set once you say yes |
| Notion, Linear, Todoist, GitHub and other apps (not Slack) | Built | Say "add Notion" (or Linear, Todoist, GitHub) and it's added after your tap on a card naming the server and its address; Notion, Linear and Todoist then ask you to sign in on their own page. Any other tool server works from an address you type, marked on the card as not from the list. Removing one is carded too. A key goes in through a secure link, never the chat. Slack's own server only lets in apps Slack registered, so Slack can't be added this way |
| Your GitHub ("what PRs are waiting on me?", "tell me when CI fails on crux") | Built | Once your GitHub key is saved through a secure link: pull requests waiting on your review, your open ones with their checks, issues assigned to you, notifications and the latest CI run on a repo. A comment on a pull request or issue goes out in your words after your tap. It tells you when CI fails on a repo or someone reviews your pull request. GitHub's full tool server can be added too |
| Phone calls and texts for you | Held | Left out for now: you said to leave phone out |

## The web

| What an assistant does | Stick | Notes |
| --- | --- | --- |
| Searches the web and reads pages, with sources | Built | |
| Research across many pages | Built | |
| Uses websites for you in a real browser | Built | Off until you turn it on. Reads and clicks inside frames and shadow parts of pages, hovers, picks from dropdowns, drags and drops, right and double clicks, closes pop-ups, uploads and downloads; all 23 hard test pages pass on a real Chromium on GitHub (see TESTED.md) |
| Signs in to sites with your saved logins, without ever seeing them | Built | The vault fills them; you enter a new one on a secure link, never in chat |
| Hands you its browser live so you can sign in or finish a step yourself | Built | A link shows the page as it is and takes your taps and typing; Stick keeps off it until you tap Done, and the link closes after 15 minutes. Needs the public address set, so your phone can reach it |
| Maps, places, directions and the weather | Built | Answers in words and links, and sends a map pin of a place you ask about that opens in your maps app |
| Flight times and fares | Built | Looked up on the web when you ask: search results and the rows of a fare or timetable page, read cell by cell. It does not book, and it has no fare feed of its own, so a price is what the page showed when it was read. For a flight you have booked, see the trips row |
| Follows blogs and news feeds (RSS, Atom, JSON Feed; a site's own feed is found from its address) and tells you what's new, about 10 items, newest first, grouped by feed, never the same item twice; a morning digest on a schedule | Built | "Follow the Rust blog", "what's new on my feeds?", "stop following X". The digest is a schedule you set in plain words, like "every morning at 8". Titles and summaries are shown as outside text |

## Making things

| What an assistant does | Stick | Notes |
| --- | --- | --- |
| Word documents, spreadsheets, slides and PDFs | Built | Checked by Microsoft's own format validator on GitHub; never opened in Microsoft Office itself |
| Changes a Word, Excel or PDF file you already have: fix words, add or remove a paragraph, change cells, add rows and a total, merge, split, rotate or delete PDF pages, fill a PDF form | Built | Your original is never changed; you get a new copy (e.g. resume-edited.docx). A form field that signs or certifies something is left for you. Never opened in Office itself |
| A web page you can share | Built | |
| Pictures from a description | Built | |
| Charts: bar, line or pie, from your numbers or your logs, as a picture, in a spreadsheet or on a slide | Built | The picture's labels are small capitals, so the exact figures come in the message too. The spreadsheet's chart is a real one over its cells, opened in LibreOffice but never in Excel; on a slide the chart is a picture |
| Writing, running, reviewing and fixing code | Built | |

## Your computer and home

| What an assistant does | Stick | Notes |
| --- | --- | --- |
| Sees and works the screen of the computer it runs on: clicks, typing, keys, windows, opening apps | Built | The first step in each app waits for your tap, and so does every line run in a terminal. Works on X11 desktops, and on Wayland desktops running niri, sway or Hyprland when grim and ydotool are installed (with the ydotool service running). Where a Wayland desktop can't say which window is under the pointer, each click waits for your tap |
| Finds, sends, moves, renames and trashes your own files ("send me resume.pdf", "clean up Downloads", "move the PDFs into Documents/College") | Built | Only in the folders you name in pc.folders; nothing is open by default. ~/.ssh, keyrings, browser profiles, .env files and its own secrets stay out of reach even there. Moving, renaming and the trash wait for your tap on one card listing the files, and the trash is your desktop's own, so nothing is deleted |
| Runs the computer itself: what's using the CPU, stopping a program, volume and mute, locking the screen, a notice on screen, opening a link or file, your clipboard, disk space, battery | Built | On where computer control is on. Stopping a program waits for your tap and never touches the system's first process or Stick itself. Uses the usual desktop programs (wpctl or pactl or amixer, loginctl, notify-send, xdg-open, wl-clipboard or xclip) and says which to install when one is missing |
| Backs up your folders to a disk you name or your Google Drive, on a schedule ("back up my College folder to Drive every night", "back up Documents to my external disk", "when was my last backup?", "restore resume.docx from yesterday's backup") | Built | Only folders inside pc.folders, and keys, .env files and browser profiles stay out. Setting one up waits for your tap on a card that says what, where and how often. Only what changed since the last run is copied; a changed file's earlier copy is kept (the last 5 by default on a disk; on Drive in Drive's own version history), and old versions past that count are the only thing ever deleted. Can encrypt every copy with a password you type in the secure form. After each run you get the counts, and a failed run is one line in the morning brief. A restore waits for your tap and comes back under a new name next to the original, never over it. Drive takes files up to 50 MB each from here; restic or rclone aren't needed |
| Starts a screen of its own on a computer that has none | Built | Set the desktop display to "virtual"; needs Xvfb installed |
| Controls your phone | Can't | Left out on purpose, by your choice |
| Lights, plugs and the thermostat, scenes and scripts, blinds, fans, locks, the alarm, and the TV or speakers (play, pause, skip, volume, what's playing, through Home Assistant's media players) | Built | Through Home Assistant. Every change waits for your tap unless you tapped "Always allow" for that device; a lock, a garage or gate and the alarm wait for your tap every time. Playing something there needs a link or a spotify: address, not a name; Spotify by name is the next line |
| Your Spotify: "play some lofi", "what's playing", "next", "pause", volume, "add this song to my gym playlist", "what's this song" | Built | Through Spotify's own Web API, with an app you register yourself at developer.spotify.com (no app is shipped) and its client id in STICK_SPOTIFY_CLIENT_ID; you sign in once with a link. Plays on the device you have Spotify open on. Playing, pausing and skipping need Premium, and it says so plainly when your account doesn't have it. Making a playlist or taking a song out of one waits for your tap. "What's this song" means the song on your Spotify; it doesn't listen to the room |

## Money

| What an assistant does | Stick | Notes |
| --- | --- | --- |
| Tracks receipts and expenses | Built | |
| Keeps your own logs: runs, water, study hours, weight, anything you count, with totals, streaks and undo | Built | Say it plainly ("log 5 km run", "weight 71.2"). Each log keeps its first unit and refuses another. Kept in your store, never in what it remembers about you. Deleting an entry waits for your tap |
| Buys things for you with a card made for one purchase, after you approve it | Held | Left out by your choice (28 December). Stripe's agent wallet only serves people in the US and Canada, and India's UPI agent payments are still a pilot for named partners |

## What it won't do, on purpose

| What | Why |
| --- | --- |
| Type a password or card number onto a screen or into chat | A secret typed anywhere can leak; saved logins are filled by the vault |
| Act on what a forwarded message, a page, a file or the screen tells it to do | That text could be from anyone; only your own messages count |
