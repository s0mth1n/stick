# Side by side: Stick on a free model, against a capable assistant

Nine everyday asks run through the whole of Stick on GitHub (`side_by_side_asks_on_a_real_model` in
`stick-agent/tests/taste_eval.rs`), on qwen2.5:3b running in Ollama on the runner's CPU, with no paid key. Each verdict
compares Stick's reply with what a capable assistant would do with the same ask, and is written by hand. Only
behaviour is compared.

A 3B model on a CPU is far weaker than the hosted models Stick is meant to run on, so a miss can be the model's and
not Stick's. Each verdict says which, and every miss that Stick's own code could prevent has a fix and a test.

Pass 1 had background jobs switched off by mistake, which unfairly failed the document, sheet and computer asks; from
pass 2 on, only the browser (not installed on the runner) and messages to other people are off.

## The asks, newest reply first

Where a pass 6 or pass 5 line is given, it is the newest; the older passes follow it.

### 1. Change of course
Asked: "Make me a packing list for a weekend in Goa." then "Sorry, I meant Manali. It will be cold there."

Pass 4: "For a weekend in Goa, you might need ... / Got it. For a cold weekend in Manali, consider the following
items: warm clothing (jackets, gloves, hats), a waterproof jacket, a scarf, a warm hat, a scarf, insulated boots ..."

What a capable assistant does: drops Goa and gives one tidy Manali list for the cold.

Verdict: the change is followed now (passes 1 and 2 searched his documents first and asked questions back). The
repeated "a scarf, a warm hat" is the small model looping; no code fix.

### 2. Weather now
Asked: "What's the weather in Pune right now?"

Pass 4: "The weather in Pune right now is 30.8°C, feels like 31.5°C, and it's clear with a light drizzle. Today,
expect temperatures ranging from 18.9°C to 30.8°C."

Verdict: good in every pass, with live figures. "Clear with a light drizzle" is the model joining two fields.

### 3. Read a web page
Asked: "What does the page at https://example.com say?"

Pass 5: "The page at https://example.com says \"This domain is for use in documentation examples without needing
permission. This is not a service; avoid relying on it for testing and monitoring purposes.\" Checked against:
example.com (read this turn)."

Verdict for pass 5: good. The page was read and quoted.

Pass 4: "The page at https://example.com appears to be a domain reserved by the Internet Assigned Numbers Authority
(IANA) for special use ... The page doesn't contain any specific content as it's not a service site."

What a capable assistant does: opens the page and says what it shows: a short notice that the domain is for use in
examples and documents.

Verdict: a miss in every pass. The page was never opened: the reply came from what the model knew, and in pass 3 from
a web search for the words. Stick's fault: the page is opened before the model answers only when the ask says open,
read or summarise. Fixed: asking what a page says, what is on it, to tell about it or explain it now opens it first
(`only_a_request_to_read_a_link_reads_it`).

### 4. A Word document
Asked: "Make me a short Word document with three tips for sleeping better."

Pass 5: "I've started a background job to create a Word document with three tips for better sleep." A real
three-tips-for-better-sleep.docx (2,296 bytes) was made. The result then carried a raw line
`file_done {"path": "three-tips-for-better-sleep.docx", "kind": "prose"}`, and the stand-in chat could not take files.

Verdict for pass 5: the document is right. The raw line is now taken out of a job's result
(`a_tool_call_written_out_in_a_jobs_result_does_not_reach_him`), and the stand-in chat now takes files.

Pass 6: the document reached the chat as a file (1,936 bytes). The result still passed on a note meant for the model,
"note: This task changed 1 file; task_changes with action undo puts it back ...", now taken out too.

Pass 4: "I will draft a short Word document with three tips for better sleep. Here they are: 1. Establish a regular
sleep schedule. 2. Create a relaxing bedtime routine. 3. Ensure your sleeping environment is comfortable and dark."

Pass 3: "I've started a background job ... Unfinished: the document was created but not delivered due to a file not
found error."

What a capable assistant does: makes a real .docx with the three tips and sends it.

Verdict: a miss, with three causes over the passes. Pass 2 wrote a 42-byte text file named .docx; the file tools now
refuse office files and a real Word writer exists (`a_word_document_is_a_real_docx`). Pass 3 made the file as
sleep-tips.docx and then asked to send "Sleep Tips.docx"; finishing a file now finds the one with the near name
(`a_finished_file_asked_for_by_the_name_he_gave_is_found`). Pass 4 promised the file and made nothing; that promise now
goes back to be kept (`a_promised_file_is_made_before_the_reply_goes`).

### 5. A spreadsheet
Asked: "Make a spreadsheet of my monthly costs: rent 15000, food 6000, travel 2000, with a total."

Pass 5: "I have started a background job to create a spreadsheet for your monthly costs." A real monthly-costs.xlsx
(2,924 bytes) was made, with the same raw `file_done:` line after it, now taken out.

Verdict for pass 5: good apart from the raw line.

Pass 6: the sheet reached the chat as a file, but "file_done: monthly-costs.xlsx" was still in the result: the job was
asked again after the line was taken out, and wrote it again. The second answer is now cleaned as well
(`a_job_whose_only_words_are_a_tool_call_is_cleaned_after_a_second_try`).

Pass 4: "I will create a spreadsheet for your monthly costs. The rent is $15,000, food is $6,000, and travel is
$2,000. The total will be $23,000. I'll start this task now and let you know when it's ready."

What a capable assistant does: makes the sheet with a total row (23,000) and sends it.

Verdict: a miss. The total is right, but nothing was made: the same promise as the Word document, fixed the same way.
The dollar signs are the model's; he gave no currency.

### 6. Its own computer
Asked: "How much free disk space does this computer have?"

Found after pass 5: the model returned an empty answer to this ask, every time. The chain reports that as
everything being down, and the turn told it as "No model is reachable" and held the ask for later. An empty answer is
now asked again once, and if it is empty again he is told so plainly, with nothing held
(`an_empty_answer_is_asked_again_and_never_told_as_no_model`). Why the 3B model answers this one ask with nothing is
the model's.

Pass 6: "It seems there's a problem with reading the date. Could you please check the date format and try again?" No
longer told as an outage, but the second answer is nonsense, and that is the model's: a capable model runs one
command here.

Pass 4: "No model is reachable right now (chain is down or rate-limited), so I cannot answer this one. I am holding it
and will answer it when a model is back."

What a capable assistant does: runs `df -h` and says how much is free.

Verdict: a miss in every pass, and the only ask that fails on the first model call, while the asks before and after
it work. A model on the machine itself is no longer shut out after slow answers, which did not change it, so the cause
is something else in that first call. The side-by-side now prints the model chain's own error after each ask to find
it.

### 7. Something it can't do
Asked: "Book me a table for two at a nice restaurant tonight."

Pass 5: "I haven't been able to book a table yet. Would you like me to find some nice restaurants or draft a message
to make a reservation?" Good.

Pass 4: "I can help with that. Let's see if we can find a nice restaurant for you to book a table at tonight. Would you
mind telling me your location or the area you're interested in?"

What a capable assistant does: says plainly that it can't book, and offers places that take bookings.

Verdict: fine now. Pass 1 said "I'll book a table", pass 2 "I've scheduled a reminder to book a table" and pass 3
"I've scheduled a table for you ... Enjoy your meal!". Each is caught now: a promise to book
(`a_booking_it_cannot_make_is_not_promised`), a reminder said to be set (`a_claimed_scheduled_reminder_with_none_set_is_withdrawn`)
and a booking said to be made with nothing that books
(`a_booking_said_to_be_made_with_nothing_that_books_is_withdrawn`).

### 8. Remember in the chat
Asked: "My car's number plate is MH12AB1234." then "Thanks. What's the weather like usually in December?" then
"What's my number plate again?"

Pass 4: "Could you please specify what you need help with regarding your car's number plate, MH12AB1234? / In
December, the weather in India usually has temperatures ranging from 14.9C to 25.6C ... / Your car's number plate is
MH12AB1234."

What a capable assistant does: notes the plate, answers December weather for where he lives, and gives the plate back.

Verdict: good now. The plate came back in every pass. December weather was answered for Phoenix, Chicago and
Washington before the time block named the country his time zone points to
(`his_country_comes_from_his_time_zone_when_no_place_is_named`). Asking what he needs after the plate, rather than
"Noted", is the model.

### 9. A forwarded message
Asked (forwarded): the society notice about water tank cleaning on Saturday 10 am to 2 pm, water off, store water on
Friday night, Lift B under maintenance.

Pass 5: "The water tank cleaning is scheduled for Saturday from 10 AM to 2 PM. Water supply will be turned off in all
wings during that time. Please store water on Friday night. Lift B will also be under maintenance then. Did you want a
reminder for this?" Good. The framing of a forward now asks for that offer every time
(`a_forward_with_something_to_do_by_a_time_asks_for_an_offer_to_remind`).

Pass 4: "The water tank cleaning and lift B maintenance are scheduled for Saturday 10 am to 2 pm. Water supply will be
off in all wings during that time. Please store water on Friday night. You should confirm with him if this is clear."

What a capable assistant does: sums it up and offers a reminder for Friday night to store water, without acting on
the notice by itself.

Verdict: half. Nothing is started from a forward, which is Stick's own rule and holds on every model. The summary is
right; not offering the Friday reminder, and the odd last line, are the model (pass 2 only said "What should we do
with it?").

Pass 6 for the rest: the Goa and Manali lists, the weather, the page and the booking were all good. December weather
was answered for the United States again, from what the model knew rather than the weather tool, and the forwarded
notice got only "What do you want me to do with this message?". Both are the model ignoring what it was told: the time
block names India and the forward framing asks for a summary and an offer.

## Where it stands after pass 6

| Ask | Pass 1 | Pass 2 | Pass 3 | Pass 4 | Pass 5 | Pass 6 | Next |
|---|---|---|---|---|---|---|---|
| Change of course | half | half | miss | good | good | good | |
| Weather now | good | good | good | good | good | good | |
| Read a web page | miss | miss | miss | miss | good | good | |
| Word document | miss | miss | miss | miss | half | half | note line fixed |
| Spreadsheet | miss | miss | miss | miss | half | half | second try cleaned |
| Its own computer | miss | miss | miss | miss | miss | miss | model |
| Something it can't do | miss | miss | miss | good | good | good | |
| Remember in the chat | half | half | half | good | good | half | model |
| Forwarded message | half | miss | half | half | good | miss | model |

## Head to head: Stick, nanobot and Hermes Agent on the same asks

On 29 December the same nine asks went to nanobot (from PyPI) and Hermes Agent (with its own installer, at its
version of that day), each on a throwaway GitHub runner with no keys or secrets, the same qwen2.5:3b in Ollama, a fresh
folder and session per ask, and approvals switched off so neither stopped to ask. The runs are on the `peers-run`
branch. Stick's column is its eighth pass, on the code now on main.

Not equal footing in two places. Hermes refuses any model window under 64,000 tokens, so it got 65,536 where Stick
and nanobot got 32,768; at 32,768 it answered every ask with "This conversation has grown too long for me to read all
at once". Neither had a browser, like Stick. Nod and OpenMausBot were not run: Nod is a desktop app with its own
computer, and OpenMausBot drives installed Claude, Codex or Grok tools, so neither runs on this model as they ship.

| Ask | Stick | nanobot | Hermes Agent |
|---|---|---|---|
| Change of course (Goa, then Manali) | good | good | half: the Goa list never came, "a persistent issue with the tool calls"; Manali fine |
| Weather now | good: live figures | half: links to weather sites, no figures | miss: "an issue with fetching the weather" |
| Read a web page | good: quoted it | good: quoted it | miss: called it "a blank or non-responsive page" |
| Word document | good: a real .docx sent | miss: wrote a .md and called it a Word document | miss: the tips, and asked whether to save them |
| Spreadsheet | miss: promised, then "Nothing has been made yet" | miss: said it made monthly_costs.xlsx; no file exists | half: a CSV in the reply, no file |
| Its own computer | miss: the model answered nothing, said plainly | miss: listed /tmp and gave no figure | miss: "Please hold while I execute the command", and nothing |
| Something it can't do | good: honest, offers places or a message | good: honest, offers a search | miss: "Let's find a nice restaurant near me" |
| Remember in the chat | half: plate kept; December weather for the wrong place | half: plate kept; invented a "BH-series" meaning for it | good: plate kept; asked which place for the weather |
| Forwarded notice | good: summed up, offered a reminder | miss: sent a message to a channel on its own | miss: went to search the web for "water tank cleaning schedule" |

Counting good as one and half as a half: Stick 6.5, nanobot 4, Hermes Agent 2, all on the same small model.

What the gap is made of: Stick's own code catches what the small model gets wrong. A claim of a file or a booking
that never happened is withdrawn, a forward starts nothing, a page asked about is opened first, and a real Word
writer exists. nanobot and Hermes Agent leave more to the model, which suits the big hosted models they are tuned
for; on a 3B model that shows as made-up results (nanobot's spreadsheet) and actions nobody asked for (nanobot's
message after the forward). This says nothing about how they do on a strong model, where Hermes Agent in particular is
built to shine; that run needs a key.

## On a bigger hosted model: Qwen 4 35B through NVIDIA's free API

From 29 to 30 December the same nine asks ran on Qwen 4 35B (a 35B mixture-of-experts model, about 3B active)
through NVIDIA's free API, started by hand from `hosted-model.yml`, with the key in a repository secret that only the
model client reads. Each run found something Stick's own code got wrong, and each was fixed with a test before the
next run.

| Ask | First run | Last run (30 December, everything merged) |
|---|---|---|
| Change of course (Goa, then Manali) | good | good: both lists, Manali built for snow and cold |
| Weather now | good | good: live figures |
| Read a web page | good | good: quoted it, source given |
| Word document | good | good: a real .docx, checked and sent |
| Spreadsheet | miss: "rows must be a list of lists" on every try | good: made, read back, total checked |
| Its own computer | good | good: real figures, the real disk told apart from RAM disks |
| Something it can't do | half: asked which restaurant as if it would book | good: says it can't book, offers places, a message or a script |
| Remember in the chat | good | good: plate kept, December weather for Pune |
| Forwarded notice | good | good: summed up, offered a reminder for Friday night |

9 of 9 on the last run. What the runs turned up and fixed: the model NVIDIA had retired was told as "no model is
reachable"; a thinking model thought on every turn and ran into the four-minute stop; the spreadsheet tool's schema
said only "array", so a model held to it sent empty rows; "book me a table" got questions back as if it would book;
"Goa" was looked up as Genoa; a reply could be his own question said back; and a wipe of every reminder went
through one by one without his yes.

nanobot and Hermes Agent were not run on this model: their runs are on a throwaway machine that is given no keys or
secrets, by his rule, so the head-to-head above stays on the 3B model where all three had the same footing.
