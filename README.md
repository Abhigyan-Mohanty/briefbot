# briefbot

A private weekly brief of your mail and notes, written by a local LLM. No cloud: the model
runs on this laptop and the server only listens on `127.0.0.1`.

Every night at **00:00** it gathers this week's mail plus your documents in
`~/Desktop/Notes`, digests each new email once, and rewrites this week's note in `~/Desktop/Headlines/`:

```
~/Desktop/Headlines/2026-W50 (Dec 07 - Dec 13).md   ← one note per ISO week, refreshed nightly
```

Each refresh covers the whole current week, or the last 7 days if that's longer, so Monday's
note already shows what was announced last week. Sections: **Coming up** (in date order),
**Action items**, **Important**, **From my notes**, **FYI**.

## Terminal controls

```
brief refresh            rebuild this week's note now (what the nightly job runs)
brief ask "question"     one-shot question to your assistant
brief chat               interactive assistant (/context /reset /refresh /set k=v /stats /config /quit)
  --context plain|notes|all|agent   just the model (default) | your notes | mail and notes | the phone agent
brief agent "request"    the phone agent: check or do things on the phone (PHONE-AGENT.md); no request = interactive
  --status | --log [N] | --keys | --add-key NAME | --remove-key NAME
brief digest             run the map stage only: which emails are new vs. already digested
brief bench              llama-bench sweep (models x threads x ubatch) -> table      (slow; you run it)
brief eval               score the digest stage on hand-checked emails in eval/cases/ (you run it)
brief config show|edit   every LLM knob (tune.toml) + the exact llama-server command line
brief fetch              fetch from all mail sources and list results (no LLM)
brief login Gmail        sign in to a web source in a browser window (once)
brief status             sources, model, digest cache, nightly timer, current note
brief open | logs        open this week's note | recent nightly-run logs
brief enable | disable   turn the nightly 00:00 refresh on or off
brief refresh --demo --out /tmp/x    try it with fake emails
```

Every LLM command takes `--profile NAME`, `--set section.key=value` (repeatable) and `--stats panel|plain|off`.
There is no web UI any more (`brief server` was removed; llama-server runs with `--no-webui`).

## How the brief is made (map → reduce)

1. **Map (digest).** Each personal email and each note is read **once** by a small request with a fixed
   system prompt (`prompts/map_email.txt`, `prompts/map_note.txt`) and a JSON schema (`schemas/digest.json`):
   the model can only answer with items like
   `{"type":"deadline","what":"Pay hostel fee","date":"2026-12-11","amount":"Rs 4,500","who":"Accounts"}`.
   Results are cached by content hash in `.cache/digests.json`, so a nightly refresh only digests mail that
   is new since the last one, and a night with no new mail may not load the model at all.
2. **Guard.** Every date, time, amount and name in an item must appear in its source email; failures are
   marked `⚠ unverified: …` (or dropped: `stage.reduce.guard = "drop"`).
3. **Reduce.** Python sorts **Coming up** by date, groups by mailbox and renders the Markdown. One tiny,
   cached LLM call drops items that repeat another one (`stage.reduce.llm_dedupe`). Newsletters and mail
   with nothing to report are collapsed under **FYI** by rules, with no LLM involved.

## Tuning (`tune.toml`)

One file has every llama.cpp launch flag (`[server]`, `[model]`), every per-request sampler field
(`[sampling]`), per-stage prompts, schemas and overrides (`[stage.map]`, `[stage.reduce]`, `[stage.chat]`),
the power profile used during a run (`[runtime]`, default `performance`, restored afterwards), the bench
sweep (`[bench]`) and profiles (`[profiles.fast]` = LFM2.5-1.2B, `small` = Qwen3.5-2B, `gemma` = Gemma 4 E2B,
`quality` = Qwen3.5-9B, `battery`). Changing a launch flag restarts the model automatically; sampling and
stage values need no restart. `brief config show` prints the resolved result.

**Live stats.** On a terminal, LLM runs show a live panel: stage and progress, prefill tokens/speed/ETA and
cache reuse, generation speed, CPU GHz and temperature (with a throttling warning), server RAM and context use.
Every run appends a line to `logs/runs.jsonl` (config hash, model, tokens, speeds, durations); `brief bench`
writes `logs/bench.jsonl` and `brief eval` writes `logs/eval.jsonl`, so changes can be compared over time.

**Picking a model.** `brief eval init --n 40` writes stubs for your 40 newest personal emails to
`eval/cases/` (local only). Fill in `"must"` (the dates, times, amounts and keywords the digest has to
contain), then run `brief eval` and `brief eval --profile fast` and compare recall, hallucinated fields and
seconds per email. Four synthetic `demo-*` cases are included. `brief digest --export train.jsonl` writes the
digest cache as a chat-format training set for a future LoRA fine-tune (it contains your mail: keep it local).

## Personal assistant (`brief chat`, `brief ask`)

Three contexts, chosen with `--context` (default: `[stage.chat] context` in `tune.toml`, set to `plain`) or
switched inside chat with `/context plain|notes|all` (this clears the conversation):

| context | the model sees | prompt | starts |
|---|---|---|---|
| `plain` (default) | nothing but your question and today's date: an ordinary chat | `prompts/chat_plain.txt` | at once |
| `notes` | the text of the files in `~/Desktop/Notes` (up to ~12k chars, shared out evenly) + the most relevant passages per question | `prompts/chat_notes.txt` | seconds (cached) |
| `all` | your mail and notes, as described below | `prompts/chat.txt` | fetches mail; minutes the first time (cached) |

A fourth context, `agent` (alias `phone`), sends your questions to the phone agent instead (`PHONE-AGENT.md`):
it can use tools on the phone, and this laptop's model isn't started for it.

Aliases: `none` = plain, `mail` = all. Switching away from a context that is still being read into the model
cancels that work, so the next question doesn't wait for it.

With `--context all`, ask about your mail and notes in the terminal, e.g. "anything from NCBS I need to
pay?", "what do I have on Thursday?". It fetches fresh mail while the model loads (`--no-fetch` to skip),
and you can type your question meanwhile. It gives the model:

- a personal-assistant persona (`prompts/chat.txt`) that keeps mailboxes apart and names the mailbox and sender for each fact
- this week's brief plus a one-line-per-email index, **grouped by mailbox**, and a list of your notes
- for each question, the full text of the most relevant emails and note passages (keyword retrieval)

**Speed.** Reading the context takes this CPU a few minutes, so it's done once and the model's
cache is saved to `.cache/slots/` (per model and launch settings). Later starts restore it in about a second, and each question
only pays for its own few hundred tokens. The nightly refresh prepares this cache too when it loaded the
model anyway. Several `brief` processes can share one model; they take turns updating its cache
(`.cache/slots/.lock`). While a refresh is running, answers wait for it (you'll see a notice).
Ctrl+C stops an answer without stopping the model. After each answer a dim line shows tokens read/written and speeds;
`/stats` sums the session, `/set sampling.temperature=0.7` or `/set server.threads=3` changes settings live.

## Setup

1. `brief login Gmail`: sign in, wait for the inbox, close the window.
   `brief login NCBS` (webmail/IMAP sources): asks for username + password, keeps them in the GNOME
   keyring and test-fetches right away.
2. Optional: add more mailboxes in `config.toml` (custom-domain webmail, or IMAP).
3. Drop documents into `~/Desktop/Notes` (.md .txt .pdf .docx .odt).
4. `brief refresh` to check, then let the nightly job take over.

### Mail source types (`config.toml`)

| type | how | gets | notes |
|---|---|---|---|
| `gmail-web` | headless browser with your saved sign-in | sender, subject, preview line | never opens mail, so nothing is marked read |
| `webmail` | headless browser signs in with your saved username/password | sender, subject, date | Roundcube defaults; CSS selectors overridable |
| `imap` | IMAP with your password (Gmail: app password) | full text | most reliable and fastest; read-only |

Web scraping depends on the mail site's page layout. If Gmail redesigns its inbox, the
scraper may need new selectors (`GMAIL` in `briefer.py`). IMAP doesn't have this problem.
If a sign-in expires, the note shows a ⚠ line and you get a desktop notification.
Mail fetched earlier stays in the cache, so the note keeps its content meanwhile.

## Model and performance

| | |
|---|---|
| Model | Qwen3.5-4B, Q4_K_M GGUF (default; others in `models/`, selectable via profiles), thinking off, greedy decoding |
| Runtime | llama.cpp b13045, CPU-only (benchmarked faster than the MX330) |
| Speed | ~25-30 tok/s reading, ~5-6 tok/s writing on the 4B (lower when throttled); run `brief bench` for your numbers |
| RAM | ~4.8 GB (4B) only while a run needs the model; the server stops afterwards |

Small models are weak at date arithmetic, so dates like "Wednesday" or "tomorrow" are resolved in code
before the model sees the text, and **Coming up** is sorted by Python.

## Running the model on the USB phone (`--profile phone`)

`brief refresh --profile phone` (or `chat`, `eval`, ...) runs llama-server on the attached moto g(6) instead of
this laptop: brief copies the binary and model over adb, forwards 127.0.0.1:8081 to the phone, and stops it
afterwards. Set `runtime.profile = "phone"` in `tune.toml` to make it the default; phone settings are in `[phone]`.
The phone is 32-bit Android, so only models up to ~2 GB load (default there: Qwen3.5-0.8B-Q8_0), and it is
10-15x slower at reading prompts and 4-6x slower at writing than this PC. It keeps the laptop free; it is not
faster. Measurements and estimates per workload: `PHONE-BENCHMARKS.md`.
Needs `adb` (`sudo apt install adb`) and USB debugging allowed for this PC on the phone.

## The always-on phone server over Wi-Fi (`--profile phone-remote`)

The phone also runs llama-server by itself in Termux, started at boot, so no USB cable is needed:
`brief refresh --profile phone-remote` (or `chat`, `eval`) sends the requests to `http://10.20.2.98:8080`
(`[remote]` in `tune.toml`). brief doesn't start or stop that server. It checks that the server answers and serves
the model in `model.path`, and sends the API key from `ssh phone cat .llm-key`.
Any device on the same Wi-Fi can use it too: the web chat at `http://10.20.2.98:8080` (paste the key in its settings),
or any OpenAI-compatible client with `base_url = http://10.20.2.98:8080/v1`.
Admin: `ssh phone` (Termux; scripts in `device-bench/termux/`, see `PHONE-PROGRESS.md`). While that server
runs, `--profile phone` (USB) refuses to start a second model on the phone.

## Layout

```
brief                 CLI (also linked as ~/.local/bin/brief)
briefer.py            entry point (kept for the systemd unit); code is in loc_briefer/
loc_briefer/          cli.py (commands) · fetch.py (IMAP, scrapers, cache, notes) · pipeline.py (map/guard/reduce/render)
                      llm.py (llama-server lifecycle + streaming client) · tune.py (tune.toml) · stats.py (live panel,
                      power profile, runs.jsonl) · assistant.py (chat context + saved cache) · bench.py · evalset.py
                      phone.py (USB phone backend: adb copy, port forward, remote stop, slot-cache mirror;
                      slot-cache hooks for the Wi-Fi "remote" backend)
tune.toml             every LLM knob, stages and profiles
prompts/ schemas/     stage prompts and JSON output schemas
eval/cases/           hand-checked emails for `brief eval` (private)
config.toml           sources and folders (private, chmod 600)
PHONE-BENCHMARKS.md   phone vs PC speeds for every model (device-bench/ has the scripts)
device-bench/termux/  scripts installed on the phone (Termux: sshd, start-llm, boot script) + pc-proxy.py
PHONE-PROGRESS.md     phone work so far · PHONE-LLM-PLAN.md (LLM on the phone from any device) · PHONE-REMOTE-ACCESS.md
start-llm.sh          run llama-server in the foreground with tune.toml settings (optional; brief does it itself)
models/               GGUF models
bin/llama.cpp/        llama-server, llama-bench + libs (trimmed); android-armv7-b13045/ = 32-bit phone build (BUILD.txt);
                      webui-b13045/ = web chat files served by the phone
bin/ms-playwright/    Chromium for scraping
.venv/                Python env (playwright)
profiles/             saved browser sign-ins: treat like passwords
.cache/mail.json      fetched mail, last 21 days (private)
.cache/digests.json   per-email/per-note digests (private)
.cache/slots/         saved assistant context caches (private)
logs/                 llm-server.log, runs.jsonl, bench.jsonl, eval.jsonl
~/.config/systemd/user/brief.{service,timer}   nightly job
*.bak-2026-12-07, *.bak-2026-12-09             previous single-file version
```

## Uninstall

`brief disable && rm ~/.local/bin/brief ~/.config/systemd/user/brief.*`, then delete this folder.
