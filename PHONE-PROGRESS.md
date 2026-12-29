# Phone LLM: progress log

Last updated 2026-12-11, second session (wireless). Read this first when picking the work up again.

## Goal

Use the USB-attached **Motorola moto g(6)** to run the briefer's LLM requests, measure how it compares
with this laptop, and next make the phone's LLM reachable from any device over the internet
(plan: `PHONE-LLM-PLAN.md`, options: `PHONE-REMOTE-ACCESS.md`).

## Status at a glance

| Item | State |
|---|---|
| adb on the PC | ✅ installed (`/usr/bin/adb`, apt); phone authorized for this PC (serial `ZF62238NQQ`) |
| llama.cpp for the phone | ✅ built (b13045, 32-bit ARM) in `bin/llama.cpp/android-armv7-b13045/` |
| Briefer phone backend (USB) | ✅ working: `brief … --profile phone`; tested end to end |
| Benchmarks phone vs PC | ✅ done: `PHONE-BENCHMARKS.md` (15 models on PC, 14 attempted on the phone) |
| SSH over Wi-Fi | ✅ `ssh phone` → Termux sshd on 10.20.2.98:8022, key-only (`~/.ssh/id_ed25519`) |
| Always-on LLM on the phone | ✅ llama-server in Termux on 10.20.2.98:8080 (API key, web chat), starts at boot (Termux:Boot), restarts if it dies |
| Briefer over Wi-Fi | ✅ `brief … --profile phone-remote` (new `remote` backend); tested: `brief refresh --demo` over Wi-Fi OK (6 demo emails: map 79 s at 15 / 4.5 tok/s, reduce 21 s) |
| Phone agent (session 3) | ✅ `~/agent/agent.py` on port 8090: fixed safe tools, per-person keys, audit log; model now **Qwen3.5-2B-Q4_0**. Guide: `PHONE-AGENT.md` |
| Internet access (Tailscale) | 🟡 session 3: you chose Tailscale for you + invited people (agent port only). APK and policy ready; **needs your sign-in** (`PHONE-AGENT.md` → Tailscale setup) |
| Phone currently | on Mandara_WIFI, on the charger; USB still plugged in but no longer needed |
| Default briefer setup | unchanged: local Qwen3.5-4B-Q4_K_M on the laptop |

## Facts learned about the phone

- Snapdragon 450 (8× Cortex-A53 @ 1.8 GHz), 3.7 GB RAM (~2.4 GB free), 54 GB storage (40 GB free before this work).
- **Android 9 and fully 32-bit**: `armv7l` kernel, `abilist = armeabi-v7a`, no `/system/bin/linker64`.
  The official llama.cpp Android release (arm64) **cannot run** on it.
- USB debugging was already on. adb over USB copies at ~32 MB/s (USB 2.0).
- **Largest loadable model ≈ 2.0 GB** (32-bit address space): Qwen3.5-2B-Q8_0 (2.01 GB) loads; 2.34 GB and up fail
  with `mmap failed: Out of memory` (and `unable to allocate CPU buffer` without mmap).
- 8 threads beat 4 for prompt reading (16 vs 9.5 tok/s on Qwen3.5-0.8B-Q4_0).
- Phone speed varies ~30% run to run; it warms to ~44 °C under load.
- The laptop is on an institutional network (172.16.232.0/21): expect incoming connections and device-to-device Wi-Fi to be blocked.

## Session 3 (2026-12-11/12): phone agent + Tailscale prep

- Model on the phone switched to **Qwen3.5-2B-Q4_0** (tool calling works; ~2x slower than the 0.8B). `phone-remote` profile follows it.
- Agent service (`device-bench/termux/agent/`), started at boot by `10-llm` via `~/bin/agent-loop`. Tests: unknown key → 401,
  sandbox escapes refused, guest can't write, storage question answered correctly (177 s cold, ~40 s cached).
- `termux-api` package installed (through `pc-proxy.py` + `ssh -R`); the **Termux:API app** and **Tailscale** APKs are in the
  phone's Download folder, not installed yet (USB was unplugged; installs need adb or your tap).
- Tailscale policy: `device-bench/termux/tailscale-policy.hujson` (your devices: all; shared users: port 8090 only).
- Details and your remaining steps: `PHONE-AGENT.md`.

## Session 2 (2026-12-11 evening): wireless SSH and the always-on server

1. **Wi-Fi:** the phone wasn't on any network. Joined it to **Mandara_WIFI** (the laptop's network; password copied
   from the laptop's NetworkManager with your OK). Phone: **10.20.2.98**, laptop 10.20.2.91, same /20; no client
   isolation, so LAN SSH works directly.
2. **This network gives the phone no DNS.** Every DNS query from the phone (to 10.5.5.2, the gateway or 8.8.8.8) goes
   unanswered, while the laptop resolves fine through 10.5.5.2; HTTP/HTTPS to internet IPs works. So Android shows
   "no internet" and Termux's `pkg` can't resolve mirrors. Workaround for installs: `device-bench/termux/pc-proxy.py`
   on the laptop (it resolves names for the phone). SSH and the LLM don't need DNS (they use the IP).
3. **Termux + OpenSSH** (Termux 0.118.3 from F-Droid was already installed): `01-ssh-setup.sh` pinned the
   `packages-cf.termux.dev` mirror, installed openssh (no full upgrade: it would pull ~500 MB of clang/llvm),
   authorized the laptop key and set `PasswordAuthentication no`. Termux user: `u0_a174`.
   `~/.ssh/config` host `phone` updated (it pointed at an old 172.16.235.179 / u0_a360); backup `~/.ssh/config.bak-2026-12-11`.
4. **llama-server in Termux:** binary + Qwen3.5-0.8B-Q8_0 copied into `~/llm/` (sha256 checked), web chat from the
   official `llama-b13045-ui.tar.gz` in `~/llm/ui` (`--path`), API key in `~/.llm-key` (32 chars, 600).
   Same flags as `--profile phone`, but `--host 0.0.0.0`, `--api-key-file` and `-b 256` (added later: llama-server
   only notices a cancelled request between batches, and a 2048-token batch kept the phone busy ~2 min after
   `/context` switched away; reading speed is unchanged at ~16 tok/s). Checked: `/health` 200, no or wrong key → 401,
   web page 200, a chat answer in 7 s (15 tok/s reading, 5.5 tok/s writing).
5. **Start at boot:** installed **Termux:Boot 0.8.1** from F-Droid (signing certificate checked: same F-Droid key as
   Termux). `~/.termux/boot/10-llm` takes a wake lock, starts sshd and `~/bin/llm-loop` (restarts llama-server 10 s
   after it exits). Termux and Termux:Boot are exempt from battery optimization. **Reboot test:** SSH back after
   150 s, LLM after 162 s, nothing done by hand. Kill test: back in 20 s.
6. **Briefer `remote` backend** (phase 6): `[server] backend = "remote"`, `[remote]` section and
   `[profiles.phone-remote]` in `tune.toml`. brief never starts/stops that server. It checks `/health` and that
   `/props` reports the model in `model.path`, and sends `Authorization: Bearer <key>` (key from `api_key_cmd =
   "ssh phone cat .llm-key"`, or `$BRIEF_LLM_API_KEY`; nothing stored on the laptop). Slot caches stay on the phone
   (an empty marker in `.cache/slots/`; old ones deleted over ssh). The USB backend now refuses to start while the
   Termux server holds port 8080. Launch hashes of the existing profiles are unchanged, so existing caches stay valid.
7. **USB was flaky** during the session (the phone dropped off adb several times; `adb kill-server` fixed one hang).
   Another reason to stop depending on it.

## What was done in session 1, in order

1. **adb:** downloading Google's platform-tools into `~/.local` was blocked by a permission check; you installed `adb` with apt and authorized the PC on the phone.
2. **32-bit build:** downloaded the llama.cpp b13045 source, the Android NDK r27c and cmake/ninja into the session scratchpad.
   Built `llama-server`, `llama-bench`, `llama-cli` for armeabi-v7a. Three build fixes were needed (all recorded in `bin/llama.cpp/android-armv7-b13045/BUILD.txt`):
   - `-march=armv8-a -mfpu=crypto-neon-fp-armv8`: the default `-mfpu=neon` lacks the fp16 conversions ggml uses;
   - a one-line source patch in `ggml/src/ggml-cpu/ggml-cpu-impl.h` (guard the fallback `vcvtnq_s32_f32` with `#if __ARM_ARCH < 8`);
   - `-D_FILE_OFFSET_BITS=64`: without it every GGUF over 2 GiB failed with `failed to read magic`. The first benchmark round hit this; those models were re-run.
3. **Models:** downloaded 5 extra GGUFs into `models/` (7.4 GB): Qwen3.5-0.8B BF16 + Q8_0, LFM2.5-1.2B F16 + Q8_0, Qwen3.5-2B Q8_0.
   Copied 14 models plus the binaries to the phone.
4. **Benchmarks:** `llama-bench` pp128/tg32 on both devices, peak RAM, phone temperatures. You closed other programs for the PC run. Report: `PHONE-BENCHMARKS.md`.
5. **Briefer integration:** added a `phone` backend (USB). Tested through the briefer's own code: server start in 10 s, a chat
   request answered by the phone through `127.0.0.1:8081`, slot cache save → pull to PC → push → restore, clean stop.
   16k context checked: Qwen3.5-0.8B-Q8_0 uses 0.94 GB on the phone, Qwen3.5-2B-Q4_0 1.3 GB.
6. **Remote access:** you asked for documentation and a plan instead of setting up SSH right away → `PHONE-REMOTE-ACCESS.md`, `PHONE-LLM-PLAN.md`.

## Key results (details in `PHONE-BENCHMARKS.md`)

| | Phone (best: Qwen3.5-0.8B-Q8_0) | PC (current default: Qwen3.5-4B-Q4_K_M) |
|---|---|---|
| Prompt reading | ~16 tok/s | ~35 tok/s (0.8B: 160–230) |
| Writing | ~5 tok/s | ~6 tok/s (0.8B: 20–28) |
| Daily refresh (est.) | ~1 min | ~30 s |
| Chat answer (est.) | ~2 min | ~1 min |
| First full digest, 81 emails (est.) | ~14 min | ~8 min |

The PC is 10–15× faster at reading prompts and 4–6× faster at writing on the same model. The phone is useful to keep the laptop
free, not for speed. Unquantized (BF16) is very slow on the phone (1.8 / 1.0 tok/s); Q8_0 is the best quantization there.

## Files

### New
| Path | What |
|---|---|
| `loc_briefer/phone.py` | USB phone backend: adb checks, copy binary/model when changed, port forward, remote stop, slot-cache mirror |
| `bin/llama.cpp/android-armv7-b13045/` (+ `android-current` symlink) | 32-bit phone build (`llama-server`, `llama-bench`, `llama-cli`) and `BUILD.txt` |
| `device-bench/` | benchmark scripts: `pc-bench.sh`, `phone-bench.sh`, `phone-run1.sh`, `summarize.py`, `report.py` |
| `logs/device-bench/{pc,phone}/` | raw results (llama-bench JSON, stderr, peak RAM, temps); `phone/first-build/` = runs with the 2 GiB bug |
| `PHONE-BENCHMARKS.md` | the benchmark report |
| `PHONE-REMOTE-ACCESS.md` | ways to reach the phone over the internet |
| `PHONE-LLM-PLAN.md` | plan: the phone's LLM from any device |
| `PHONE-PROGRESS.md` | this file |
| `models/` | +5 GGUFs (7.4 GB), listed in step 3 |
| `device-bench/termux/` | session 2: `01-ssh-setup.sh`, `start-llm`, `llm-loop`, `llm-stop`, `10-llm` (copies of what's on the phone), `pc-proxy.py` |
| `bin/llama.cpp/webui-b13045/ui.tar.gz` | session 2: official web chat files for b13045 (unpacked on the phone in `~/llm/ui`) |

### Changed (each has a `.bak-2026-12-11` copy next to it)
| File | Change |
|---|---|
| `loc_briefer/tune.py` | `server.backend` (`local`/`phone`) and `[phone]` defaults; `server_argv()` builds the `adb shell` command with phone paths |
| `loc_briefer/llm.py` | `start_server` prepares the phone first; `stop_server`/`stop_recorded` also stop llama-server on the phone |
| `loc_briefer/assistant.py` | slot caches mirrored between the phone and `.cache/slots/` |
| `tune.toml` | `server.backend = "local"`, `[phone]` section, `[profiles.phone]` (Qwen3.5-0.8B-Q8_0, ctx 16384, 8 threads) |
| `README.md` | section "Running the model on the USB phone"; layout entries |

### Changed in session 2 (each has a `.bak-2026-12-11-remote` copy next to it)
| File | Change |
|---|---|
| `loc_briefer/tune.py` | backend `remote`, `[remote]` defaults, `url()` and `config show` for it |
| `loc_briefer/llm.py` | API key (`api_key_cmd` / `$BRIEF_LLM_API_KEY`), `Authorization` header, `check_remote()` (reachable + right model); no start/stop for remote |
| `loc_briefer/phone.py` | slot-cache hooks for remote (marker file, delete over ssh); USB backend refuses when port 8080 is taken |
| `loc_briefer/cli.py` | remote: no power-profile switch on the laptop; `brief status` says "not reachable" instead of "starts automatically" |
| `tune.toml` | `[remote]` section, `[profiles.phone-remote]`, backend comment, "localhost only" note narrowed to backend local |
| `README.md` | section "The always-on phone server over Wi-Fi"; layout entries |
| `~/.ssh/config` | host `phone` → 10.20.2.98, user u0_a174 (backup `~/.ssh/config.bak-2026-12-11`) |

### In Termux on the phone (session 2, `/data/data/com.termux/files/home`)
| Path | What |
|---|---|
| `llm/llama-server`, `llm/models/Qwen3.5-0.8B-Q8_0.gguf`, `llm/ui/`, `llm/slots/` | the server, model (0.81 GB), web chat, slot caches |
| `llm/llm.log`, `llm/llm.log.1`, `llm/restarts.log` | server log (current, previous) and one line per restart |
| `.llm-key` | API key (mode 600). Read it from the laptop: `ssh phone cat .llm-key` |
| `bin/start-llm` | runs llama-server (model: `MODEL=... ~/bin/start-llm` to change; must stay ≤ ~2 GB) |
| `bin/llm-loop`, `bin/llm-stop` | restart loop; stop loop + server (sshd keeps running) |
| `.termux/boot/10-llm` | boot script: wake lock, sshd, llm-loop. Also run it by hand to start again after `llm-stop` |
| `.ssh/authorized_keys` | the laptop's `id_ed25519.pub` ("laptop-to-phone") |
| `$PREFIX/etc/resolv.conf` | 10.5.5.2 first, then 8.8.8.8 / 1.1.1.1 (only for tools that read it) |
| `$PREFIX/etc/apt/sources.list` | pinned to `packages-cf.termux.dev` |
| Android settings | Termux:Boot installed; battery-optimization exemption for Termux and Termux:Boot; Termux storage permission granted |

### On the phone (`/data/local/tmp/llm`, ~21 GB)
- `llama-server`, `llama-bench`, `llama-cli`, `run1.sh`, `bench/` (raw benchmark output), `slots/`.
- `models/`: Qwen3.5-0.8B (Q4_0, Q4_K_M, Q8_0, BF16), LFM2.5-1.2B (Q4_0, Q4_K_M, Q8_0, F16), Qwen3.5-2B (Q4_0, Q4_K_M, Q8_0),
  Qwen3.5-4B (Q4_0, Q4_K_M), gemma-4-E2B-it-Q4_0.
- **Safe to delete** (they can't load or are too slow): LFM2.5-1.2B-F16, Qwen3.5-4B-*, gemma-4-E2B-*, Qwen3.5-0.8B-BF16 (~13 GB):
  `adb shell 'cd /data/local/tmp/llm/models && rm LFM2.5-1.2B-Instruct-F16.gguf Qwen3.5-4B-*.gguf gemma-4-E2B-*.gguf Qwen3.5-0.8B-BF16.gguf'`

### Temporary (session scratchpad, may disappear)
The NDK (~2 GB unpacked), the patched llama.cpp source and the build directory live in the session scratchpad under `/tmp`.
They are only needed to rebuild. `BUILD.txt` has the exact commands to recreate them.

## How to use what exists now

```sh
# over Wi-Fi (phone and laptop on Mandara_WIFI), no cable
ssh phone                                     # Termux shell on the phone
brief refresh --profile phone-remote          # or chat / ask / eval
curl http://10.20.2.98:8080/health            # is the phone's model up?
ssh phone tail -f llm/llm.log                 # watch it work
ssh phone bin/llm-stop                      # stop the model (start: ssh phone sh .termux/boot/10-llm)
# browser on any device on this Wi-Fi: http://10.20.2.98:8080, paste the key (ssh phone cat .llm-key) in its settings

# installing Termux packages despite the missing DNS: the laptop resolves names for the phone
python3 device-bench/termux/pc-proxy.py 3128 &        # localhost only
ssh -R 3128:127.0.0.1:3128 phone 'export https_proxy=http://127.0.0.1:3128 http_proxy=http://127.0.0.1:3128; pkg install -y PACKAGE'
kill %1

# phone plugged in via USB, USB debugging allowed (stop the Termux server first: ssh phone bin/llm-stop)
brief refresh --profile phone
brief chat --profile phone
brief config show --profile phone     # the exact adb command used
python3 device-bench/report.py        # rebuild PHONE-BENCHMARKS.md after new measurements
```
To make the phone the default, set `runtime.profile = "phone"` in `tune.toml`. To undo all code changes, copy the
`.bak-2026-12-11` files back over the changed files and delete `loc_briefer/phone.py`.

## Known limitations / open items

- **Quality not measured:** run `brief eval --profile phone` before relying on Qwen3.5-0.8B; it's much weaker than the 4B at extraction.
- **The phone's IP comes from DHCP** (10.20.2.98 now). If it changes, update `HostName` in `~/.ssh/config` and `[remote] url` in
  `tune.toml` (find it with `adb shell ip -4 addr show wlan0` or on the phone: Settings → Wi-Fi → Mandara_WIFI).
- **Wi-Fi only, same network:** away from Mandara_WIFI nothing reaches the phone (you chose LAN only; Tailscale is plan phase 2).
- **Plain HTTP on the LAN:** prompts (your mail text) and the API key cross the Wi-Fi unencrypted; anyone on Mandara_WIFI
  who captures traffic could read them. For encryption without Tailscale use an SSH tunnel:
  `ssh -N -L 8082:127.0.0.1:8080 phone` and `--set remote.url=http://127.0.0.1:8082`.
- **No DNS for the phone on Mandara_WIFI** (Android shows "no internet"): apps on the phone can't go online. Not needed for this setup.
- The USB backend needs the cable. A phone reboot doesn't matter for it (brief restarts the server each run), but nothing runs on the phone without the PC.
- `brief bench` still benchmarks only the laptop; the phone benchmark is `device-bench/phone-bench.sh`.
- The live stats panel still shows the **laptop's** CPU clock and temperature (and "throttling" warnings) during
  `phone-remote` runs; they say nothing about the phone. The tok/s figures are the phone's.
- With `--profile phone` mail text goes over USB to your phone; with `phone-remote` over the Wi-Fi (see above).
- After a refresh, `remote` doesn't pre-build the chat assistant's cache (the local backend does it while the model is loaded):
  the first `brief chat --profile phone-remote` builds it, which takes minutes on the phone.

## Next steps (from `PHONE-LLM-PLAN.md`)

Done: phases 1, 3, 4, 6, and phase 5 on the LAN. Open:
1. **Quality:** `brief eval --profile phone-remote` before relying on the 0.8B model (long run on the phone).
2. **Phone as default?** Set `runtime.profile = "phone-remote"` in `tune.toml` (the nightly refresh would then need the phone on Wi-Fi).
3. **Leave-overnight check:** test `curl http://10.20.2.98:8080/health` next morning (catches Doze/Motorola killing Termux).
4. **Internet access (when wanted):** phase 2 Tailscale (also encrypts), phase 7 Cloudflare Tunnel.
5. **Hardening (phase 8):** rotate the key now and then:
   `ssh phone 'head -c 24 /dev/urandom | base64 | tr "+/" "-_" > .llm-key && bin/llm-stop && sh .termux/boot/10-llm'`
   (brief reads the new key itself; re-enter it in browsers).
6. Optional cleanup: the ~13 GB of unusable models in `/data/local/tmp/llm/models` (command above).
