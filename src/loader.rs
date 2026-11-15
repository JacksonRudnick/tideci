use std::collections::{BTreeMap, HashSet};
use std::fmt;

use mlua::{Lua, LuaOptions, StdLib, Table, UserData, Value};

const MEMORY_LIMIT: usize = 64 * 1024 * 1024;

/// Marker returned by `required()`: a param with no default.
struct Required;
impl UserData for Required {}

pub enum Run {
    Command(Vec<String>),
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
                    writeln!(f, "  {}. {}: {}", i + 1, step.name, argv.join(" "))?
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

/// A fresh Lua state: the safe base functions, `string`, `table`, `math` and `os.time/date/getenv`.
fn sandbox() -> mlua::Result<Lua> {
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
    Ok(lua)
}

const KEYS: [&str; 3] = ["params", "steps", "always"];
const BAD_RUN: &str = "run must be a function or a non-empty list of strings";

/// Lua error text without the traceback mlua appends to runtime errors.
fn lua_err(e: mlua::Error) -> String {
    let text = e.to_string();
    text.split("\nstack traceback:")
        .next()
        .unwrap_or(&text)
        .to_string()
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
    let run = match step.get::<Value>("run") {
        Ok(Value::Function(_)) => Some(Run::Function),
        Ok(Value::Table(argv)) if is_list(&argv) && argv.raw_len() > 0 => {
            let args: Vec<String> = argv
                .sequence_values::<Value>()
                .flatten()
                .filter_map(|v| key_str(&v))
                .collect();
            (args.len() == argv.raw_len()).then_some(Run::Command(args))
        }
        _ => None,
    };
    if run.is_none() {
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
        _ => errors.push("params: must be a table".into()),
    }

    match root.get::<Value>("steps") {
        Ok(Value::Table(steps)) if is_list(&steps) => {
            let mut seen = HashSet::new();
            for (i, step) in steps.sequence_values::<Value>().flatten().enumerate() {
                validate_step(i + 1, step, &mut seen, &mut job, errors);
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
