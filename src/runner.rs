use std::collections::BTreeMap;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::loader::{Job, Run, fill};

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Passed,
    Failed,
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

/// Runs the steps in order and stops at the first failure. `always` is not run yet.
pub fn run(job: &Job, params: &BTreeMap<String, String>) -> Outcome {
    let mut log = Log::default();
    for step in &job.steps {
        let argv: Option<Vec<String>> = match &step.run {
            Run::Command(args) => args.iter().map(|arg| fill(arg, params)).collect(),
            Run::Function => {
                log.line(&format!(
                    "step `{}` failed: function steps are not supported yet",
                    step.name
                ));
                return Outcome::Failed;
            }
        };
        let Some(argv) = argv else {
            log.line(&format!(
                "step `{}` failed: a placeholder has no value",
                step.name
            ));
            return Outcome::Failed;
        };
        log.line(&format!("$ {}", argv.join(" ")));
        // shortcut: output is buffered whole in memory, logged after the step ends, stdout then
        // stderr, with no size cap, deadline or env scrubbing; upgrade with #9 and #10.
        match Command::new(&argv[0]).args(&argv[1..]).output() {
            Ok(out) => {
                for line in String::from_utf8_lossy(&out.stdout).lines() {
                    log.line(line);
                }
                for line in String::from_utf8_lossy(&out.stderr).lines() {
                    log.line(line);
                }
                if !out.status.success() {
                    log.line(&format!("step `{}` failed: {}", step.name, out.status));
                    return Outcome::Failed;
                }
            }
            Err(e) => {
                log.line(&format!("step `{}` failed: {e}", step.name));
                return Outcome::Failed;
            }
        }
    }
    Outcome::Passed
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
