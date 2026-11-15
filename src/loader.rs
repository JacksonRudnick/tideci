use std::collections::BTreeMap;
use std::fmt;

use mlua::{Function, Lua, LuaOptions, StdLib, Table, UserData, Value};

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

pub fn load(path: &str, source: &str) -> mlua::Result<Job> {
    let lua = sandbox()?;
    let value: Value = lua.load(source).set_name(format!("@{path}")).eval()?;
    let Value::Table(root) = value else {
        return Err(mlua::Error::runtime(format!(
            "{path}: job file must return a table"
        )));
    };

    let mut params = BTreeMap::new();
    if let Some(table) = root.get::<Option<Table>>("params")? {
        for pair in table.pairs::<String, Value>() {
            let (name, value) = pair?;
            let default = match value {
                Value::String(s) => Some(s.to_str()?.to_string()),
                Value::UserData(u) if u.is::<Required>() => None,
                _ => return Err(mlua::Error::runtime(format!("param {name}: bad value"))),
            };
            params.insert(name, default);
        }
    }

    let mut steps = Vec::new();
    let table: Table = root.get("steps")?;
    for step in table.sequence_values::<Table>() {
        let step = step?;
        let run = match step.get::<Value>("run")? {
            Value::Function(_) => Run::Function,
            Value::Table(argv) => Run::Command(argv.sequence_values().collect::<Result<_, _>>()?),
            _ => return Err(mlua::Error::runtime("step run: bad value")),
        };
        steps.push(Step {
            name: step.get("name")?,
            run,
        });
    }

    let has_always = root.get::<Option<Function>>("always")?.is_some();
    Ok(Job {
        params,
        steps,
        has_always,
    })
}
