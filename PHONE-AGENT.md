# Phone agent: ask the phone to do things, from anywhere on your tailnet

Set up 2026-12-11/12. The moto g(6) runs an **agent** next to its LLM: you send a request in plain words, the
model picks from a fixed set of tools, the agent runs them on the phone and answers. Reachable by your own
devices and by people you invite, over Tailscale (from any network), and on the home Wi-Fi.

```
 you / invited people ── Tailscale ──▶ phone :8090  agent (~/agent/agent.py, Python, Termux)
                                            │  key check · per-key tools · rate limit · audit log
                                            ▼
                                      phone :8080  llama-server, Qwen3.5-2B-Q4_0 (tool calling)
```

## Using it

| From | How |
|---|---|
| **brief** (this laptop) | `brief agent "how much storage is free?"` · `brief agent` (interactive) · in `brief chat`: `/context agent` or `brief chat --context agent`; inside chat `/status`, `/log [N]`, `/keys` |
| Browser | `http://<phone>:8090`, paste your key once (kept in that browser) |
| Terminal | `device-bench/termux/agent/phone-agent.py --url http://<phone>:8090 --key pa-… "question"` (no argument = interactive) |
| Any OpenAI-compatible app | base URL `http://<phone>:8090/v1`, model `phone-agent`, API key = your agent key |
| curl | `curl -H "Authorization: Bearer $KEY" http://<phone>:8090/v1/agent -d '{"query":"how much storage is free?"}'` |
| The phone itself | `ssh phone 'python agent/agent.py ask "…"'` |

`<phone>` is `10.20.2.98` on Mandara_WIFI, or the phone's Tailscale name or `100.x.y.z` address once it is on Tailscale.
Your owner key: `ssh phone cat .agent-key`.

**Speed:** about 40 s for a simple request when the instructions are cached, 2–4 min for the first request
after a restart or for multi-step requests (the 2B model reads ~5–8 tok/s and writes ~2–3 tok/s on this phone).
One request runs at a time; others wait (up to 4, then "busy").

## What it can do (the fixed tools)

| Tool | Does | Owner | Guests (default) |
|---|---|---|---|
| `get_time` | date and time | ✓ | ✓ |
| `calculator` | arithmetic (no code: numbers, operators, sqrt/log/… only) | ✓ | ✓ |
| `phone_status` | battery*, storage, memory, uptime, IP addresses, Wi-Fi* | ✓ | ✓ |
| `list_files`, `read_file` | in `~/agent-files` only (20 kB per read) | ✓ | ✓ |
| `write_file`, `delete_file` | in `~/agent-files` only (100 kB per write) | ✓ | – |
| `notify` | show a notification on the phone's screen* | ✓ | – |
| `run_script` | run a script **you** put in `~/agent-scripts/` (executable, no arguments, 60 s limit) | ✓ | – |

\* needs the Termux:API app (APK in the phone's Download folder; see setup). Without it these tools say "unavailable".

There is deliberately **no shell tool**. Paths are confined to `~/agent-files` (`..` and symlinks out are
refused). To give the agent a new ability, add a script, e.g. `~/agent-scripts/torch-on` containing
`termux-torch on`, then `chmod +x` it. Scripts run with Termux's rights, so only add ones you'd let anyone with an owner key run.

## Keys (on the phone)

From the laptop with brief (over `ssh phone`): `brief agent --status`, `brief agent --keys`,
`brief agent --add-key alice [--tools guest|all|a,b] [--per-hour N]`, `brief agent --remove-key alice`,
`brief agent --log 20` (who asked what, which tools, how long). Settings: `[agent]` in `tune.toml`.
Or directly on the phone:

```sh
ssh phone 'python agent/agent.py add-key alice'                         # guest tools, 30 requests/hour; prints the key ONCE
ssh phone 'python agent/agent.py add-key bob --tools get_time,calculator --per-hour 10'
ssh phone 'python agent/agent.py add-key laptop --tools all'            # full rights, no limit
ssh phone 'python agent/agent.py list-keys'
ssh phone 'python agent/agent.py remove-key alice'                       # takes effect immediately
```
Only SHA-256 hashes of keys are stored (`~/agent/config.json`, mode 600). Every request is logged to
`~/agent/agent.log` (time, key name, first 300 chars of the query, tools used): `ssh phone tail agent/agent.log`.
Tell invited people that you can read what they ask.

## Tailscale setup (your part; I can't sign in for you)

1. **Account:** sign up at <https://login.tailscale.com> (Google, GitHub or Microsoft).
2. **Phone app:** `tailscale.apk` (F-Droid build 1.106.4, armeabi-v7a, Android 8+) is in the phone's Download
   folder. Install it: plug the phone into the laptop by USB and I'll run `adb install`, or open it in the
   phone's file manager and allow the install.
3. **Sign in on the phone.** The phone gets no DNS on Mandara_WIFI, so its browser can't open the login page. Use either:
   - **QR code:** in the app choose to log in with a QR code and scan it with your other phone or laptop, or
   - **auth key:** on the laptop, <https://login.tailscale.com/admin/settings/keys> → *Generate auth key*
     (one-off, **no tags**, short expiry). In the app's sign-in screen open the top-right menu → *Use an auth key* → paste.
   Accept Android's VPN prompt. If even that fails, sign in once on mobile data or a hotspot.
4. **Keep it connected:** Android Settings → Network → VPN → Tailscale → *Always-on VPN* (I can set this over adb),
   and exempt Tailscale from battery optimization.
5. **Name:** in the admin console, Machines → the phone → *Edit machine name* → `moto-g6`. Then it is
   `http://moto-g6:8090` on every device with MagicDNS.
6. **Policy (who reaches what):** Access controls → paste `device-bench/termux/tailscale-policy.hujson`.
   Your devices: everything. Invited people: **only port 8090** (not SSH, not the raw LLM).
7. **Invite people:** Machines → the phone → *Share…* → send the link. They accept with their own Tailscale
   account, then use `http://<the name they see>:8090` and the key you made for them. Don't tag the phone: tagged
   machines can't be shared.
8. **This laptop** (so the briefer and `ssh phone` work from anywhere): `curl -fsSL https://tailscale.com/install.sh | sh`
   then `sudo tailscale up`. Then set `HostName moto-g6` in `~/.ssh/config` and `[remote] url = "http://moto-g6:8080"` in `tune.toml`.
9. Optional, may fix the phone's DNS: admin console → DNS → add global nameserver `1.1.1.1` and turn on
   *Override local DNS*. Tailscale sends those lookups over HTTPS, which this Wi-Fi doesn't block.

## Security notes

- Over Tailscale, traffic is end-to-end encrypted, and only your devices and people you shared with can connect at all.
  On Mandara_WIFI, ports 8080/8090 are also open to anyone on that Wi-Fi (key required; plain HTTP).
- The keys are the second lock: anyone with an owner key can write files and run your scripts on the phone. Give
  guests guest keys, and remove keys you no longer need.
- A small model can misread a request. With guest rights the worst case is reading `~/agent-files` or calling
  the calculator. Don't put private files in `~/agent-files` if guests have keys.
- The raw LLM on 8080 stays owner-only (its key is `~/.llm-key`; the policy blocks 8080 for guests).

## Files

| On the phone | In this repo |
|---|---|
| `~/agent/agent.py`, `~/agent/page.html` | `device-bench/termux/agent/` (+ `phone-agent.py`, the client) |
| `~/agent/config.json` (key hashes), `~/agent/agent.log`, `~/agent/server.log` | – |
| `~/bin/agent-loop`, `~/.termux/boot/10-llm` (starts it at boot), `~/bin/llm-stop` (stops it too) | `device-bench/termux/` |
| `~/agent-files/` (sandbox), `~/agent-scripts/` (your scripts) | – |
| `~/.agent-key` (owner key) | – |
| model `~/llm/models/Qwen3.5-2B-Q4_0.gguf` (default in `~/bin/start-llm` since this change) | `tune.toml` `[profiles.phone-remote]` matches it |
