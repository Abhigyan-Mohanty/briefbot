"""The phone backend ([server] backend = "phone"): llama-server runs on an Android phone attached over USB.

adb copies the binary, model and chat template to the phone (only when missing or changed), forwards
127.0.0.1:[server].port on this PC to [phone].port on the phone, and starts llama-server through `adb shell`.
Everything else in brief talks HTTP to the forwarded port, exactly as with the local server.

The "remote" backend (llama-server started by Termux on the phone, reached over Wi-Fi) needs none of this;
only the slot-cache hooks at the end apply to it."""
import os
import shlex
import subprocess
from pathlib import PurePosixPath

from .common import log, rel


class PhoneError(RuntimeError):
    pass


def adb_argv(tune, *args):
    serial = tune["phone"]["serial"]
    return ["adb", *(["-s", serial] if serial else []), *args]


def adb(tune, *args, check=True, timeout=60):
    try:
        r = subprocess.run(adb_argv(tune, *args), capture_output=True, text=True, timeout=timeout,
                           stdin=subprocess.DEVNULL)
    except FileNotFoundError:
        raise PhoneError("adb not found: install it (sudo apt install adb)") from None
    if check and r.returncode != 0:
        raise PhoneError(f"adb {' '.join(args)}: {(r.stderr or r.stdout).strip()}")
    return r.stdout.strip()


def remote(tune, *parts):
    return str(PurePosixPath(tune["phone"]["dir"], *parts))


def remote_files(tune):
    """Local file -> path on the phone, for everything llama-server needs there."""
    s, m = tune["server"], tune["model"]
    files = {rel(tune["phone"]["bin"]): remote(tune, "llama-server"),
             rel(m["path"]): remote(tune, "models", rel(m["path"]).name)}
    if m["chat_template"]:
        files[rel(m["chat_template"])] = remote(tune, "templates", rel(m["chat_template"]).name)
    return files


def check_device(tune):
    state = adb(tune, "get-state", check=False, timeout=10)
    if state != "device":
        who = tune["phone"]["serial"] or "the phone"
        raise PhoneError(f"{who} is not ready over USB (adb get-state: {state or 'no device'}). "
                         "Plug it in, enable USB debugging and accept the prompt on the phone; check with `adb devices`.")


def _remote_size(tune, path):
    out = adb(tune, "shell", f"stat -c %s {shlex.quote(path)} 2>/dev/null || echo -1", check=False)
    try:
        return int(out.splitlines()[-1])
    except (ValueError, IndexError):
        return -1


def push_if_changed(tune, local, dest):
    size = os.path.getsize(local)
    if _remote_size(tune, dest) == size:
        return
    log(f"copying {local.name} to the phone ({size / 1e9:.2f} GB)...")
    adb(tune, "shell", f"mkdir -p {shlex.quote(str(PurePosixPath(dest).parent))}")
    adb(tune, "push", str(local), dest, timeout=3600)


def port_in_use(tune):
    """True if something on the phone listens on [phone].port, e.g. the Termux server (backend "remote"), which
    the adb shell user cannot stop."""
    hexport = f":{int(tune['phone']['port']):04X} "
    out = adb(tune, "shell", "cat /proc/net/tcp /proc/net/tcp6 2>/dev/null", check=False)
    return any(hexport in line and line.split()[3] == "0A" for line in out.splitlines()[1:] if len(line.split()) > 3)


def prepare(tune):
    """Make the phone ready to run the server that server_argv describes. Raises PhoneError."""
    check_device(tune)
    kill_remote(tune)  # one model at a time: the phone has ~2.4 GB free
    if port_in_use(tune):
        raise PhoneError(f"port {tune['phone']['port']} is taken on the phone: probably the always-on Termux server. "
                         "Use it with --profile phone-remote, or stop it first (ssh phone bin/llm-stop); two models "
                         "at once would not fit in the phone's memory.")
    for local, dest in remote_files(tune).items():
        if not local.exists():
            raise PhoneError(f"{local} not found")
        push_if_changed(tune, local, dest)
    adb(tune, "shell", f"chmod 755 {shlex.quote(remote(tune, 'llama-server'))}; mkdir -p {shlex.quote(remote(tune, 'slots'))}")
    adb(tune, "forward", f"tcp:{tune['server']['port']}", f"tcp:{tune['phone']['port']}")


def kill_remote(tune=None, serial=None):
    """Stop llama-server on the phone (killing the local `adb shell` does not always reach it)."""
    argv = ["adb", *(["-s", serial] if serial else [])] if tune is None else adb_argv(tune)
    try:
        subprocess.run(argv + ["shell", "pkill -x llama-server"], capture_output=True, timeout=15,
                       stdin=subprocess.DEVNULL)
    except (OSError, subprocess.TimeoutExpired):
        pass


def wrap_argv(tune, argv):
    """llama-server's argv (already with phone paths) -> the local command that runs it on the phone."""
    return adb_argv(tune, "shell", f"cd {shlex.quote(tune['phone']['dir'])} && exec {shlex.join(argv)}")


# Slot caches: llama-server saves them on the phone; brief keeps a mirror in .cache/slots so its checks
# (does this cache exist, which is newest, drop old ones) work unchanged. With "remote" the mirror is an empty
# marker file (the cache itself stays on the phone) and old caches are deleted over ssh.
def slot_pulled(tune, local_path):
    if tune["server"]["backend"] == "remote":
        local_path.touch()
    elif tune["server"]["backend"] == "phone":
        try:
            adb(tune, "pull", remote(tune, "slots", local_path.name), str(local_path), timeout=600)
        except (PhoneError, subprocess.TimeoutExpired) as e:
            log(f"could not copy the saved cache from the phone ({e}); the next start rebuilds it")


def slot_needed(tune, local_path):
    if tune["server"]["backend"] == "phone":
        push_if_changed(tune, local_path, remote(tune, "slots", local_path.name))


def slot_removed(tune, name):
    if tune["server"]["backend"] == "phone":
        adb(tune, "shell", f"rm -f {shlex.quote(remote(tune, 'slots', name))}", check=False)
    elif tune["server"]["backend"] == "remote" and tune["remote"]["ssh_host"]:
        path = str(PurePosixPath(tune["remote"]["slot_dir"], name))
        try:
            subprocess.run(["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", tune["remote"]["ssh_host"],
                            f"rm -f {shlex.quote(path)}"], capture_output=True, timeout=30, stdin=subprocess.DEVNULL)
        except (OSError, subprocess.TimeoutExpired):
            log(f"could not delete the old cache {name} on {tune['remote']['ssh_host']}")
