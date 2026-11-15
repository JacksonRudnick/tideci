//! The timing and channel polling shared by the supervisor and the job process.

use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::Duration;

/// How often a channel, a deadline and a stop request are checked.
pub const POLL: Duration = Duration::from_millis(50);

/// After a kill, how long output already sent is still read. A child that left its group can hold
/// the pipes open, so a run cannot wait for them past this.
pub const DRAIN: Duration = Duration::from_secs(1);

pub enum Polled<T> {
    Item(T),
    Idle,
    Closed,
}

/// Waits up to `POLL` for the next item.
pub fn poll<T>(rx: &Receiver<T>) -> Polled<T> {
    match rx.recv_timeout(POLL) {
        Ok(item) => Polled::Item(item),
        Err(RecvTimeoutError::Timeout) => Polled::Idle,
        Err(RecvTimeoutError::Disconnected) => Polled::Closed,
    }
}
