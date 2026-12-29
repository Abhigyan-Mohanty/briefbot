//! tune.toml: load, apply a profile and --set overrides, and turn it into a llama-server command line.
use crate::common::*;
use crate::phone;
use crate::pyjson::{self, dumps, dumps_sorted, dumps_utf8, py_str, str_repr, truthy};
use crate::pytext::strip;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::LazyLock;

/// Used when tune.toml is missing a value, so an old or trimmed file still works. The order matters: it
/// decides the order of `brief config show`.
static DEFAULTS: LazyLock<Value> = LazyLock::new(|| serde_json::from_str(include_str!("defaults.json")).expect("defaults.json"));

pub fn merge(base: &Value, over: &Value) -> Value {
    match (base, over) {
        (Value::Object(b), Value::Object(o)) => {
            let mut out = b.clone();
            for (k, v) in o {
                let new = out.get(k).map(|old| merge(old, v)).unwrap_or_else(|| v.clone());
                out.insert(k.clone(), new);
            }
            Value::Object(out)
        }
        _ => over.clone(),
    }
}

fn parse_value(text: &str) -> Value {
    // bare words are strings: --set model.path=models/x.gguf
    toml::from_str::<Obj>(&format!("v = {text}")).ok().and_then(|mut t| t.shift_remove("v")).unwrap_or_else(|| text.into())
}

fn overrides(sets: &[String]) -> Res<Value> {
    let mut out = Obj::new();
    for item in sets {
        let Some((k, v)) = item.split_once('=') else { return quit(format!("--set needs key=value, got {}", str_repr(item))) };
        let dotted = strip(k);
        let mut node = &mut out;
        let mut keys: Vec<&str> = dotted.split('.').collect();
        let last = keys.pop().unwrap_or("");
        for k in keys {
            node = match node.entry(k).or_insert_with(|| json!({})) {
                Value::Object(m) => m,
                _ => return quit(format!("--set {dotted}: {k} is not a section")),
            };
        }
        node.insert(last.into(), parse_value(strip(v)));
    }
    Ok(Value::Object(out))
}

/// The resolved config. `profile` and `sets` record how it was made (for runs.jsonl).
#[derive(Clone)]
pub struct Tune {
    pub v: Value,
    pub profile: String,
    pub sets: Vec<String>,
}

pub fn load(profile: Option<&str>, sets: &[String]) -> Res<Tune> {
    let mut t = merge(&DEFAULTS, &Value::Object(load_toml(&TUNE)?));
    let over = overrides(sets)?;
    let name = profile.map(String::from).unwrap_or_else(|| py_str(over["runtime"].get("profile").unwrap_or(&t["runtime"]["profile"])));
    if !name.is_empty() {
        let profiles = t["profiles"].as_object().cloned().unwrap_or_default();
        let Some(p) = profiles.get(&name) else {
            let names: Vec<&str> = profiles.keys().map(|k| k.as_str()).collect();
            let names = if names.is_empty() { "none".into() } else { names.join(", ") };
            return quit(format!("No profile {} in {}. Profiles: {names}", str_repr(&name), TUNE.display()));
        };
        t = merge(&t, p);
    }
    let t = Tune { v: merge(&t, &over), profile: name, sets: sets.into() };
    if !["local", "phone", "remote"].contains(&t.backend().as_str()) {
        return quit(format!("[server] backend must be \"local\", \"phone\" or \"remote\", not {}", str_repr(&t.backend())));
    }
    if t.is_remote() && !t.on("remote", "url") {
        return quit("[server] backend = \"remote\" needs [remote] url in tune.toml");
    }
    Ok(t)
}

impl Tune {
    pub fn get(&self, section: &str, key: &str) -> &Value {
        &self.v[section][key]
    }
    /// A value as text.
    pub fn s(&self, section: &str, key: &str) -> String {
        match self.get(section, key) {
            Value::Null => String::new(),
            v => py_str(v),
        }
    }
    pub fn i(&self, section: &str, key: &str) -> i64 {
        let v = self.get(section, key);
        v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)).unwrap_or(0)
    }
    /// Is the value set to something (not false, 0 or "")?
    pub fn on(&self, section: &str, key: &str) -> bool {
        truthy(self.get(section, key))
    }
    pub fn stage(&self, name: &str) -> &Value {
        &self.v["stage"][name]
    }
    fn stage_text(&self, stage: &str, key: &str) -> String {
        self.stage(stage)[key].as_str().unwrap_or("").into()
    }

    pub fn backend(&self) -> String {
        self.s("server", "backend")
    }
    pub fn is_remote(&self) -> bool {
        self.backend() == "remote"
    }
    pub fn is_phone(&self) -> bool {
        self.backend() == "phone"
    }

    /// Per-request fields: [sampling], then [stage.X].sampling. Empty lists mean 'server default'.
    pub fn sampling(&self, stage: &str) -> Obj {
        let mut all = match self.stage(stage).get("sampling") {
            Some(own) => merge(&self.v["sampling"], own),
            None => self.v["sampling"].clone(),
        };
        let mut all = std::mem::take(all.as_object_mut().unwrap_or(&mut Obj::new()));
        all.retain(|_, v| *v != json!([]) && *v != json!({}) && *v != json!(""));
        all
    }
    pub fn text(&self, stage: &str, key: &str) -> Res<String> {
        Ok(strip(&read_text(&rel(&self.stage_text(stage, key)))?).into())
    }
    pub fn schema(&self, stage: &str) -> Res<Value> {
        Ok(pyjson::loads(&read_text(&rel(&self.stage_text(stage, "schema")))?)?)
    }
    /// GBNF text for the stage's output, or None to fall back to its JSON schema.
    pub fn grammar(&self, stage: &str, key: &str) -> Res<Option<String>> {
        let p = self.stage_text(stage, key);
        if p.is_empty() {
            return Ok(None);
        }
        read_text(&rel(&p)).map(Some)
    }

    pub fn url(&self) -> String {
        if self.is_remote() {
            return self.s("remote", "url").trim_end_matches('/').into();
        }
        format!("http://{}:{}", self.s("server", "host"), self.s("server", "port"))
    }
    pub fn model_path(&self) -> PathBuf {
        rel(&self.s("model", "path"))
    }
    pub fn model_name(&self) -> String {
        name_of(&self.model_path())
    }
    pub fn launch_hash(&self) -> String {
        sha(&[&dumps(&json!(self.server_argv()))])
    }
    pub fn hash(&self) -> String {
        let mut v = self.v.clone();
        if let Some(m) = v.as_object_mut() {
            m.shift_remove("profiles");
        }
        sha(&[&dumps_sorted(&v)])
    }

    /// The llama-server command line. With [server] backend = "phone" it is the `adb shell` command that runs
    /// llama-server on the phone, with the phone's paths (phone.rs copies the files there). With "remote" brief
    /// starts nothing (the server runs on its own, e.g. the phone's ~/bin/start-llm): the list only names what
    /// brief expects there, so caches made against one server/model aren't used with another.
    pub fn server_argv(&self) -> Vec<String> {
        let sv = |k: &str| self.s("server", k);
        let model = self.model_path();
        let alias = self.s("model", "alias");
        if self.is_remote() {
            return ["remote", &self.url(), "-m", &name_of(&model), "--alias", &alias, "-c", &sv("ctx")].map(String::from).into();
        }
        let show = |p: PathBuf| p.to_string_lossy().into_owned();
        let template = self.on("model", "chat_template").then(|| rel(&self.s("model", "chat_template")));
        let (exe, model, host, port, slots, template) = if self.is_phone() {
            let there = |sub: &str, p: &PathBuf| phone::remote(self, &[sub, &name_of(p)]);
            let t = template.as_ref().map(|p| there("templates", p));
            ("./llama-server".into(), there("models", &model), "127.0.0.1".into(), self.s("phone", "port"), phone::remote(self, &["slots"]), t)
        } else {
            (show(rel(&sv("bin"))), show(model), sv("host"), sv("port"), show(SLOTS.clone()), template.map(show))
        };
        let mut a: Vec<String> = vec![exe, "-m".into(), model, "--alias".into(), alias, "--host".into(), host, "--port".into(), port, "--no-webui".into()];
        let mut add = |k: &str, v: String| a.extend([k.into(), v]);
        for (flag, key) in [
            ("-c", "ctx"), ("-np", "parallel"), ("-t", "threads"), ("-tb", "threads_batch"), ("-b", "batch"), ("-ub", "ubatch"), ("-fa", "flash_attn"),
            ("-ctk", "cache_type_k"), ("-ctv", "cache_type_v"), ("--prio", "prio"), ("--poll", "poll"), ("--cache-ram", "cache_ram"), ("--reasoning", "reasoning"),
        ] {
            add(flag, sv(key));
        }
        add("--slot-save-path", slots);
        let on = |k: &str| self.on("server", k);
        if on("device") {
            add("-dev", sv("device"));
        }
        if self.i("server", "gpu_layers") >= 0 {
            add("-ngl", sv("gpu_layers"));
        }
        if on("mlock") {
            a.push("--mlock".into());
        }
        if !on("mmap") {
            a.push("--no-mmap".into());
        }
        let mut add = |k: &str, v: String| a.extend([k.into(), v]);
        if on("numa") {
            add("--numa", sv("numa"));
        }
        if on("cpu_mask") {
            add("-C", sv("cpu_mask"));
        }
        if self.i("server", "ctx_checkpoints") >= 0 {
            add("--ctx-checkpoints", sv("ctx_checkpoints"));
        }
        if on("metrics") {
            a.push("--metrics".into());
        }
        if let Some(t) = template {
            a.extend(["--chat-template-file".into(), t]);
        }
        a.extend(self.get("server", "extra_args").as_array().into_iter().flatten().map(py_str));
        if self.is_phone() {
            return phone::wrap_argv(self, &a);
        }
        a
    }

    /// `brief config show`
    pub fn show(&self) -> String {
        let with = |on: bool, t: String| if on { t } else { String::new() };
        let mut lines = vec![format!(
            "# resolved from {}{}{}   (config hash {})",
            TUNE.display(),
            with(!self.profile.is_empty(), format!(" + profile {}", str_repr(&self.profile))),
            with(!self.sets.is_empty(), format!(" + {} --set", self.sets.len())),
            self.hash()
        )];
        fn dump(lines: &mut Vec<String>, prefix: &str, node: &Obj) {
            let scalars: Vec<_> = node.iter().filter(|(_, v)| !v.is_object()).collect();
            if !scalars.is_empty() || prefix.is_empty() {
                lines.push(if prefix.is_empty() { String::new() } else { format!("\n[{prefix}]") });
                lines.extend(scalars.iter().map(|(k, v)| format!("{k} = {}", dumps_utf8(v))));
            }
            for (k, v) in node {
                if let (Value::Object(m), true) = (v, k != "profiles") {
                    dump(lines, &if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") }, m);
                }
            }
        }
        dump(&mut lines, "", self.v.as_object().unwrap());
        let names: Vec<&str> = self.v["profiles"].as_object().into_iter().flatten().map(|p| p.0.as_str()).collect();
        lines.extend([String::new(), format!("# profiles: {}", if names.is_empty() { "none".into() } else { names.join(", ") }), String::new()]);
        if self.is_remote() {
            lines.push(format!("# llama-server: remote, at {} (not started by brief; expects model {}, ctx {})", self.url(), self.model_name(), self.s("server", "ctx")));
        } else {
            let argv: Vec<String> = self.server_argv().iter().map(|a| sh_quote(a)).collect();
            lines.extend(["# llama-server command line:".into(), argv.join(" \\\n  ")]);
        }
        lines.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_values() {
        let o = overrides(&["a.b=3".into(), "a.c = x/y ".into(), "z=[1, 2.0]".into(), "a.d=\"q\"".into()]).unwrap();
        assert_eq!(o, json!({"a": {"b": 3, "c": "x/y", "d": "q"}, "z": [1, 2.0]}));
        assert_eq!(overrides(&["a".into()]).unwrap_err().to_string(), "--set needs key=value, got 'a'");
        assert_eq!(overrides(&["a=1".into(), "a.b=2".into()]).unwrap_err().to_string(), "--set a.b: a is not a section");
        assert_eq!(merge(&json!({"a": {"x": 1}, "b": 2}), &json!({"c": 1, "a": {"y": 2}})), json!({"a": {"x": 1, "y": 2}, "b": 2, "c": 1}));
    }
}
