# Plan: the phone's LLM, reachable from any device

**Goal:** llama-server runs on the moto g(6) all the time, without the USB cable. You can use it from the laptop,
other phones and any browser, from any network, securely. The briefer can use it too.

**Recommended design** (details and alternatives in `PHONE-REMOTE-ACCESS.md`):

```
 any device (laptop / phone / tablet)                     moto g(6), on charger, on Wi-Fi
 ┌──────────────────────────────┐                        ┌──────────────────────────────────────────┐
 │ browser → web chat           │                        │ Termux (starts at boot: Termux:Boot)      │
 │ curl / OpenAI SDK / chat app │ ── Tailscale (encrypted, ─▶ │  ├─ llama-server :8080  --api-key       │
 │ brief (backend = "remote")   │    works on any network) │  │    Qwen3.5-0.8B-Q8_0, ctx 16k, web UI  │
 │ ssh -p 8022 moto-g6 (admin)  │                        │  └─ sshd :8022 (keys)                     │
 └──────────────────────────────┘                        │ Tailscale app (always-on VPN)            │
                                                         └──────────────────────────────────────────┘
 optional later: Cloudflare Tunnel + Cloudflare Access → https://llm.<your-domain> for devices without Tailscale
```

Why this design:
- **Tailscale** works through the institutional network and mobile data with no open ports, and supports Android 9.
- **Termux** survives reboots and can run llama-server without USB. Our `/data/local/tmp` + adb setup must be restarted over USB after every reboot.
- **The API key and Tailscale ACLs** keep the model private.

**Expectations** (from `PHONE-BENCHMARKS.md`): ~16 tok/s reading and ~5 tok/s writing with Qwen3.5-0.8B-Q8_0.
A short chat answer takes ~10–60 s. One request runs at a time; others queue. Models over ~2 GB can't load (32-bit phone).

---

## Decisions to make first

1. **Install Termux on the phone?** (recommended; otherwise the LLM must be restarted over USB after each reboot)
2. **Tailscale account:** sign in with Google, GitHub or Microsoft. Which devices should join (laptop, your other phone, …)?
3. **Do devices without Tailscale need access?** If yes: Cloudflare Tunnel (needs a domain on Cloudflare) or Tailscale Funnel (phase 7).
4. **Should the briefer use the phone by default,** knowing it's 2–4× slower than the laptop's current setup? Or only when the laptop should stay free?

## Phases

Each phase ends with a check, so problems surface early. A USB cable is needed only in phases 1–3.

### Phase 1 — Termux + SSH (USB-assisted, ~20 min)
1. Download the Termux APK for **armeabi-v7a** from F-Droid or Termux GitHub releases. Also get **Termux:Boot** from the *same* source.
2. Install from the PC: `adb install termux.apk` (and the Termux:Boot APK). Open Termux once on the phone.
3. In Termux: `pkg update && pkg install openssh`, then `termux-setup-storage` (tap Allow). (`termux-wake-lock` and `termux-setup-storage` come with Termux itself.)
4. Add the laptop's key: `adb push ~/.ssh/id_ed25519.pub /sdcard/Download/pc.pub`, then in Termux
   `mkdir -p ~/.ssh && cat /sdcard/Download/pc.pub >> ~/.ssh/authorized_keys && chmod 600 ~/.ssh/authorized_keys`.
   (Create a key first with `ssh-keygen -t ed25519` if the laptop has none.)
5. Run `sshd`.
- **Check:** `adb forward tcp:8022 tcp:8022 && ssh -p 8022 localhost` from the laptop. This goes over USB, so client isolation on the Wi-Fi doesn't matter yet.

### Phase 2 — Tailscale on phone and devices (~15 min)
1. Phone: install Tailscale and sign in. In Android settings, enable *Always-on VPN* for Tailscale and turn off battery optimization for Tailscale, Termux and Termux:Boot. Under Wi-Fi advanced settings, keep Wi-Fi on during sleep.
2. Laptop: `curl -fsSL https://tailscale.com/install.sh | sh && sudo tailscale up`. Install Tailscale on other devices too.
3. Note the phone's name and IP (`tailscale status` on the laptop). Rename it to `moto-g6` in the admin console.
- **Check:** `ssh -p 8022 moto-g6` from the laptop with **USB unplugged**, and once from your other phone on mobile data.

### Phase 3 — llama-server inside Termux (~20 min)
1. Copy the binary and model over SSH (no USB needed now):
   `scp -P 8022 bin/llama.cpp/android-current/llama-server models/Qwen3.5-0.8B-Q8_0.gguf moto-g6:`
   (Alternative: move the copies already in `/data/local/tmp/llm` via `/sdcard`. Termux can't read `/data/local/tmp` directly.)
2. Web chat page: our build has the UI disabled. Either download `llama-b13045-ui.tar.gz` (llama.cpp release
   assets) and serve it with `--path ~/ui`, or rebuild with the UI on (`BUILD.txt`, drop `-DLLAMA_BUILD_WEBUI=OFF`).
3. Make a key: `head -c 24 /dev/urandom | base64 > ~/.llm-key` (keep a copy in the laptop's password manager).
4. Create the start script `~/bin/start-llm`:
   ```sh
   #!/data/data/com.termux/files/usr/bin/sh
   termux-wake-lock
   cd ~ && chmod 755 llama-server && mkdir -p ~/slots
   exec ./llama-server -m ~/Qwen3.5-0.8B-Q8_0.gguf --alias briefer --host 0.0.0.0 --port 8080 \
     --api-key "$(cat ~/.llm-key)" -c 16384 -t 8 -tb 8 -fa on -ctk q8_0 -ctv q8_0 --reasoning off \
     --cache-ram 256 --metrics --slot-save-path ~/slots
   ```
   `--host 0.0.0.0` also listens on whatever Wi-Fi the phone is on (the key is still required). For the strictest
   setup, use `--host 127.0.0.1` and reach it only through an SSH tunnel: `ssh -L 8080:127.0.0.1:8080 -p 8022 moto-g6`.
- **Check:** from the laptop, `curl http://moto-g6:8080/health` returns ok. A chat request with the key gets an answer:
  ```sh
  curl http://moto-g6:8080/v1/chat/completions -H "Authorization: Bearer $KEY" -H 'Content-Type: application/json' \
    -d '{"messages":[{"role":"user","content":"Hello"}],"max_tokens":30}'
  ```
  The same request without the key must get **401**.

### Phase 4 — Survive reboots and sleep (~15 min)
1. `mkdir -p ~/.termux/boot` and add `~/.termux/boot/10-llm`:
   ```sh
   #!/data/data/com.termux/files/usr/bin/sh
   termux-wake-lock
   sshd
   ~/bin/start-llm > ~/llm.log 2>&1 &
   ```
   Then `chmod +x ~/.termux/boot/10-llm ~/bin/start-llm`. Open Termux:Boot once so Android allows it to start at boot.
2. Motorola settings: disable battery optimization (see phase 2), lock Termux in recent apps if offered, keep the phone on the charger.
- **Check:** reboot the phone with **no USB**. Within ~2 minutes, `ssh -p 8022 moto-g6` and `curl http://moto-g6:8080/health` work from the laptop. Leave it idle overnight and test again in the morning (catches Doze killing processes).

### Phase 5 — Use it from any device (~15 min)
- **Browser** (any device on Tailscale): `http://moto-g6:8080` opens the chat page (if phase 3.2 was done); enter the API key in its settings.
- **Scripts:** OpenAI-compatible, so `base_url = "http://moto-g6:8080/v1"` and `api_key = <key>`, from Python, curl, etc.
- **Chat apps:** any app that accepts a custom OpenAI-compatible endpoint (desktop or phone). Optionally run Open WebUI on the laptop with the phone as its backend for multi-user chat history.
- **Check:** a question answered from the laptop, from your other phone on mobile data, and from a browser.

### Phase 6 — Briefer uses the always-on phone (code, ~1 h)
Add a third backend next to `local` and `phone` (USB):
- `[server] backend = "remote"` + `[remote] url = "http://moto-g6:8080"` + `api_key_cmd` (e.g. read from the GNOME keyring), and `[profiles.phone-remote]`.
- In `llm.py`: for `remote`, don't start or stop a server. Check `/health` and fail with a clear message ("phone not reachable over Tailscale"). Send `Authorization: Bearer` on every request. Check that `/props` reports the expected model, so the cache logic doesn't mix models.
- Slot caches: they stay on the phone. Restore by filename only when the phone reports it (or skip the mirror for remote).
- Avoid two models at once: the USB backend starts its own server in `/data/local/tmp`, and both together could exhaust the phone's ~2.4 GB. The USB backend should first check that nothing is already listening on the phone. As the `shell` user it can't stop Termux's server.
- Update `tune.toml`'s comment "localhost only: your mail never leaves this machine". With `remote`, mail text goes to the phone, encrypted inside Tailscale.
- **Check:** `brief refresh --profile phone-remote` with the USB unplugged; then `brief eval --profile phone-remote` to measure quality.

### Phase 7 — Optional: access without Tailscale (~30 min)
- **Cloudflare Tunnel:** `pkg install cloudflared` in Termux (verify the package exists). Use a named tunnel to `http://localhost:8080` on your domain, with a **Cloudflare Access** policy (email one-time code) in front, plus the API key. Note that traffic is decrypted at Cloudflare.
- **Or Tailscale Funnel:** publishes one service publicly through Tailscale. Check whether the Android app supports acting as a Funnel node; if not, run Funnel on the laptop and proxy to the phone (but then the laptop must be on).
- **Check:** open the URL from a device that isn't on Tailscale; without login it must be refused.

### Phase 8 — Hardening and upkeep
- **Tailscale ACL:** only your devices may reach `moto-g6:8022` and `:8080`.
- **Keys:** rotate the API key occasionally, use SSH keys only (`PasswordAuthentication no` in `$PREFIX/etc/ssh/sshd_config`), and don't open adb over the network.
- **Monitoring:** `/health` and `/metrics`, `~/llm.log`, plus a cron or `termux-job-scheduler` check that restarts llama-server if it dies.
- **llama.cpp updates:** rebuild for armv7 with `bin/llama.cpp/android-armv7-b13045/BUILD.txt` (NDK + patch + `-D_FILE_OFFSET_BITS=64`), then `scp` the new binary.
- **Several users at once:** `-np 2` splits the context between 2 parallel requests. Each is slower, but nobody waits in line.

## Risks and limits

| Risk | Mitigation |
|---|---|
| Android/Motorola kills background processes | wake-lock, battery-optimization exemptions, boot script, health-check restart (phases 4, 8) |
| Phone overheats or wears its battery when always busy | keep it on a charger in a cool place; the model only works when asked, idle use is low |
| Slow answers (~5 tok/s) | short prompts and `max_tokens` limits; use the laptop for big jobs (first full digest) |
| Only models ≤ ~2 GB | Qwen3.5-0.8B-Q8_0 (default) or Qwen3.5-2B-Q4_0 (smarter, ~2× slower) |
| Institutional Wi-Fi blocks peer-to-peer | Tailscale falls back to its relays automatically (slower connection, but tokens are tiny) |
| Exposure of mail text | Tailscale (end-to-end encrypted) by default; public tunnels only with Access + key |
| Phone loses Wi-Fi / roams | Tailscale reconnects by itself; clients retry (the briefer already retries 503s / connection errors) |

## Effort

Phases 1–5: **about 1.5 hours**, mostly on the phone (taps in Termux and settings). Phase 6: about 1 hour of code
in the briefer. Phase 7: optional, about 30 min plus a domain on Cloudflare. I can do the PC-side parts and drive
the phone over USB/SSH; the taps on the phone (install prompts, Allow dialogs, sign-in) are yours.
