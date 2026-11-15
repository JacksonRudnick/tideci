use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::process::{Command, Output};
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use mlua::{Function, Lua, MultiValue, Table, Value};

use crate::loader::{self, Job, Run, fill};

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Passed,
    Failed,
    ConfigError,
}

impl Outcome {
    fn name(&self) -> &'static str {
        match self {
            Outcome::Passed => "passed",
            Outcome::Failed => "failed",
            Outcome::ConfigError => "config_error",
        }
    }
}

/// File defaults, then `--param` overrides (last one wins). Lists every required param left unset.
pub fn merge_params(
    job: &Job,
    overrides: &[(String, String)],
) -> Result<BTreeMap<String, String>, Vec<String>> {
    let mut errors: Vec<String> = overrides
        .iter()
        .filter(|(name, _)| !job.params.contains_key(name))
        .map(|(name, _)| format!("unknown param `{name}`"))
        .collect();
    let mut params = BTreeMap::new();
    for (name, default) in &job.params {
        let set = overrides.iter().rev().find(|(n, _)| n == name);
        match set.map(|(_, v)| v.clone()).or_else(|| default.clone()) {
            Some(value) => {
                params.insert(name.clone(), value);
            }
            None => errors.push(format!("missing required param `{name}`")),
        }
    }
    if errors.is_empty() {
        Ok(params)
    } else {
        Err(errors)
    }
}

/// Numbers and timestamps each line of the run log, printing it to the terminal.
#[derive(Default)]
struct Log {
    lines: usize,
}

impl Log {
    fn line(&mut self, text: &str) {
        self.lines += 1;
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        println!("{:04} {} {text}", self.lines, utc_timestamp(secs));
    }
}

/// `secs` since the Unix epoch, as `YYYY-MM-DDTHH:MM:SSZ` (UTC). Civil-date algorithm from
/// Howard Hinnant's `days_from_civil` / `civil_from_days`, so no date crate is needed.
fn utc_timestamp(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// The run log, shared with the Lua globals that write to it.
type SharedLog = Rc<RefCell<Log>>;

/// Runs `argv`, echoing it and logging its output. Output is buffered whole in memory
/// (shortcut: no size cap, no deadline, no env scrubbing; upgrade with #9 and #10).
fn exec(log: &mut Log, argv: &[String]) -> io::Result<Output> {
    log.line(&format!("$ {}", argv.join(" ")));
    let out = Command::new(&argv[0]).args(&argv[1..]).output()?;
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        log.line(line);
    }
    for line in String::from_utf8_lossy(&out.stderr).lines() {
        log.line(line);
    }
    Ok(out)
}

/// `cmd`, `log` and `notify` for a step. The runner's versions replace the load-time stubs.
fn install_globals(lua: &Lua, log: &SharedLog) -> mlua::Result<()> {
    let globals = lua.globals();

    let shared = Rc::clone(log);
    globals.set(
        "log",
        lua.create_function(move |_, args: MultiValue| {
            let text: Vec<String> = args
                .iter()
                .map(Value::to_string)
                .collect::<mlua::Result<_>>()?;
            shared.borrow_mut().line(&text.join(" "));
            Ok(())
        })?,
    )?;

    let shared = Rc::clone(log);
    globals.set(
        "notify",
        lua.create_function(move |_, message: String| {
            shared.borrow_mut().line(&format!("notify: {message}"));
            Ok(())
        })?,
    )?;

    let shared = Rc::clone(log);
    globals.set(
        "cmd",
        lua.create_function(move |lua, (argv, opts): (Table, Option<Table>)| {
            // A hole (nil) would make sequence_values stop early and run a shorter command.
            let len = argv.raw_len();
            if argv.pairs::<Value, Value>().count() != len {
                return Err(mlua::Error::RuntimeError(
                    "cmd argv must be a list of strings".into(),
                ));
            }
            let argv: Vec<String> = (1..=len)
                .map(|i| argv.get(i))
                .collect::<mlua::Result<_>>()?;
            if argv.is_empty() {
                return Err(mlua::Error::RuntimeError(
                    "cmd needs a program to run".into(),
                ));
            }
            let flag = |name: &str| -> mlua::Result<bool> {
                Ok(match &opts {
                    Some(opts) => opts.get::<Option<bool>>(name)?.unwrap_or(false),
                    None => false,
                })
            };
            let (ignore_failure, capture) = (flag("ignore_failure")?, flag("capture")?);

            let out = exec(&mut shared.borrow_mut(), &argv)
                .map_err(|e| mlua::Error::RuntimeError(format!("cannot run `{}`: {e}", argv[0])))?;
            let ok = out.status.success();
            if !ok && !ignore_failure {
                return Err(mlua::Error::RuntimeError(format!("cmd: {}", out.status)));
            }
            let result = lua.create_table()?;
            result.set("ok", ok)?;
            result.set("code", out.status.code())?;
            if capture {
                result.set("out", String::from_utf8_lossy(&out.stdout).into_owned())?;
            }
            Ok(result)
        })?,
    )?;
    Ok(())
}

/// The Lua state of a run, with the function of each step (`None` for command steps) in step
/// order, and the `always` function if there is one.
struct Loaded {
    lua: Lua,
    functions: Vec<Option<Function>>,
    always: Option<Function>,
}

/// A fresh Lua state with the globals installed, the job file loaded again (§4.7, §7.4).
fn load_steps(path: &str, source: &str, log: &SharedLog) -> mlua::Result<Loaded> {
    let lua = loader::sandbox()?;
    let root: Table = lua.load(source).set_name(format!("@{path}")).eval()?;
    // Installed after the file runs, so top-level code never reaches the real commands.
    install_globals(&lua, log)?;
    let mut functions = Vec::new();
    for step in root.get::<Table>("steps")?.sequence_values::<Table>() {
        functions.push(match step?.get::<Value>("run")? {
            Value::Function(f) => Some(f),
            _ => None,
        });
    }
    let always = match root.get::<Value>("always")? {
        Value::Function(f) => Some(f),
        _ => None,
    };
    Ok(Loaded {
        lua,
        functions,
        always,
    })
}

/// The `ctx` passed to a function step. Phase 1 has no git, runs or UI, so those are placeholders.
// shortcut: job.name is the file stem, job.path is empty, schedule is nil, run_id and
// run_number are fixed, git is empty;
// upgrade with the database and git milestones (M4, M5).
fn make_ctx(lua: &Lua, job_name: &str, params: &BTreeMap<String, String>) -> mlua::Result<Table> {
    let ctx = lua.create_table()?;
    let values = lua.create_table()?;
    for (name, value) in params {
        values.set(name.as_str(), value.as_str())?;
    }
    ctx.set("params", values)?;
    let info = lua.create_table()?;
    info.set("name", job_name)?;
    info.set("path", "")?;
    ctx.set("job", info)?;
    ctx.set("git", lua.create_table()?)?;
    ctx.set("run_id", "local")?;
    ctx.set("run_number", 1)?;
    Ok(ctx)
}

/// Runs the steps in order, stopping at the first failure, then `always` whatever happened.
pub fn run(path: &str, source: &str, job: &Job, params: &BTreeMap<String, String>) -> Outcome {
    let log: SharedLog = Rc::default();
    let job_name = Path::new(path)
        .file_stem()
        .map_or_else(String::new, |s| s.to_string_lossy().into_owned());
    let loaded = match load_steps(path, source, &log) {
        Ok(loaded) => loaded,
        Err(e) => {
            log.borrow_mut()
                .line(&format!("cannot start run: {}", loader::lua_err(e)));
            return finish(&log, Outcome::ConfigError);
        }
    };
    if loaded.functions.len() != job.steps.len() {
        log.borrow_mut()
            .line("cannot start run: the job file no longer matches its check");
        return finish(&log, Outcome::ConfigError);
    }

    let mut outcome = Outcome::Passed;
    let mut failed_step = None;
    for (step, function) in job.steps.iter().zip(&loaded.functions) {
        let result = match (&step.run, function) {
            (Run::Command(args), _) => {
                match args
                    .iter()
                    .map(|arg| fill(arg, params))
                    .collect::<Option<Vec<_>>>()
                {
                    Some(argv) => exec(&mut log.borrow_mut(), &argv)
                        .map_err(|e| e.to_string())
                        .and_then(|out| match out.status.success() {
                            true => Ok(()),
                            false => Err(out.status.to_string()),
                        }),
                    None => Err("a placeholder has no value".into()),
                }
            }
            (Run::Function, Some(f)) => make_ctx(&loaded.lua, &job_name, params)
                .and_then(|ctx| f.call::<()>(ctx))
                .map_err(loader::lua_err),
            (Run::Function, None) => Err("the step has no function".into()),
        };
        if let Err(message) = result {
            log.borrow_mut()
                .line(&format!("step `{}` failed: {message}", step.name));
            outcome = Outcome::Failed;
            failed_step = Some(step.name.clone());
            break;
        }
    }

    if let Some(always) = &loaded.always {
        let status = outcome.name();
        let result = make_ctx(&loaded.lua, &job_name, params)
            .and_then(|ctx| {
                ctx.set("status", status)?;
                ctx.set("failed_step", failed_step.clone())?;
                always.call::<()>(ctx)
            })
            .map_err(loader::lua_err);
        if let Err(message) = result {
            log.borrow_mut().line(&format!("always failed: {message}"));
            // A broken `always` never hides a step failure, but it fails a run that passed.
            if outcome == Outcome::Passed {
                outcome = Outcome::Failed;
            }
        }
    }
    finish(&log, outcome)
}

/// Logs the final status, which the CLI turns into the exit code.
fn finish(log: &SharedLog, outcome: Outcome) -> Outcome {
    log.borrow_mut()
        .line(&format!("status: {}", outcome.name()));
    outcome
}

#[cfg(test)]
mod tests {
    use super::utc_timestamp;

    #[test]
    fn timestamps_are_utc_iso_8601() {
        assert_eq!(utc_timestamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc_timestamp(1_763_000_000), "2025-11-13T02:13:20Z");
        assert_eq!(utc_timestamp(951_782_400), "2000-02-29T00:00:00Z");
    }
}
