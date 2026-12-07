//! A real-time class for ONE thread, and reading it back (moved from the hub's `mix_thread`,
//! issue 1401, so the cambox service's `audio` thread asks the same way, intercom#55).
//!
//! `sched_setscheduler(0, ..)` addresses the CALLING thread on Linux, never the whole process. A
//! refused request (no `LimitRTPRIO` grant, a container) is an error the caller reports once and
//! then runs on as SCHED_OTHER: neither service ever fails to start over it.

use std::io;

/// A thread's scheduling class as the services report it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchedClass {
    /// SCHED_FIFO at this priority.
    Fifo(i32),
    /// Anything else (SCHED_OTHER in practice).
    Other,
}

impl SchedClass {
    /// The class as `chrt` names it: `SCHED_FIFO 10` or `SCHED_OTHER` (the hub's `/api/state`
    /// `mix_thread_sched`, the cambox status's `audio_thread_sched`).
    pub fn label(&self) -> String {
        match self {
            SchedClass::Fifo(priority) => format!("SCHED_FIFO {priority}"),
            SchedClass::Other => "SCHED_OTHER".to_string(),
        }
    }
}

/// Ask for SCHED_FIFO at `priority` for the CALLING thread only. Threads it creates later inherit
/// the class.
pub fn set_realtime_fifo(priority: i32) -> io::Result<()> {
    set_fifo(priority, libc::SCHED_FIFO)
}

/// [`set_realtime_fifo`] with `SCHED_RESET_ON_FORK`: a thread the calling thread creates later
/// starts SCHED_OTHER, so only the calling thread is real-time (the cambox `audio` thread starts a
/// `vban-rx` thread on every run).
pub fn set_realtime_fifo_reset_on_fork(priority: i32) -> io::Result<()> {
    set_fifo(priority, libc::SCHED_FIFO | libc::SCHED_RESET_ON_FORK)
}

fn set_fifo(priority: i32, policy: libc::c_int) -> io::Result<()> {
    let param = libc::sched_param {
        sched_priority: priority,
    };
    // SAFETY: `param` is a valid, initialised sched_param that outlives the call; pid 0 = the
    // calling thread.
    let rc = unsafe { libc::sched_setscheduler(0, policy, &param) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Ask for SCHED_FIFO `priority` through `set` and decide what the thread runs as: SCHED_FIFO when
/// granted, else SCHED_OTHER plus the ONE warning to log, `refused` worded by the caller (it names
/// the thread, what a late wake-up costs and the missing grant).
pub fn apply_realtime(
    priority: i32,
    set: impl FnOnce(i32) -> io::Result<()>,
    refused: impl FnOnce(&io::Error) -> String,
) -> (SchedClass, Option<String>) {
    match set(priority) {
        Ok(()) => (SchedClass::Fifo(priority), None),
        Err(e) => (SchedClass::Other, Some(refused(&e))),
    }
}

/// The calling thread's scheduling class (a `SCHED_RESET_ON_FORK` flag does not change it).
pub fn current_sched_class() -> io::Result<SchedClass> {
    // SAFETY: no pointer is passed; pid 0 = the calling thread.
    let policy = unsafe { libc::sched_getscheduler(0) };
    if policy < 0 {
        return Err(io::Error::last_os_error());
    }
    if policy & !libc::SCHED_RESET_ON_FORK != libc::SCHED_FIFO {
        return Ok(SchedClass::Other);
    }
    let mut param = libc::sched_param { sched_priority: 0 };
    // SAFETY: `param` is a valid, writable sched_param that outlives the call.
    let rc = unsafe { libc::sched_getparam(0, &mut param) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(SchedClass::Fifo(param.sched_priority))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_is_other_with_the_callers_warning() {
        let (class, warning) = apply_realtime(
            7,
            |p| {
                assert_eq!(p, 7);
                Err(io::Error::from_raw_os_error(libc::EPERM))
            },
            |e| format!("refused: {e}"),
        );
        assert_eq!(class, SchedClass::Other);
        assert!(warning
            .unwrap()
            .starts_with("refused: Operation not permitted"));
        assert_eq!(
            apply_realtime(7, |_| Ok(()), |_| unreachable!()),
            (SchedClass::Fifo(7), None)
        );
    }

    #[test]
    fn the_labels_are_chrts() {
        assert_eq!(SchedClass::Fifo(10).label(), "SCHED_FIFO 10");
        assert_eq!(SchedClass::Other.label(), "SCHED_OTHER");
    }

    /// Granted or refused (dev1 and CI have `ulimit -r` 0), the class read back is what the request
    /// left, and only on the calling thread.
    #[test]
    fn a_request_changes_only_the_calling_thread() {
        let before = current_sched_class().unwrap();
        let (granted, class) = std::thread::spawn(|| {
            let granted = set_realtime_fifo_reset_on_fork(10).is_ok();
            let child = std::thread::spawn(|| current_sched_class().unwrap())
                .join()
                .unwrap();
            assert_eq!(
                child,
                SchedClass::Other,
                "reset on fork: the child is not real-time"
            );
            (granted, current_sched_class().unwrap())
        })
        .join()
        .unwrap();
        let expected = if granted {
            SchedClass::Fifo(10)
        } else {
            SchedClass::Other
        };
        assert_eq!(class, expected);
        assert_eq!(current_sched_class().unwrap(), before);
    }
}
