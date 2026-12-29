//! The phone backend ([server] backend = "phone"): llama-server runs on an Android phone attached over USB.
//!
//! adb copies the binary, model and chat template to the phone (only when missing or changed), forwards
//! 127.0.0.1:[server].port on this PC to [phone].port on the phone, and starts llama-server through `adb shell`.
//! Everything else in brief talks HTTP to the forwarded port, exactly as with the local server.
//!
//! The "remote" backend (llama-server started by Termux on the phone, reached over Wi-Fi) needs none of this;
//! only the slot-cache hooks at the end apply to it.
use crate::common::*;
use crate::pytext::strip;
use crate::tune::Tune;
use std::path::{Path, PathBuf};

fn trouble<T>(t: String) -> Res<T> {
    Err(Fail::Err("PhoneError", t))
}

fn adb_argv(serial: &str, args: &[&str]) -> Vec<String> {
    let mut a = vec!["adb".to_string()];
    if !serial.is_empty() {
        a.extend(["-s".into(), serial.into()]);
    }
    a.extend(args.iter().map(|x| x.to_string()));
    a
}

fn adb(tune: &Tune, args: &[&str], check: bool, secs: u64) -> Res<String> {
    let r = match run(&adb_argv(&tune.s("phone", "serial"), args), secs) {
        Err(Fail::Err("FileNotFoundError", _)) => return trouble("adb not found: install it (sudo apt install adb)".into()),
        r => r?,
    };
    if check && !r.ok {
        return trouble(format!("adb {}: {}", args.join(" "), r.why()));
    }
    Ok(strip(&r.out).into())
}

pub fn remote(tune: &Tune, parts: &[&str]) -> String {
    let mut p = PathBuf::from(tune.s("phone", "dir"));
    p.extend(parts);
    p.to_string_lossy().into_owned()
}

/// (local file, path on the phone) for everything llama-server needs there.
fn remote_files(tune: &Tune) -> Vec<(PathBuf, String)> {
    let model = tune.model_path();
    let there = remote(tune, &["models", &name_of(&model)]);
    let mut files = vec![(rel(&tune.s("phone", "bin")), remote(tune, &["llama-server"])), (model, there)];
    if tune.on("model", "chat_template") {
        let t = rel(&tune.s("model", "chat_template"));
        let there = remote(tune, &["templates", &name_of(&t)]);
        files.push((t, there));
    }
    files
}

fn check_device(tune: &Tune) -> Res<()> {
    let state = adb(tune, &["get-state"], false, 10)?;
    if state == "device" {
        return Ok(());
    }
    let or = |a: &str, b: &str| if a.is_empty() { b.to_string() } else { a.to_string() };
    trouble(format!(
        "{} is not ready over USB (adb get-state: {}). Plug it in, enable USB debugging and accept the prompt on the phone; check with `adb devices`.",
        or(&tune.s("phone", "serial"), "the phone"),
        or(&state, "no device")
    ))
}

fn push_if_changed(tune: &Tune, local: &Path, dest: &str) -> Res<()> {
    let size = at(local, std::fs::metadata(local))?.len();
    let there = adb(tune, &["shell", &format!("stat -c %s {} 2>/dev/null || echo -1", sh_quote(dest))], false, 60)?;
    if there.lines().last().and_then(|l| l.trim().parse().ok()) == Some(size) {
        return Ok(());
    }
    log(format!("copying {} to the phone ({:.2} GB)...", name_of(local), size as f64 / 1e9));
    let parent = Path::new(dest).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    adb(tune, &["shell", &format!("mkdir -p {}", sh_quote(&parent))], true, 60)?;
    adb(tune, &["push", &local.to_string_lossy(), dest], true, 3600).map(drop)
}

/// True if something on the phone listens on [phone].port, e.g. the Termux server (backend "remote"), which
/// the adb shell user cannot stop.
fn port_in_use(tune: &Tune) -> Res<bool> {
    let hex = format!(":{:04X} ", tune.i("phone", "port"));
    let out = adb(tune, &["shell", "cat /proc/net/tcp /proc/net/tcp6 2>/dev/null"], false, 60)?;
    Ok(out.lines().skip(1).any(|l| l.contains(&hex) && l.split_whitespace().nth(3) == Some("0A")))
}

/// Make the phone ready to run the server that server_argv describes.
pub fn prepare(tune: &Tune) -> Res<()> {
    check_device(tune)?;
    kill_remote(&tune.s("phone", "serial")); // one model at a time: the phone has ~2.4 GB free
    if port_in_use(tune)? {
        return trouble(format!(
            "port {} is taken on the phone: probably the always-on Termux server. Use it with --profile phone-remote, or stop it first \
             (ssh phone bin/llm-stop); two models at once would not fit in the phone's memory.",
            tune.s("phone", "port")
        ));
    }
    for (local, dest) in remote_files(tune) {
        if !local.exists() {
            return trouble(format!("{} not found", local.display()));
        }
        push_if_changed(tune, &local, &dest)?;
    }
    let make = format!("chmod 755 {}; mkdir -p {}", sh_quote(&remote(tune, &["llama-server"])), sh_quote(&remote(tune, &["slots"])));
    adb(tune, &["shell", &make], true, 60)?;
    adb(tune, &["forward", &format!("tcp:{}", tune.s("server", "port")), &format!("tcp:{}", tune.s("phone", "port"))], true, 60).map(drop)
}

/// Stop llama-server on the phone (killing the local `adb shell` does not always reach it).
pub fn kill_remote(serial: &str) {
    let _ = run(&adb_argv(serial, &["shell", "pkill -x llama-server"]), 15);
}

/// llama-server's argv (already with phone paths) -> the local command that runs it on the phone.
pub fn wrap_argv(tune: &Tune, argv: &[String]) -> Vec<String> {
    let cmd: Vec<String> = argv.iter().map(|a| sh_quote(a)).collect();
    adb_argv(&tune.s("phone", "serial"), &["shell", &format!("cd {} && exec {}", sh_quote(&tune.s("phone", "dir")), cmd.join(" "))])
}

// Slot caches: llama-server saves them on the phone; brief keeps a mirror in .cache/slots so its checks
// (does this cache exist, which is newest, drop old ones) work unchanged. With "remote" the mirror is an empty
// marker file (the cache itself stays on the phone) and old caches are deleted over ssh.
pub fn slot_pulled(tune: &Tune, local: &Path) -> Res<()> {
    if tune.is_remote() {
        let f = at(local, std::fs::OpenOptions::new().create(true).append(true).open(local))?;
        at(local, f.set_modified(std::time::SystemTime::now()))?;
    } else if tune.is_phone() {
        if let Err(e) = adb(tune, &["pull", &remote(tune, &["slots", &name_of(local)]), &local.to_string_lossy()], true, 600) {
            log(format!("could not copy the saved cache from the phone ({e}); the next start rebuilds it"));
        }
    }
    Ok(())
}
pub fn slot_needed(tune: &Tune, local: &Path) -> Res<()> {
    if tune.is_phone() {
        push_if_changed(tune, local, &remote(tune, &["slots", &name_of(local)]))?;
    }
    Ok(())
}
pub fn slot_removed(tune: &Tune, name: &str) -> Res<()> {
    let host = tune.s("remote", "ssh_host");
    if tune.is_phone() {
        adb(tune, &["shell", &format!("rm -f {}", sh_quote(&remote(tune, &["slots", name])))], false, 60)?;
    } else if tune.is_remote() && !host.is_empty() {
        let path = Path::new(&tune.s("remote", "slot_dir")).join(name);
        if ssh(&host, &format!("rm -f {}", sh_quote(&path.to_string_lossy())), 30).is_err() {
            log(format!("could not delete the old cache {name} on {host}"));
        }
    }
    Ok(())
}

pub fn ssh(host: &str, cmd: &str, secs: u64) -> Res<Done> {
    run(&["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", host, cmd], secs)
}
