//! The run log: numbers, timestamps and masks each line, and writes it to the caller's sink. Every
//! line of a run leaves through here, so masking and the size cap apply everywhere.

use std::io::Write;

use crate::db::now;
use crate::mask::mask;
use crate::protocol::Outcome;

/// Largest run log written before it is cut off.
const LOG_CAP: usize = 50 * 1024 * 1024;

pub struct RunLog {
    out: Box<dyn Write + Send>,
    lines: usize,
    bytes: usize,
    cap: usize,
    truncated: bool,
    secrets: Vec<String>,
}

impl RunLog {
    /// The text with every secret seen so far masked. Anything stored outside the log uses this.
    pub fn mask(&self, text: &str) -> String {
        mask(text, &self.secrets)
    }

    /// Masks `secret` in every line from now on.
    pub fn hide(&mut self, secret: &str) {
        if !secret.is_empty() {
            self.secrets.push(secret.to_string());
        }
    }

    pub fn new(out: Box<dyn Write + Send>, secrets: &[String]) -> Self {
        Self::with_limit(out, secrets, LOG_CAP)
    }

    pub fn with_limit(out: Box<dyn Write + Send>, secrets: &[String], cap: usize) -> Self {
        RunLog {
            out,
            lines: 0,
            bytes: 0,
            cap,
            truncated: false,
            secrets: secrets.to_vec(),
        }
    }

    /// Writes a line, or once only the truncation marker, after the size cap is reached.
    pub fn line(&mut self, text: &str) {
        if self.truncated {
            return;
        }
        let line = self.format(text);
        if self.bytes + line.len() + 1 > self.cap {
            self.truncated = true;
            let marker = self.format("log truncated: the run log reached its size cap");
            self.write(&marker);
            return;
        }
        self.bytes += line.len() + 1;
        self.write(&line);
    }

    /// Writes a line even past the cap, so failures keep their cause after the cap is reached.
    pub fn print_past_cap(&mut self, text: &str) {
        let line = self.format(text);
        self.write(&line);
    }

    /// Writes the final status, unmasked: fixed text that never carries a secret.
    pub fn status(&mut self, outcome: &Outcome) {
        self.lines += 1;
        let line = format!("{:04} {} status: {}", self.lines, stamp(), outcome);
        self.write(&line);
    }

    fn format(&mut self, text: &str) -> String {
        self.lines += 1;
        format!(
            "{:04} {} {}",
            self.lines,
            stamp(),
            mask(text, &self.secrets)
        )
    }

    fn write(&mut self, line: &str) {
        let _ = writeln!(self.out, "{line}");
        let _ = self.out.flush();
    }
}

/// The current time, as a log timestamp.
fn stamp() -> String {
    utc_timestamp(now() as u64)
}

/// `secs` since the Unix epoch, as `YYYY-MM-DDTHH:MM:SSZ` (UTC). Civil-date algorithm from
/// Howard Hinnant's `days_from_civil` / `civil_from_days`, so no date crate is needed.
pub fn utc_timestamp(secs: u64) -> String {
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
