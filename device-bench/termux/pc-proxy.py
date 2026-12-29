#!/usr/bin/env python3
"""Tiny HTTP/HTTPS (CONNECT) proxy for the phone, so Termux can install packages when the Wi-Fi
won't answer the phone's DNS queries. The laptop resolves the names.

Listens on 127.0.0.1 by default (or a LAN address, accepting only the given client IP). Reach it from the phone with either
  adb reverse tcp:3128 tcp:3128                 (USB)
  ssh -R 3128:127.0.0.1:3128 phone              (wireless, once sshd runs)
then in Termux:  export http_proxy=http://127.0.0.1:3128 https_proxy=http://127.0.0.1:3128
"""
import asyncio
import sys
from urllib.parse import urlsplit

# usage: pc-proxy.py [PORT] [BIND_ADDR] [ALLOWED_CLIENT_IP]
#   e.g. pc-proxy.py 3128 10.20.2.91 10.20.2.98   (over Wi-Fi, only the phone may use it)
PORT = int(sys.argv[1]) if len(sys.argv) > 1 else 3128
BIND = sys.argv[2] if len(sys.argv) > 2 else "127.0.0.1"
ALLOW = {"127.0.0.1"} | ({sys.argv[3]} if len(sys.argv) > 3 else set())


async def pipe(r, w):
    try:
        while data := await r.read(65536):
            w.write(data)
            await w.drain()
    except (ConnectionError, asyncio.CancelledError):
        pass
    finally:
        w.close()


async def handle(cr, cw):
    if cw.get_extra_info("peername")[0] not in ALLOW:
        cw.close()
        return
    try:
        head = await cr.readuntil(b"\r\n\r\n")
    except (asyncio.IncompleteReadError, asyncio.LimitOverrunError, ConnectionError):
        cw.close()
        return
    first, _, rest = head.partition(b"\r\n")
    try:
        method, target, version = first.decode("latin-1").split(" ", 2)
    except ValueError:
        cw.close()
        return
    try:
        if method == "CONNECT":
            host, _, port = target.rpartition(":")
            ur, uw = await asyncio.open_connection(host, int(port))
            cw.write(b"HTTP/1.1 200 Connection established\r\n\r\n")
            await cw.drain()
        else:
            u = urlsplit(target)
            ur, uw = await asyncio.open_connection(u.hostname, u.port or 80)
            path = (u.path or "/") + (f"?{u.query}" if u.query else "")
            lines = [l for l in rest.split(b"\r\n") if not l.lower().startswith(b"proxy-")]
            uw.write(f"{method} {path} {version}\r\n".encode("latin-1") + b"\r\n".join(lines))
        print(method, target, flush=True)
    except OSError as e:
        cw.write(f"HTTP/1.1 502 Bad Gateway\r\n\r\n{e}\r\n".encode())
        cw.close()
        return
    await asyncio.gather(pipe(cr, uw), pipe(ur, cw))


async def main():
    srv = await asyncio.start_server(handle, BIND, PORT)
    print(f"proxy on {BIND}:{PORT}, clients {sorted(ALLOW)}", flush=True)
    async with srv:
        await srv.serve_forever()


asyncio.run(main())
