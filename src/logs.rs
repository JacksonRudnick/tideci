//! Live run log broadcast (design §8): a registry keyed by run ID, plus reading log files as
//! numbered lines so a late subscriber can catch up without gaps or duplicates.

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use tokio::sync::broadcast;

/// One numbered run log line. The line may contain more than one physical line when job text had
/// embedded newlines, but it has a single line number.
#[derive(Clone, Debug, PartialEq)]
pub struct LogLine {
    pub number: u64,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Line(LogLine),
    End,
}

/// The broadcast channels of the runs that are starting or going, keyed by run ID.
#[derive(Clone, Default)]
pub struct Registry {
    channels: Arc<Mutex<HashMap<i64, broadcast::Sender<Event>>>>,
}

impl Registry {
    fn channel(&self, run_id: i64) -> broadcast::Sender<Event> {
        let mut channels = self
            .channels
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        channels
            .entry(run_id)
            .or_insert_with(|| broadcast::channel(4096).0)
            .clone()
    }

    pub fn start(&self, run_id: i64) -> broadcast::Sender<Event> {
        self.channel(run_id)
    }

    pub fn subscribe(&self, run_id: i64) -> broadcast::Receiver<Event> {
        self.channel(run_id).subscribe()
    }

    /// Tells subscribers the run ended and removes its channel. Call after the run row is final.
    pub fn end(&self, run_id: i64) {
        let sender = self
            .channels
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&run_id);
        if let Some(sender) = sender {
            let _ = sender.send(Event::End);
        }
    }
}

/// Parses one complete physical log line into a numbered entry. A line without a numeric
/// `<number> ` prefix is a continuation of the previous entry.
pub fn parse_line(raw: &str) -> Option<LogLine> {
    let (prefix, _) = raw.split_once(' ')?;
    if prefix.len() < 4 || !prefix.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let number = prefix.parse::<u64>().ok()?;
    Some(LogLine {
        number,
        text: raw.to_string(),
    })
}

/// Splits complete log file text into numbered entries. An unterminated trailing line is ignored,
/// so a read that catches a write midway never advances past an incomplete entry.
pub fn parse_lines(content: &str) -> Vec<LogLine> {
    let mut lines: Vec<LogLine> = Vec::new();
    for raw in content.split_inclusive('\n') {
        let Some(raw) = raw.strip_suffix('\n') else {
            continue;
        };
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        if let Some(line) = parse_line(raw) {
            lines.push(line);
        } else if let Some(last) = lines.last_mut() {
            last.text.push('\n');
            last.text.push_str(raw);
        }
    }
    lines
}

/// The complete lines of a log file, dropping a trailing line that is still being written.
pub fn read_text(path: &Path) -> String {
    let Ok(bytes) = fs::read(path) else {
        return String::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    match text.rfind('\n') {
        Some(end) => text[..=end].to_string(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn continuation_lines_join_the_entry_above() {
        let lines = parse_lines("0001 t one\ncontinuation\n0002 t two\n");
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].number, 1);
        assert_eq!(lines[0].text, "0001 t one\ncontinuation");
        assert_eq!(lines[1].number, 2);
        assert_eq!(lines[1].text, "0002 t two");
    }

    #[test]
    fn line_numbers_above_9999_parse_as_entries() {
        let lines = parse_lines("9999 t a\n10000 t b\n");
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].number, 9999);
        assert_eq!(lines[1].number, 10000);
        assert_eq!(lines[1].text, "10000 t b");
    }

    #[test]
    fn an_unterminated_last_line_is_ignored() {
        let lines = parse_lines("0001 t one\n0002 t part");
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].number, 1);
        assert_eq!(read_text(Path::new("/no/such/log")), "");
    }

    #[test]
    fn registry_end_notifies_and_removes_a_channel() {
        let registry = Registry::default();
        let mut receiver = registry.subscribe(7);
        assert_eq!(registry.channels.lock().unwrap().len(), 1);
        registry.end(7);
        assert!(matches!(receiver.try_recv(), Ok(Event::End)));
        assert!(registry.channels.lock().unwrap().is_empty());
    }
}
