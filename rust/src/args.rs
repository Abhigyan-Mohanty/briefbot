//! A small command-line parser that follows Python's argparse: same option forms (`--opt=v`, unique
//! prefixes, `-h`), same help text (captured from the Python version) and the same "usage + error" exit 2.
#![allow(dead_code)]
use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Flag,
    Value,
    Append,
    /// The value may be left out; then this one is used.
    Optional(&'static str),
}

pub struct Opt {
    pub long: &'static str,
    pub short: Option<char>,
    pub kind: Kind,
    pub choices: &'static [&'static str],
    pub int: bool,
}

pub const fn opt(long: &'static str, kind: Kind) -> Opt {
    Opt { long, short: None, kind, choices: &[], int: false }
}

pub const fn choice(long: &'static str, choices: &'static [&'static str]) -> Opt {
    Opt { long, short: None, kind: Kind::Value, choices, int: false }
}

pub const fn int(long: &'static str, kind: Kind) -> Opt {
    Opt { long, short: None, kind, choices: &[], int: true }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Pos {
    None,
    One(&'static str),
    Optional(&'static str, &'static [&'static str]),
    Any(&'static str),
    Some(&'static str),
    /// Everything from the first positional on, options included.
    Rest(&'static str),
}

pub struct Cmd {
    pub name: &'static str,
    pub help: &'static str,
    pub opts: &'static [Opt],
    pub pos: Pos,
    /// Pairs of options that exclude each other.
    pub exclusive: &'static [&'static str],
}

#[derive(Default, Debug)]
pub struct Parsed {
    pub values: HashMap<&'static str, Vec<String>>,
    pub pos: Vec<String>,
}

impl Parsed {
    pub fn has(&self, k: &str) -> bool {
        self.values.contains_key(k)
    }
    pub fn get(&self, k: &str) -> Option<&str> {
        self.values.get(k).and_then(|v| v.last()).map(|s| s.as_str())
    }
    pub fn all(&self, k: &str) -> Vec<String> {
        self.values.get(k).cloned().unwrap_or_default()
    }
}

/// `Err((message, exit code))`: exit code 0 means "print this help".
pub type Outcome = Result<Parsed, (String, i32)>;

pub fn usage_of(help: &str) -> &str {
    help.split("\n\n").next().unwrap_or("")
}

fn quoted(cs: &[&str]) -> String {
    cs.iter().map(|c| format!("'{c}'")).collect::<Vec<_>>().join(", ")
}

pub fn parse(prog: &str, cmd: &Cmd, args: &[String]) -> Outcome {
    let fail = |m: String| (format!("{}\n{prog} {}: error: {m}", usage_of(cmd.help), cmd.name), 2);
    let mut p = Parsed::default();
    let mut i = 0;
    let is_opt = |a: &str| a.starts_with('-') && a.len() > 1 && !a[1..].chars().all(|c| c.is_ascii_digit() || c == '.') && !a.contains(' ');
    let mut only_pos = false;
    while i < args.len() {
        let a = &args[i];
        i += 1;
        if !only_pos && a == "--" {
            only_pos = true;
            if let Pos::Rest(_) = cmd.pos {
                p.pos.extend(args[i..].iter().cloned());
                break;
            }
            continue;
        }
        if only_pos || !is_opt(a) {
            p.pos.push(a.clone());
            if let Pos::Rest(_) = cmd.pos {
                p.pos.extend(args[i..].iter().cloned());
                break;
            }
            continue;
        }
        let (name, mut inline) = match a.split_once('=') {
            Some((n, v)) if a.starts_with("--") => (n, Some(v.to_string())),
            _ => (a.as_str(), None),
        };
        if name == "-h" || (name.len() > 2 && "--help".starts_with(name) && !cmd.opts.iter().any(|o| o.long.starts_with(name))) {
            return Err((cmd.help.to_string(), 0));
        }
        let found: Vec<&Opt> = if let Some(l) = name.strip_prefix("--") {
            match cmd.opts.iter().find(|o| &o.long[2..] == l) {
                Some(o) => vec![o],
                None => cmd.opts.iter().filter(|o| o.long.starts_with(name)).collect(),
            }
        } else {
            let c = name[1..].chars().next().unwrap();
            let f: Vec<&Opt> = cmd.opts.iter().filter(|o| o.short == Some(c)).collect();
            if !f.is_empty() && name.len() > 1 + c.len_utf8() {
                inline = Some(name[1 + c.len_utf8()..].to_string());
            }
            f
        };
        let o = match found.as_slice() {
            [o] => *o,
            [] => return Err((format!("{}\n{prog}: error: unrecognized arguments: {a}", usage_of(cmd.help)), 2)),
            many => return Err(fail(format!("ambiguous option: {name} could match {}", many.iter().map(|o| o.long).collect::<Vec<_>>().join(", ")))),
        };
        let shown = match o.short {
            Some(c) => format!("-{c}/{}", o.long),
            None => o.long.to_string(),
        };
        let v = match o.kind {
            Kind::Flag => {
                if let Some(v) = inline {
                    return Err(fail(format!("argument {shown}: ignored explicit argument '{v}'")));
                }
                String::new()
            }
            Kind::Value | Kind::Append | Kind::Optional(_) => match inline {
                Some(v) => v,
                None if i < args.len() && args[i] != "--" && !is_opt(&args[i]) => {
                    i += 1;
                    args[i - 1].clone()
                }
                None => match o.kind {
                    Kind::Optional(d) => d.to_string(),
                    _ => return Err(fail(format!("argument {shown}: expected one argument"))),
                },
            },
        };
        if o.int && v.trim().parse::<i64>().is_err() {
            return Err(fail(format!("argument {shown}: invalid int value: '{v}'")));
        }
        if !o.choices.is_empty() && !o.choices.contains(&v.as_str()) {
            return Err(fail(format!("argument {shown}: invalid choice: '{v}' (choose from {})", quoted(o.choices))));
        }
        if cmd.exclusive.contains(&o.long) {
            if let Some(other) = cmd.exclusive.iter().find(|x| **x != o.long && p.has(x)) {
                return Err(fail(format!("argument {shown}: not allowed with argument {other}")));
            }
        }
        let e = p.values.entry(o.long).or_default();
        if o.kind != Kind::Append {
            e.clear();
        }
        e.push(v);
    }
    let missing = |n: &str| Err(fail(format!("the following arguments are required: {n}")));
    let (max, none) = match cmd.pos {
        Pos::None => (0, None),
        Pos::One(n) => (1, Some(n)),
        Pos::Some(n) => (usize::MAX, Some(n)),
        Pos::Optional(..) => (1, None),
        _ => (usize::MAX, None),
    };
    if let (Some(n), true) = (none, p.pos.is_empty()) {
        return missing(n);
    }
    if p.pos.len() > max {
        return Err((format!("{}\n{prog}: error: unrecognized arguments: {}", usage_of(cmd.help), p.pos[max..].join(" ")), 2));
    }
    if let (Pos::Optional(n, cs), Some(v)) = (cmd.pos, p.pos.first()) {
        if !cs.is_empty() && !cs.contains(&v.as_str()) {
            return Err(fail(format!("argument {n}: invalid choice: '{v}' (choose from {})", quoted(cs))));
        }
    }
    Ok(p)
}

/// Pick the sub-command. `None` when there are no arguments at all.
pub fn dispatch<'a>(prog: &str, help: &str, metavar: &str, cmds: &'a [Cmd], args: &[String]) -> Result<Option<(&'a Cmd, Parsed)>, (String, i32)> {
    let Some(first) = args.first() else { return Ok(None) };
    if first == "-h" || (first.len() > 2 && "--help".starts_with(first.as_str())) {
        return Err((help.to_string(), 0));
    }
    if first.starts_with('-') {
        return Err((format!("{}\n{prog}: error: unrecognized arguments: {first}", usage_of(help)), 2));
    }
    match cmds.iter().find(|c| c.name == first) {
        Some(c) => parse(prog, c, &args[1..]).map(|p| Some((c, p))),
        None => {
            let names: Vec<&str> = cmds.iter().map(|c| c.name).collect();
            Err((format!("{}\n{prog}: error: argument {metavar}: invalid choice: '{first}' (choose from {})", usage_of(help), quoted(&names)), 2))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static CMD: Cmd = Cmd {
        name: "x",
        help: "usage: p x\n\nbody\n",
        opts: &[opt("--set", Kind::Append), opt("--fix", Kind::Flag), opt("--flat", Kind::Flag), int("--log", Kind::Optional("20")), choice("--stats", &["a", "b"])],
        pos: Pos::Any("q"),
        exclusive: &["--fix", "--flat"],
    };

    fn run(a: &[&str]) -> Outcome {
        parse("p", &CMD, &a.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn forms() {
        let p = run(&["hi", "--set", "a=1", "--se=b=2", "--log", "-5", "--fi", "--", "--flat"]).unwrap();
        assert_eq!(p.all("--set"), ["a=1", "b=2"]);
        assert_eq!(p.get("--log"), Some("-5"));
        assert!(p.has("--fix") && !p.has("--flat"));
        assert_eq!(p.pos, ["hi", "--flat"]);
        assert_eq!(run(&["--log"]).unwrap().get("--log"), Some("20"));
    }

    #[test]
    fn errors() {
        for (a, m) in [
            (&["--f"][..], "ambiguous"),
            (&["--fix", "--flat"], "not allowed with"),
            (&["--stats", "c"], "invalid choice: 'c' (choose from 'a', 'b')"),
            (&["--log", "x"], "invalid int"),
            (&["--set"], "expected one argument"),
            (&["--nope"], "unrecognized"),
        ] {
            let (msg, code) = run(a).unwrap_err();
            assert!(code == 2 && msg.contains(m), "{msg}");
        }
        assert_eq!(run(&["-h"]).unwrap_err(), ("usage: p x\n\nbody\n".to_string(), 0));
    }
}
