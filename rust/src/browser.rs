//! Drives Chromium over the DevTools protocol for the mail sources that only have a web page.
//! Started with the same switches and identity as Playwright did, so existing sign-ins in profiles/ keep working.
use crate::cleanup::BROWSERS;
use crate::common::*;
use crate::pyjson::str_repr;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

const ARGS: &str = include_str!("chromium_args.txt");

/// The newest Chromium in $PLAYWRIGHT_BROWSERS_PATH (default bin/ms-playwright).
pub fn chromium() -> Res<PathBuf> {
    let dir = std::env::var_os("PLAYWRIGHT_BROWSERS_PATH").map(PathBuf::from).unwrap_or_else(|| ROOT.join("bin/ms-playwright"));
    let rev = |p: &PathBuf| name_of(p).strip_prefix("chromium-").and_then(|r| r.parse::<u64>().ok());
    let mut found: Vec<(u64, PathBuf)> = list(&dir).into_iter().filter_map(|p| Some((rev(&p)?, p))).collect();
    found.sort();
    let exe = found.pop().map(|(_, p)| if p.join("chrome-linux64").is_dir() { p.join("chrome-linux64/chrome") } else { p.join("chrome-linux/chrome") });
    exe.filter(|e| e.exists()).map_or_else(|| fail(format!("no Chromium in {}", dir.display())), Ok)
}

fn trouble<T>(t: impl Into<String>) -> Res<T> {
    Err(Fail::Err("Error", t.into()))
}

pub struct Page {
    child: Child,
    to: std::fs::File,
    from: Receiver<Value>,
    id: u64,
    /// The page's session, and its main frame.
    session: String,
    frame: String,
    identity: Value,
    /// (loader, "DOMContentLoaded") pairs seen, and the main frame's current loader.
    loaded: Vec<String>,
    loader: String,
}

impl Page {
    pub fn open(profile: &Path) -> Res<Page> {
        let exe = chromium()?;
        let mut c = Command::new(&exe);
        c.args(ARGS.lines().filter(|l| !l.is_empty()));
        c.arg(format!("--user-data-dir={}", profile.display())).arg("--remote-debugging-pipe");
        if let Ok(more) = std::env::var("BRIEF_CHROME_ARGS") {
            c.args(more.split('\n').filter(|a| !a.is_empty())); // for tests: one switch per line
        }
        c.arg("about:blank").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).process_group(0);
        let ((r3, to), (from, w4)) = (pipe()?, pipe()?);
        let (a, b) = (r3.as_raw_fd(), w4.as_raw_fd());
        // SAFETY: only dup2/fcntl between fork and exec. The copies are moved out of the way first, so that 3
        // and 4 can't be overwritten before they are used.
        unsafe {
            c.pre_exec(move || {
                let (a, b) = (libc::fcntl(a, libc::F_DUPFD, 10), libc::fcntl(b, libc::F_DUPFD, 10));
                if a < 0 || b < 0 || libc::dup2(a, 3) < 0 || libc::dup2(b, 4) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                libc::close(a);
                libc::close(b);
                Ok(())
            });
        }
        let child = at(&exe, c.spawn())?;
        lock(&BROWSERS).push(child.id() as i32);
        drop((r3, w4));
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let mut r = BufReader::new(std::fs::File::from(from));
            let mut buf = vec![];
            while r.read_until(0, &mut buf).is_ok_and(|n| n > 0) {
                buf.pop();
                if serde_json::from_slice(&buf).is_ok_and(|v| tx.send(v).is_err()) {
                    break;
                }
                buf.clear();
            }
        });
        let mut p = Page {
            child, to: to.into(), from: rx, id: 0, session: String::new(), frame: String::new(), identity: json!({}), loaded: vec![], loader: String::new(),
        };
        p.set_up()?;
        Ok(p)
    }

    fn set_up(&mut self) -> Res<()> {
        let v = self.call("", "Browser.getVersion", json!({}))?;
        let ver = v["product"].as_str().and_then(|p| p.rsplit('/').next()).unwrap_or("0").to_string();
        self.identity = json!({
            "userAgent": format!("Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{ver} Safari/537.36"),
            "userAgentMetadata": {"mobile": false, "model": "", "architecture": "x86", "platform": "Linux", "platformVersion": ""},
        });
        self.call("", "Target.setAutoAttach", json!({"autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true}))?;
        let end = Instant::now() + Duration::from_secs(30);
        while self.session.is_empty() {
            self.step(end)?;
        }
        let tree = self.page("Page.getFrameTree", json!({}))?;
        self.frame = tree["frameTree"]["frame"]["id"].as_str().unwrap_or("").into();
        self.page("Page.enable", json!({}))?;
        self.page("Page.setLifecycleEventsEnabled", json!({"enabled": true}))?;
        self.page("Emulation.setDeviceMetricsOverride", json!({"width": 1400, "height": 1000, "deviceScaleFactor": 1, "mobile": false, "screenWidth": 1400, "screenHeight": 1000}))?;
        self.page("Emulation.setFocusEmulationEnabled", json!({"enabled": true}))?;
        Ok(())
    }

    fn send(&mut self, session: &str, method: &str, params: Value) -> Res<u64> {
        self.id += 1;
        let mut m = json!({"id": self.id, "method": method, "params": params});
        if !session.is_empty() {
            m["sessionId"] = json!(session);
        }
        let mut b = m.to_string().into_bytes();
        b.push(0);
        self.to.write_all(&b).or_else(|_| trouble("the browser closed unexpectedly"))?;
        Ok(self.id)
    }

    /// Next message, with events already dealt with.
    fn step(&mut self, until: Instant) -> Res<Value> {
        let m = match self.from.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok(m) => m,
            Err(RecvTimeoutError::Timeout) => return Err(Fail::Err("TimeoutError", "the browser did not answer in time".into())),
            Err(RecvTimeoutError::Disconnected) => {
                hold_if_quitting();
                return trouble("the browser closed unexpectedly (is another one using this profile?)");
            }
        };
        let p = &m["params"];
        let from = m["sessionId"].as_str().unwrap_or("");
        match m["method"].as_str().unwrap_or("") {
            "Target.attachedToTarget" => {
                let session = p["sessionId"].as_str().unwrap_or("").to_string();
                let kind = p["targetInfo"]["type"].as_str().unwrap_or("").to_string();
                self.adopt(&session, &kind)?;
            }
            // images, media and fonts: the scraper only needs text, and pages load much faster
            "Fetch.requestPaused" => {
                let (id, session) = (p["requestId"].clone(), from.to_string());
                self.send(&session, "Fetch.failRequest", json!({"requestId": id, "errorReason": "Failed"}))?;
            }
            "Page.javascriptDialogOpening" => {
                let session = from.to_string();
                self.send(&session, "Page.handleJavaScriptDialog", json!({"accept": false}))?;
            }
            "Page.frameNavigated" if from == self.session && p["frame"]["parentId"].is_null() => {
                self.loader = p["frame"]["loaderId"].as_str().unwrap_or("").into();
            }
            "Page.lifecycleEvent" if from == self.session && p["name"] == "DOMContentLoaded" && p["frameId"] == self.frame.as_str() => {
                self.loaded.push(p["loaderId"].as_str().unwrap_or("").into());
            }
            _ => {}
        }
        Ok(m)
    }

    /// A new page, frame or worker: give it our identity and let it run.
    fn adopt(&mut self, session: &str, kind: &str) -> Res<()> {
        let mut first = vec![];
        if ["page", "iframe"].contains(&kind) {
            let block: Vec<Value> = ["Image", "Media", "Font"].iter().map(|t| json!({"urlPattern": "*", "resourceType": t})).collect();
            first.push(("Fetch.enable", json!({"patterns": block})));
            first.push(("Target.setAutoAttach", json!({"autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true})));
        }
        first.push((if kind == "service_worker" { "Network.setUserAgentOverride" } else { "Emulation.setUserAgentOverride" }, self.identity.clone()));
        first.push(("Runtime.runIfWaitingForDebugger", json!({})));
        for (m, p) in first {
            self.send(session, m, p)?;
        }
        if kind == "page" && self.session.is_empty() {
            self.session = session.into();
        }
        Ok(())
    }

    fn call(&mut self, session: &str, method: &str, params: Value) -> Res<Value> {
        let id = self.send(session, method, params)?;
        let end = Instant::now() + Duration::from_secs(60);
        loop {
            let mut m = self.step(end)?;
            if m["id"] == id {
                if let Some(e) = m["error"]["message"].as_str() {
                    return trouble(format!("{method}: {e}"));
                }
                return Ok(m["result"].take());
            }
        }
    }
    fn page(&mut self, method: &str, params: Value) -> Res<Value> {
        self.call(&self.session.clone(), method, params)
    }

    pub fn pause(&mut self, ms: u64) -> Res<()> {
        let end = Instant::now() + Duration::from_millis(ms);
        loop {
            match self.step(end) {
                Err(Fail::Err("TimeoutError", _)) => return Ok(()),
                r => r?,
            };
        }
    }

    /// Opens a page and waits until its text has been read in.
    pub fn goto(&mut self, url: &str) -> Res<()> {
        let r = self.page("Page.navigate", json!({"url": url}))?;
        if let Some(e) = r["errorText"].as_str().filter(|e| !e.is_empty()) {
            return trouble(format!("Page.goto: {e} at {url}"));
        }
        let loader = r["loaderId"].as_str().unwrap_or("").to_string();
        self.wait_loaded("Page.goto", |p| loader.is_empty() || p.loaded.contains(&loader) || (p.loader != loader && p.loaded.contains(&p.loader) && !p.loader.is_empty()))
    }
    fn wait_loaded(&mut self, what: &str, done: impl Fn(&Page) -> bool) -> Res<()> {
        let end = Instant::now() + Duration::from_secs(60);
        while !done(self) {
            if let Err(Fail::Err("TimeoutError", _)) = self.step(end) {
                return Err(Fail::Err("TimeoutError", format!("{what}: Timeout 60000ms exceeded.")));
            }
        }
        Ok(())
    }

    /// The value of a JavaScript expression in the page.
    pub fn eval(&mut self, js: &str) -> Res<Value> {
        let mut r = self.page("Runtime.evaluate", json!({"expression": js, "returnByValue": true, "awaitPromise": true}))?;
        if r["exceptionDetails"].is_object() {
            let e = &r["exceptionDetails"];
            return trouble(e["exception"]["description"].as_str().or(e["text"].as_str()).unwrap_or("script error").lines().next().unwrap_or(""));
        }
        Ok(r["result"]["value"].take())
    }
    /// For polling: false while the page is changing.
    pub fn check(&mut self, js: &str) -> Res<bool> {
        match self.eval(js) {
            Ok(v) => Ok(v == true),
            Err(Fail::Err("Error", t)) if t.starts_with("Runtime.evaluate:") => Ok(false),
            Err(e) => Err(e),
        }
    }
    pub fn has(&mut self, css: &str) -> Res<bool> {
        self.check(&format!("!!document.querySelector({})", json!(css)))
    }
    pub fn host(&mut self) -> Res<Option<String>> {
        Ok(self.eval("location.hostname").ok().and_then(|v| v.as_str().map(String::from)))
    }

    /// A real mouse click in the middle of the element that this expression gives.
    pub fn click(&mut self, el: &str) -> Res<()> {
        let at = self.eval(&format!("(() => {{ const e = {el}; e.scrollIntoViewIfNeeded(); const r = e.getBoundingClientRect(); return [r.x + r.width / 2, r.y + r.height / 2]; }})()"))?;
        for (kind, button, n) in [("mouseMoved", "none", 0), ("mousePressed", "left", 1), ("mouseReleased", "left", 1)] {
            let down = (kind == "mousePressed") as u8;
            self.page("Input.dispatchMouseEvent", json!({"type": kind, "x": at[0], "y": at[1], "button": button, "buttons": down, "clickCount": n}))?;
        }
        Ok(())
    }

    /// Replaces the text of the first of these fields.
    pub fn fill(&mut self, css: &str, text: &str) -> Res<()> {
        if !self.check(&format!("(() => {{ const e = {}; if (!e) return false; e.focus(); e.select(); return true; }})()", first(css)))? {
            return trouble(format!("no field {} on the sign-in page", str_repr(css)));
        }
        self.page("Input.insertText", json!({"text": text})).map(drop)
    }
    /// Presses Enter in the focused field and waits for the page that follows.
    pub fn enter(&mut self) -> Res<()> {
        let before = self.loader.clone();
        let key = json!({"key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13, "nativeVirtualKeyCode": 13});
        for (kind, text) in [("keyDown", "\r"), ("keyUp", "")] {
            let mut k = key.clone();
            k["type"] = json!(kind);
            if !text.is_empty() {
                (k["text"], k["unmodifiedText"]) = (json!(text), json!(text));
            }
            self.page("Input.dispatchKeyEvent", k)?;
        }
        self.wait_loaded("Page.expect_navigation", |p| p.loader != before && p.loaded.contains(&p.loader))
    }
}

/// JavaScript for the first element matching any of these selectors, tried in order.
pub fn first(css: &str) -> String {
    format!("(() => {{ for (const s of {}.split(',')) {{ const e = document.querySelector(s.trim()); if (e) return e; }} return null; }})()", json!(css))
}
/// JavaScript: is this element (an expression) shown?
pub fn visible(el: &str) -> String {
    format!("(e => {{ if (!e || getComputedStyle(e).visibility !== 'visible') return false; const r = e.getBoundingClientRect(); return r.width > 0 && r.height > 0; }})({el})")
}

impl Drop for Page {
    /// Closes the browser the normal way, so that it saves its cookies.
    fn drop(&mut self) {
        let pid = self.child.id() as i32;
        let _ = self.send("", "Browser.close", json!({}));
        let end = Instant::now() + Duration::from_secs(30);
        while matches!(self.child.try_wait(), Ok(None)) {
            if Instant::now() > end {
                // SAFETY: kills the process group we started; the child has not been waited for.
                unsafe { libc::kill(-pid, libc::SIGKILL) };
                let _ = self.child.wait();
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        lock(&BROWSERS).retain(|p| *p != pid);
    }
}

fn pipe() -> Res<(OwnedFd, OwnedFd)> {
    let (r, w) = std::io::pipe()?;
    Ok((r.into(), w.into()))
}
