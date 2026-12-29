# Reaching the phone from other devices over the internet

The phone: Motorola moto g(6), Android 9, **32-bit only** (armeabi-v7a), on Wi-Fi. This laptop is on an
institutional network (172.16.232.0/21). Networks like that, and mobile data, usually block incoming
connections (NAT/CGNAT, client isolation), so **the phone can't simply be "dialled into" from outside**. Every
method below works around that in one of three ways:

1. **Overlay network (VPN mesh):** every device joins a private encrypted network and gets a fixed address. *(Tailscale, ZeroTier, self-hosted WireGuard/Headscale.)*
2. **Outbound tunnel:** the phone dials out to a relay, and other devices connect to the relay. *(Cloudflare Tunnel, ngrok, reverse SSH.)*
3. **Same network only:** works only when both devices are on the same Wi-Fi, not over the internet. *(adb over Wi-Fi, plain SSH on the LAN.)*

What you get once a path exists depends on what runs on the phone:

| Service on the phone | Gives you | Comes from |
|---|---|---|
| **SSH server** (Termux `sshd`, port 8022) | a shell, file copy (`scp`/`sftp`), port tunnels | Termux app + `pkg install openssh` |
| **llama-server** (port 8080) | the LLM over HTTP: OpenAI-compatible API (+ web chat if enabled) | our 32-bit build (`bin/llama.cpp/android-current/`) |
| **adb** (port 5555) | full developer shell, install apps, `scrcpy` screen mirroring | built into Android, **never expose to the internet** |

## Summary

| Method | Type | Works from | Needs on the phone | Cost | Fit for this phone |
|---|---|---|---|---|---|
| **Tailscale** | mesh VPN (WireGuard) | Linux, Windows, macOS, iOS, Android, browsers via Funnel | Tailscale app (Android 8+) | free personal plan | ★★★ **recommended** |
| ZeroTier | mesh VPN | Linux, Windows, macOS, iOS, Android | ZeroTier One app (Android 8+) | free tier (limited devices) | ★★☆ |
| Self-hosted WireGuard / Headscale | mesh/VPN you run | anything with WireGuard | WireGuard or Tailscale app | a VPS (~$4–6/month) | ★★☆ most control, most work |
| Cloudflare Tunnel | outbound tunnel (HTTPS) | **any browser / HTTP client, no install** | `cloudflared` (in Termux) | free; own domain on Cloudflare for a fixed URL | ★★☆ best for a public LLM URL |
| ngrok (and similar) | outbound tunnel | any browser / client | `ngrok` agent (in Termux) | free tier with limits | ★☆☆ quick demos |
| Reverse SSH tunnel | outbound tunnel | anything with SSH | Termux `ssh`/`autossh` | a VPS with a public IP | ★☆☆ classic, fiddly |
| Router port forwarding | direct | anything | nothing extra | free | ✗ impossible on institutional Wi-Fi / mobile data; unsafe |
| adb / SSH over Wi-Fi | LAN only | devices on the same Wi-Fi | nothing / Termux | free | LAN admin only (may be blocked by client isolation) |
| Remote-desktop apps (RustDesk, AnyDesk, TeamViewer) | vendor relay | their client apps | their Android app | free/paid | screen control only, not for the LLM |

---

## 1. Tailscale (recommended)

**What it is:** a mesh VPN built on WireGuard. Each device signs in with the same account (Google, GitHub,
Microsoft, …) and gets a stable private address (`100.x.y.z`) and a name (MagicDNS, e.g. `moto-g6`). Devices
connect directly when they can. On restrictive networks they relay through Tailscale's DERP servers, so it still works, just
slower. Traffic is end-to-end encrypted.

- **Phone:** Tailscale app from Play Store or F-Droid; current versions need **Android 8.0+**, so Android 9 is OK. Turn on Android's *Always-on VPN* for it and exempt it from battery optimization.
- **Other devices:** Linux `curl -fsSL https://tailscale.com/install.sh | sh && sudo tailscale up`; apps for Windows, macOS, iOS, Android.
- **Use:** `ssh -p 8022 moto-g6` (Termux sshd), `http://moto-g6:8080` (llama-server), `adb connect moto-g6:5555` (only inside the tailnet).
- **Pros:** no open ports, works across any network (institutional Wi-Fi, mobile data, home), encrypted, access lists (ACLs) per device/port, free for personal use.
- **Cons:** every client device must run Tailscale (except via *Funnel*, which publishes a service to the public internet; treat that like Cloudflare Tunnel). An account is held by a third party. Tailscale's own "Tailscale SSH" server is not available on Android, so SSH still needs Termux's `sshd`.
- Docs: <https://tailscale.com/docs/install/android>, F-Droid: <https://f-droid.org/packages/com.tailscale.ipn/>

## 2. ZeroTier

**What it is:** a virtual network switch. Devices join a network ID that you approve in the ZeroTier Central web console.
It works like Tailscale, but at a lower network level (Ethernet-like), with manual approval of members.

- **Phone:** ZeroTier One app (current builds list **Android 8.0+**).
- **Pros:** flexible (bridging, multicast), self-hostable controller.
- **Cons:** more manual setup than Tailscale, no built-in names (you use IPs), a smaller free tier.
- Docs: <https://docs.zerotier.com/android/>

## 3. Self-hosted WireGuard or Headscale

**What it is:** your own VPN hub on a rented server with a public IP. Plain WireGuard is a hub-and-spoke VPN.
**Headscale** is an open-source re-implementation of the Tailscale control server, so you keep the Tailscale apps but nothing
depends on Tailscale Inc.

- **Phone:** WireGuard app, or the Tailscale app pointed at your Headscale server.
- **Pros:** no third-party account, full control.
- **Cons:** you run and secure a server, which costs money and maintenance.

## 4. Cloudflare Tunnel (public HTTPS URL)

**What it is:** `cloudflared` on the phone keeps an outbound connection to Cloudflare. Cloudflare serves your
service at an HTTPS address, e.g. `https://llm.yourdomain.com`, so **any device with a browser can reach it, with no app
install**.

- **Phone:** `cloudflared` inside Termux (verify with `pkg search cloudflared`).
- **Quick test without an account:** `cloudflared tunnel --url http://localhost:8080` prints a random `*.trycloudflare.com` URL. It's temporary and public, so keep llama-server's `--api-key` on.
- **Fixed URL:** needs a free Cloudflare account and a domain on Cloudflare. Put **Cloudflare Access** in front (e.g. one-time code to your email) so only you get in.
- **Pros:** universal access (any phone, any computer, any browser), HTTPS included, no inbound ports.
- **Cons:** it's public on the internet, so authentication is essential. Cloudflare sees the traffic (TLS terminates there): your mail text would pass through Cloudflare. SSH needs `cloudflared` on the client too.

## 5. ngrok (and similar: localtunnel, pinggy, …)

**What it is:** an outbound tunnel like Cloudflare's, with a hosted URL. The `ngrok` agent runs on the phone (in Termux).
- **Pros:** one command, good for a quick demo.
- **Cons:** free-tier limits (bandwidth, one endpoint, interstitial page); TCP/SSH tunnels may need a verified account. It's a third party in the data path.

## 6. Reverse SSH tunnel to a server

**What it is:** the phone runs `ssh -N -R 2222:localhost:8022 -R 8080:localhost:8080 you@vps` (kept alive with
`autossh`). You then connect to the VPS, which forwards to the phone.
- **Pros:** only SSH, no extra services; it's encrypted.
- **Cons:** needs a VPS; reconnect logic is fiddly on Android (Doze, network changes); exposing ports on the VPS needs care (`GatewayPorts`).

## 7. Router port forwarding / public IP

Open a port on the router to the phone. **Not possible here**: institutional networks and mobile carriers don't
give you router access or a public IP (CGNAT). It's also unsafe: the phone would face the open internet directly.

## 8. Same Wi-Fi only (not internet)

- **adb over Wi-Fi:** on Android 9, plug in USB, run `adb tcpip 5555`, then `adb connect <phone-ip>:5555`. This lasts until the phone reboots. (Android 11+ has "Wireless debugging" pairing; this phone does not.) adb gives full control of the phone with weak network security, so **use it only on trusted networks or inside Tailscale, never through a public tunnel.**
- **SSH on the LAN:** `ssh -p 8022 <phone-ip>` once Termux `sshd` runs.
- Institutional Wi-Fi often isolates clients from each other, so even this may fail. Tailscale avoids the problem.

## 9. Screen control (not needed for the LLM)

- **scrcpy** (open source, on the PC): mirrors and controls the phone screen over adb. It works over USB, adb-over-Wi-Fi, or adb inside Tailscale.
- **RustDesk / AnyDesk / TeamViewer:** remote-desktop apps with their own relays (check that the Android app supports Android 9).

---

## SSH on this phone specifically

This phone has no built-in SSH server. The two practical choices:

| | **Termux + OpenSSH** (recommended) | **Dropbear run through adb** |
|---|---|---|
| Install | Termux app (F-Droid build: Android 7+, has armeabi-v7a) + `pkg install openssh` | nothing installed; a small binary in `/data/local/tmp` (we'd compile it with the NDK) |
| Survives reboot | yes, with the Termux:Boot add-on | no: must be restarted over USB after each reboot |
| Runs as | the Termux app's user (sandboxed home `~`) | the `shell` user (same as `adb shell`, can see `/data/local/tmp`) |
| Login | key or password, port 8022, any username | key only (Android has no password database) |
| Extras | full package manager (python, git, cloudflared, …) | none |

Termux setup (on the phone, inside Termux):
```sh
pkg update && pkg install openssh
passwd                      # or put your PC's public key in ~/.ssh/authorized_keys
sshd                        # listens on port 8022
whoami                      # the username to use (Termux accepts any username)
```
From the PC: `ssh -p 8022 <phone-ip-or-tailscale-name>`; copy files with `scp -P 8022 file <phone>:`.

Install Termux from F-Droid (<https://f-droid.org/packages/com.termux/>) or its GitHub releases, and get Termux:Boot
**from the same source**: add-ons must be signed by the same publisher as Termux.

## Security checklist

- Never expose **adb** (5555) beyond USB/trusted LAN/Tailscale.
- Always start llama-server with `--api-key` when it listens on anything other than `127.0.0.1`. (`/health` stays public by design.)
- With Tailscale, add an ACL so only your devices can reach ports 8022/8080 on the phone.
- With a public tunnel (Cloudflare/ngrok), put an authentication layer in front (Cloudflare Access) in addition to the API key.
- The briefer sends your email text to the model. Over Tailscale it stays encrypted between your own devices. Through a public tunnel it passes through the tunnel provider.

Sources: [Tailscale Android install](https://tailscale.com/docs/install/android) ·
[Tailscale on F-Droid](https://www.f-droid.org/en/packages/com.tailscale.ipn/) ·
[Termux on F-Droid](https://f-droid.org/en/packages/com.termux/) ·
[ZeroTier Android docs](https://docs.zerotier.com/android/) ·
[ZeroTier One 1.16.0 (Android 8.0+)](https://www.apkmirror.com/apk/zerotier-inc/zerotier-one/zerotier-one-1-16-0-1-release/zerotier-one-1-16-0-1-android-apk-download) ·
[llama-server API key](https://www.simplified.guide/llama-cpp/server-set-api-key).
Checked 2026-12-11; app minimum versions change over time.
