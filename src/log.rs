//! The run log: numbers, timestamps and masks each line, and writes it to the caller's sink. Every
//! line of a run leaves through here, so masking and the size cap apply everywhere.

use std::io::Write;

use tokio::sync::broadcast;

use crate::db::now;
use crate::logs::{Event, LogLine};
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
    broadcast: Option<broadcast::Sender<Event>>,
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
            broadcast: None,
        }
    }

    /// Sends each log entry to live subscribers as it is written.
    pub fn with_broadcast(mut self, sender: broadcast::Sender<Event>) -> Self {
        self.broadcast = Some(sender);
        self
    }

    /// Writes a line, or once only the truncation marker, after the size cap is reached. Embedded
    /// newlines become separate numbered lines.
    pub fn line(&mut self, text: &str) {
        for part in physical_lines(text) {
            if self.truncated {
                return;
            }
            let next = self.lines + 1;
            let number = next as u64;
            let line = format!("{:04} {} {}", number, stamp(), mask(part, &self.secrets));
            if self.bytes + line.len() + 1 > self.cap {
                self.truncated = true;
                let marker = self.format("log truncated: the run log reached its size cap");
                self.write(marker);
                return;
            }
            self.lines = next;
            self.bytes += line.len() + 1;
            self.write((number, line));
        }
    }

    /// Writes a line even past the cap, so failures keep their cause after the cap is reached.
    pub fn print_past_cap(&mut self, text: &str) {
        for part in physical_lines(text) {
            let line = self.format(part);
            self.write(line);
        }
    }

    /// Writes the final status, unmasked: fixed text that never carries a secret.
    pub fn status(&mut self, outcome: &Outcome) {
        self.lines += 1;
        let number = self.lines as u64;
        let line = format!("{:04} {} status: {}", number, stamp(), outcome);
        self.write((number, line));
    }

    fn format(&mut self, text: &str) -> (u64, String) {
        self.lines += 1;
        let number = self.lines as u64;
        (
            number,
            format!("{:04} {} {}", number, stamp(), mask(text, &self.secrets)),
        )
    }

    fn write(&mut self, (number, line): (u64, String)) {
        let _ = writeln!(self.out, "{line}");
        let _ = self.out.flush();
        if let Some(sender) = &self.broadcast {
            let _ = sender.send(Event::Line(LogLine { number, text: line }));
        }
    }
}

fn physical_lines(text: &str) -> impl Iterator<Item = &str> {
    let text = text.strip_suffix('\n').unwrap_or(text);
    text.split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    struct Buffer(Arc<Mutex<Vec<u8>>>);

    impl Write for Buffer {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn embedded_newlines_are_written_as_separate_numbered_lines() {
        let out = Arc::new(Mutex::new(Vec::new()));
        {
            let mut log = RunLog::new(Box::new(Buffer(Arc::clone(&out))), &[]);
            log.line("hello\n9999 fake");
        }
        let bytes = out.lock().unwrap().clone();
        let text = String::from_utf8(bytes).unwrap();
        let lines = crate::logs::parse_lines(&text);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].number, 1);
        assert_eq!(lines[1].number, 2);
        assert!(lines[1].text.ends_with("9999 fake"));
    }
}
