//! How the job process learns it must stop, and records that it did.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use crate::protocol::Stop;

/// The stop the supervisor asked for, if any.
static REQUESTED: Mutex<Option<Stop>> = Mutex::new(None);

/// The cancel signal of one run. The first request stops the run; a second one kills its job
/// process at once. The supervisor reads it; whoever receives Ctrl+C or a cancel request sets it.
#[derive(Default)]
pub struct Cancel {
    requested: AtomicBool,
    forced: AtomicBool,
    shutdown_deadline: Mutex<Option<Instant>>,
}

impl Cancel {
    pub fn request(&self) {
        if self.requested.swap(true, Ordering::SeqCst) {
            self.forced.store(true, Ordering::SeqCst);
        }
    }

    pub fn requested(&self) -> bool {
        self.requested.load(Ordering::SeqCst)
    }

    pub fn forced(&self) -> bool {
        self.forced.load(Ordering::SeqCst)
    }

    pub fn set_shutdown_deadline(&self, deadline: Instant) {
        *self
            .shutdown_deadline
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(deadline);
    }

    pub fn shutdown_expired(&self) -> bool {
        self.shutdown_deadline
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some_and(|deadline| Instant::now() >= deadline)
    }
}

pub fn request_stop(stop: Stop) {
    *REQUESTED.lock().unwrap_or_else(PoisonError::into_inner) = Some(stop);
}

fn requested_stop() -> Option<Stop> {
    *REQUESTED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// When a command must stop. `cancellable` is off for `always`, so a stop cannot skip cleanup.
#[derive(Clone, Copy)]
pub struct Control {
    pub deadline: Option<Instant>,
    pub cancellable: bool,
}

impl Control {
    pub fn stop(&self) -> Option<Stop> {
        if self.deadline.is_some_and(|at| Instant::now() >= at) {
            Some(Stop::TimedOut)
        } else if self.cancellable {
            requested_stop()
        } else {
            None
        }
    }
}

/// What the job's commands share: when they must stop, and why one did.
pub struct StopState {
    pub control: Control,
    pub stopped: Option<Stop>,
}

pub type SharedStop = Rc<RefCell<StopState>>;

/// The stop that is due now, if any, recorded as the reason the run stopped.
pub fn check(shared: &SharedStop) -> Option<Stop> {
    let control = shared.borrow().control;
    let stop = control.stop();
    if stop.is_some() {
        shared.borrow_mut().stopped = stop;
    }
    stop
}

/// The Lua error that unwinds code running as `what` (`cmd`, `run`) after a stop.
pub fn raise(stop: Stop, what: &str) -> mlua::Error {
    mlua::Error::RuntimeError(format!("{what} {}", stop.describe()))
}
