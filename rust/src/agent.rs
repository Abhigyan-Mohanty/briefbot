//! Client for the phone agent (device-bench/termux/agent/agent.py, port 8090 on the phone): `brief agent` and
//! `brief chat --context agent`. Settings: [agent] in tune.toml. See PHONE-AGENT.md.
use crate::common::*;
use crate::http::{self, NO_CONNECTION};
use crate::llm::key_from;
use crate::phone::ssh;
use crate::pyjson::{dumps, dumps_utf8, loads, py_str};
use crate::pytext::{head, splitlines};
use crate::tune::Tune;
use serde_json::{json, Value};

/// Problems with the phone agent: shown, but they don't end a chat.
pub const AGENT: &str = "AgentError";
fn trouble<T>(t: String) -> Res<T> {
    Err(Fail::Err(AGENT, t))
}

pub fn url(tune: &Tune) -> String {
    tune.s("agent", "url").trim_end_matches('/').into()
}

pub fn up(tune: &Tune) -> bool {
    http::request(&(url(tune) + "/health"), None, &[], 5, None).is_ok_and(|r| r.status == 200)
}

/// -> {"answer", "steps", "seconds"}. history: [{"role": "user"|"assistant", "content"}].
pub fn ask(tune: &Tune, query: &str, history: &[Value]) -> Res<Value> {
    // $PHONE_AGENT_KEY, else the output of [agent] key_cmd (default: ssh phone cat .agent-key)
    let key = key_from("PHONE_AGENT_KEY", &tune.s("agent", "key_cmd"), "[agent] key_cmd").or_else(|e| trouble(e.to_string()))?;
    let head = [("Content-Type", "application/json".into()), ("Authorization", format!("Bearer {key}"))];
    let r = match http::request(&(url(tune) + "/v1/agent"), Some(&dumps(&json!({"query": query, "history": history}))), &head, 1800, None) {
        Err(Fail::Err(NO_CONNECTION, why)) => {
            let u = url(tune);
            let why = why.trim_start_matches("<urlopen error ").trim_end_matches('>');
            return trouble(format!(
                "phone agent at {u} not reachable ({why}). Is the phone on the network? Check: curl {u}/health; restart: ssh {} sh .termux/boot/10-llm",
                tune.s("agent", "ssh_host")
            ));
        }
        r => r?,
    };
    let (status, reason, text) = (r.status, r.reason.clone(), r.text()?);
    if status != 200 {
        let msg = loads(&text).ok().and_then(|v| v["error"]["message"].as_str().map(String::from)).filter(|m| !m.is_empty());
        return trouble(format!("phone agent {status}: {}", msg.unwrap_or(reason)));
    }
    Ok(loads(&text)?)
}

pub fn steps_text(d: &Value) -> Vec<String> {
    d["steps"].as_array().into_iter().flatten().map(|s| format!("→ {}({})", py_str(&s["tool"]), dumps_utf8(&s["args"]))).collect()
}

/// Runs a command on the phone over ssh. Returns its output.
fn on_phone(tune: &Tune, cmd: &str) -> Res<String> {
    let host = tune.s("agent", "ssh_host");
    let r = ssh(&host, cmd, 60)?;
    if !r.ok {
        return trouble(format!("ssh {host}: {}", r.why()));
    }
    Ok(r.out.trim_end().into())
}
/// ~/agent/agent.py on the phone: key management.
pub fn remote(tune: &Tune, args: &[&str]) -> Res<String> {
    on_phone(tune, &format!("python agent/agent.py {}", args.iter().map(|a| sh_quote(a)).collect::<Vec<_>>().join(" ")))
}

/// Print the phone agent's status, audit log or keys (`brief agent --status/--log/--keys`, /status /log /keys in chat).
pub fn info(tune: &Tune, what: &str, n: i64) -> Res<()> {
    let keys = || remote(tune, &["list-keys"]).map(|k| if k.is_empty() { "(no keys)".into() } else { k });
    match what {
        "status" => {
            println!("Phone agent:  {}  {}", url(tune), if up(tune) { "up" } else { "NOT reachable" });
            println!("{}", keys()?);
        }
        "log" => {
            for line in splitlines(&on_phone(tune, &format!("tail -n {n} agent/agent.log"))?) {
                println!("{}", log_line(line).unwrap_or_else(|| line.into()));
            }
        }
        _ => println!("{}", keys()?),
    }
    Ok(())
}

fn log_line(line: &str) -> Option<String> {
    let e = loads(line).ok()?;
    let f = |k: &str| e.get(k).map(py_str);
    let ts: String = f("ts")?.chars().skip(5).take(11).collect();
    let tools: Vec<String> = e.get("tools")?.as_array()?.iter().map(py_str).collect();
    let tools = if tools.is_empty() { "-".into() } else { tools.join(",") };
    Some(format!("{}  {:<12} {:>6}s  {tools:<28} {}", ts.replace('T', " "), f("who")?, f("seconds")?, head(&f("query")?, 70)))
}
