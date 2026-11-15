use std::collections::{BTreeMap, HashSet};
use std::fmt;

use std::time::{Duration, Instant};

use mlua::{HookTriggers, Lua, LuaOptions, MultiValue, StdLib, Table, UserData, Value, VmState};

const MEMORY_LIMIT: usize = 64 * 1024 * 1024;

/// Lua instructions between checks of the hook. Small enough to stop a loop within moments.
pub(crate) const HOOK_EVERY: u32 = 10_000;

/// How long a job file may take to load before it is rejected.
const LOAD_DEADLINE: Duration = Duration::from_secs(2);

/// Marker returned by `required()`: a param with no default.
struct Required;
impl UserData for Required {}

/// One part of a command argument: literal text or a `{{param}}` reference.
#[derive(Debug, PartialEq)]
pub enum Piece {
    Text(String),
    Param(String),
}

pub enum Run {
    Command(Vec<Vec<Piece>>),
    Function,
}

pub struct Step {
    pub name: String,
    pub run: Run,
}

pub struct Job {
    /// `None` means the param is `required()`.
    pub params: BTreeMap<String, Option<String>>,
    pub steps: Vec<Step>,
    pub has_always: bool,
}

fn show(arg: &[Piece]) -> String {
    arg.iter()
        .map(|p| match p {
            Piece::Text(t) => t.clone(),
            Piece::Param(name) => format!("{{{{{name}}}}}"),
        })
        .collect()
}

/// Splits an argument into text and `{{param}}` pieces. There is no escape syntax:
/// a literal `{{` needs a function step.
fn parse_arg(
    arg: &str,
    declared: Option<&HashSet<String>>,
    report: &mut dyn FnMut(String),
) -> Vec<Piece> {
    let mut pieces = Vec::new();
    let mut rest = arg;
    while let Some(start) = rest.find("{{") {
        let Some(len) = rest[start + 2..].find("}}") else {
            report("`{{` is never closed".into());
            break;
        };
        if start > 0 {
            pieces.push(Piece::Text(rest[..start].into()));
        }
        let name = &rest[start + 2..start + 2 + len];
        if declared.is_some_and(|d| !d.contains(name)) {
            report(format!("unknown param `{name}`"));
        }
        pieces.push(Piece::Param(name.into()));
        rest = &rest[start + 2 + len + 2..];
    }
    if !rest.is_empty() {
        pieces.push(Piece::Text(rest.into()));
    }
    pieces
}

/// Substitutes params inside one argument. The result is always a single argument, so
/// spaces and `;` in a value are harmless, but a value can still start with `-`.
/// `None` if a referenced param has no value.
pub fn fill(arg: &[Piece], params: &BTreeMap<String, String>) -> Option<String> {
    arg.iter()
        .map(|p| match p {
            Piece::Text(t) => Some(t.as_str()),
            Piece::Param(name) => params.get(name).map(String::as_str),
        })
        .collect()
}

impl fmt::Display for Job {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        if !self.params.is_empty() {
            writeln!(f, "params:")?;
            for (name, default) in &self.params {
                match default {
                    Some(v) => writeln!(f, "  {name} = {v:?}")?,
                    None => writeln!(f, "  {name} = (required)")?,
                }
            }
        }
        writeln!(f, "steps:")?;
        for (i, step) in self.steps.iter().enumerate() {
            match &step.run {
                Run::Command(argv) => {
                    let args: Vec<String> = argv.iter().map(|arg| show(arg)).collect();
                    writeln!(f, "  {}. {}: {}", i + 1, step.name, args.join(" "))?
                }
                Run::Function => writeln!(f, "  {}. {}: (function)", i + 1, step.name)?,
            }
        }
        if self.has_always {
            writeln!(f, "always: yes")?;
        }
        Ok(())
    }
}

/// A fresh Lua state: the safe base functions, `string`, `table`, `math` and `os.time/date/getenv`,
/// plus `cmd`, `log` and `notify` as stubs that refuse to run while the file loads.
pub(crate) fn sandbox() -> mlua::Result<Lua> {
    let lua = Lua::new_with(
        StdLib::STRING | StdLib::TABLE | StdLib::MATH | StdLib::OS,
        LuaOptions::default(),
    )?;
    lua.set_memory_limit(MEMORY_LIMIT)?;

    let globals = lua.globals();
    for name in [
        "load",
        "loadfile",
        "dofile",
        "require",
        "print",
        "collectgarbage",
    ] {
        globals.set(name, Value::Nil)?;
    }
    let string: Table = globals.get("string")?;
    string.set("dump", Value::Nil)?;
    let os: Table = globals.get("os")?;
    let safe_os = lua.create_table()?;
    for name in ["time", "date", "getenv"] {
        safe_os.set(name, os.get::<Value>(name)?)?;
    }
    globals.set("os", safe_os)?;
    globals.set("required", lua.create_function(|_, ()| Ok(Required))?)?;
    // Only usable inside a step: the runner replaces these with the real versions.
    for name in ["cmd", "log", "notify"] {
        let stub = lua.create_function(move |_, _: MultiValue| -> mlua::Result<()> {
            Err(mlua::Error::RuntimeError(format!(
                "`{name}` is only usable inside a step"
            )))
        })?;
        globals.set(name, stub)?;
    }
    Ok(lua)
}

const KEYS: [&str; 3] = ["params", "steps", "always"];
const BAD_RUN: &str = "run must be a function or a non-empty list of strings";

/// Lua error text without the traceback mlua appends to runtime errors.
pub(crate) fn lua_err(e: mlua::Error) -> String {
    let text = e.to_string();
    if matches!(e, mlua::Error::MemoryError(_)) {
        return format!("Lua ran out of memory (limit {} MB)", MEMORY_LIMIT >> 20);
    }
    text.split("\nstack traceback:")
        .next()
        .unwrap_or(&text)
        .to_string()
}

/// Makes a file that loops while it loads fail after `LOAD_DEADLINE`.
pub(crate) fn guard_load(lua: &Lua) -> mlua::Result<()> {
    let deadline = Instant::now() + LOAD_DEADLINE;
    lua.set_hook(
        HookTriggers {
            every_nth_instruction: Some(HOOK_EVERY),
            ..HookTriggers::new()
        },
        move |_, _| {
            if Instant::now() < deadline {
                return Ok(VmState::Continue);
            }
            Err(mlua::Error::RuntimeError(
                "the file took too long to load (over 2 seconds)".into(),
            ))
        },
    )
}

fn key_str(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.to_string_lossy()),
        _ => None,
    }
}

/// A proper list has the keys 1..n and nothing else.
fn is_list(t: &Table) -> bool {
    t.pairs::<Value, Value>().flatten().count() == t.raw_len()
}

fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cur = row[j + 1];
            row[j + 1] = (prev + usize::from(ca != *cb)).min(row[j] + 1).min(cur + 1);
            prev = cur;
        }
    }
    row[b.len()]
}

fn unknown_key(name: &str) -> String {
    match KEYS
        .iter()
        .min_by_key(|k| distance(k, name))
        .filter(|k| distance(k, name) <= 2)
    {
        Some(hint) => format!("unknown key `{name}`, did you mean `{hint}`?"),
        None => format!("unknown key `{name}`"),
    }
}

fn validate_step(
    n: usize,
    value: Value,
    declared: Option<&HashSet<String>>,
    seen: &mut HashSet<String>,
    job: &mut Job,
    errors: &mut Vec<String>,
) {
    let Value::Table(step) = value else {
        errors.push(format!("steps[{n}]: must be a table"));
        return;
    };
    let name = match step.get::<Value>("name") {
        Ok(Value::String(s)) if !s.as_bytes().is_empty() => Some(s.to_string_lossy()),
        _ => None,
    };
    let label = name
        .as_ref()
        .map_or(format!("steps[{n}]"), |s| format!("steps[{n}] ({s})"));
    match &name {
        None => errors.push(format!("{label}: name must be a string")),
        Some(name) if !seen.insert(name.clone()) => {
            errors.push(format!("{label}: duplicate step name"))
        }
        _ => {}
    }
    let before = errors.len();
    let run = match step.get::<Value>("run") {
        Ok(Value::Function(_)) => Some(Run::Function),
        Ok(Value::Table(argv)) if is_list(&argv) && argv.raw_len() > 0 => {
            let args: Vec<String> = argv
                .sequence_values::<Value>()
                .flatten()
                .filter_map(|v| key_str(&v))
                .collect();
            (args.len() == argv.raw_len()).then(|| {
                let mut report = |msg: String| errors.push(format!("{label}: {msg}"));
                Run::Command(
                    args.iter()
                        .map(|a| parse_arg(a, declared, &mut report))
                        .collect(),
                )
            })
        }
        _ => None,
    };
    if run.is_none() && errors.len() == before {
        errors.push(format!("{label}: {BAD_RUN}"));
    }
    if let (Some(name), Some(run)) = (name, run) {
        job.steps.push(Step { name, run });
    }
}

/// Collects every problem instead of stopping at the first.
fn validate(root: &Table, errors: &mut Vec<String>) -> Job {
    let mut job = Job {
        params: BTreeMap::new(),
        steps: Vec::new(),
        has_always: false,
    };

    // Lua iterates tables in hash order; sort so the same file always gives the same output.
    let mut keys: Vec<_> = root
        .pairs::<Value, Value>()
        .flatten()
        .map(|(k, _)| key_str(&k))
        .collect();
    keys.sort();
    for key in keys {
        match key {
            Some(k) if KEYS.contains(&k.as_str()) => {}
            Some(k) => errors.push(unknown_key(&k)),
            None => errors.push("unexpected key that is not a string".into()),
        }
    }

    let mut declared = HashSet::new();
    // With a malformed params table every placeholder would look unknown, so skip that check.
    let mut params_ok = true;
    match root.get::<Value>("params") {
        Ok(Value::Nil) => {}
        Ok(Value::Table(table)) => {
            let mut entries: Vec<_> = table
                .pairs::<Value, Value>()
                .flatten()
                .map(|(k, v)| (key_str(&k), v))
                .collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            for (key, value) in entries {
                let Some(name) = key else {
                    errors.push("params: names must be strings".into());
                    continue;
                };
                declared.insert(name.clone());
                match value {
                    Value::String(s) => job.params.insert(name, Some(s.to_string_lossy())),
                    Value::UserData(u) if u.is::<Required>() => job.params.insert(name, None),
                    _ => {
                        errors.push(format!("params.{name}: must be a string or required()"));
                        continue;
                    }
                };
            }
        }
        _ => {
            errors.push("params: must be a table".into());
            params_ok = false;
        }
    }

    match root.get::<Value>("steps") {
        Ok(Value::Table(steps)) if is_list(&steps) => {
            let mut seen = HashSet::new();
            for (i, step) in steps.sequence_values::<Value>().flatten().enumerate() {
                validate_step(
                    i + 1,
                    step,
                    params_ok.then_some(&declared),
                    &mut seen,
                    &mut job,
                    errors,
                );
            }
        }
        Ok(Value::Table(_)) => {
            errors.push("steps: must be a list with no gaps or named keys".into())
        }
        Ok(Value::Nil) => errors.push("missing required key `steps`".into()),
        _ => errors.push("steps: must be a list".into()),
    }

    match root.get::<Value>("always") {
        Ok(Value::Nil) => {}
        Ok(Value::Function(_)) => job.has_always = true,
        _ => errors.push("always: must be a function".into()),
    }
    job
}

pub fn load(path: &str, source: &str) -> Result<Job, Vec<String>> {
    let lua = sandbox().map_err(|e| vec![lua_err(e)])?;
    guard_load(&lua).map_err(|e| vec![lua_err(e)])?;
    let value: Value = lua
        .load(source)
        .set_name(format!("@{path}"))
        .eval()
        .map_err(|e| vec![lua_err(e)])?;
    let Value::Table(root) = value else {
        return Err(vec![format!("{path}: job file must return a table")]);
    };

    let mut errors = Vec::new();
    let job = validate(&root, &mut errors);
    if errors.is_empty() {
        Ok(job)
    } else {
        Err(errors.into_iter().map(|e| format!("{path}: {e}")).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pieces(arg: &str, names: &[&str]) -> Vec<Piece> {
        let declared = names.iter().map(|n| n.to_string()).collect();
        parse_arg(arg, Some(&declared), &mut |msg| panic!("{msg}"))
    }

    #[test]
    fn a_filled_argument_stays_one_argument_whatever_the_value_holds() {
        let params = BTreeMap::from([("msg".to_string(), "a b; rm -rf / {{msg}}".to_string())]);
        assert_eq!(
            fill(&pieces("-m={{msg}}!", &["msg"]), &params).unwrap(),
            "-m=a b; rm -rf / {{msg}}!"
        );
    }

    #[test]
    fn filling_without_a_value_for_a_param_gives_nothing() {
        assert_eq!(fill(&pieces("{{x}}", &["x"]), &BTreeMap::new()), None);
    }

    #[test]
    fn a_stray_closer_is_plain_text_and_an_empty_name_is_unknown() {
        assert_eq!(pieces("a}}b", &[]), [Piece::Text("a}}b".into())]);
        let mut errors = Vec::new();
        parse_arg("{{}}", Some(&HashSet::new()), &mut |m| errors.push(m));
        assert_eq!(errors, ["unknown param ``"]);
    }

    #[test]
    fn text_before_an_unterminated_opener_is_kept() {
        let mut errors = Vec::new();
        let got = parse_arg("{{a}} {{b", Some(&["a".to_string()].into()), &mut |m| {
            errors.push(m)
        });
        assert_eq!(errors, ["`{{` is never closed"]);
        assert_eq!(got, [Piece::Param("a".into()), Piece::Text(" {{b".into())]);
    }

    #[test]
    fn arguments_split_into_text_and_param_pieces() {
        assert_eq!(
            pieces("a{{x}}b{{y}}", &["x", "y"]),
            [
                Piece::Text("a".into()),
                Piece::Param("x".into()),
                Piece::Text("b".into()),
                Piece::Param("y".into())
            ]
        );
    }
}
