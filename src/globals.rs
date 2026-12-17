//! `cmd`, `log` and `notify` as a running step sees them.

use std::rc::Rc;

use mlua::{Lua, MultiValue, Table, Value};

use crate::process::exec;
use crate::protocol::{CommandEnv, FromJob, emit, line};
use crate::stop::{self, SharedStop, raise};

/// `cmd`, `log` and `notify` for a step. The runner's versions replace the load-time stubs.
pub fn install_globals(lua: &Lua, shared: &SharedStop, env: &CommandEnv) -> mlua::Result<()> {
    let globals = lua.globals();

    globals.set(
        "log",
        lua.create_function(move |_, args: MultiValue| {
            let text: Vec<String> = args
                .iter()
                .map(Value::to_string)
                .collect::<mlua::Result<_>>()?;
            line(text.join(" "));
            Ok(())
        })?,
    )?;

    globals.set(
        "notify",
        lua.create_function(move |_, message: String| {
            emit(&FromJob::Notify { text: message });
            Ok(())
        })?,
    )?;

    let shared = Rc::clone(shared);
    let env = env.clone();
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

            if let Some(stop) = stop::check(&shared) {
                return Err(raise(stop, "cmd"));
            }
            let ran = exec(&shared, &env, &argv, capture)
                .map_err(|e| mlua::Error::RuntimeError(format!("cannot run `{}`: {e}", argv[0])))?;
            if let Some(stop) = ran.stop {
                return Err(raise(stop, "cmd"));
            }
            let ok = ran.status.success();
            if !ok && !ignore_failure {
                return Err(mlua::Error::RuntimeError(format!("cmd: {}", ran.status)));
            }
            let result = lua.create_table()?;
            result.set("ok", ok)?;
            result.set("code", ran.status.code())?;
            if let Some(out) = ran.out {
                result.set("out", out)?;
            }
            Ok(result)
        })?,
    )?;
    Ok(())
}
