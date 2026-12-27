//! A slow thread that holds a lock the `audio` thread waits for runs at the waiter's priority
//! (intercom#137): on cam5 `monitor` held the `HubLink` for 11.5 ms, because the video encoder had
//! taken its CPU, and the headset got a gap.
//!
//! SCHED_FIFO needs a grant that dev1 and CI lack. The kernel lends a normal priority the same way,
//! and `/proc` shows it: field 18 of a thread's `stat` is 20 + nice, or what it was lent.

use std::net::Ipv4Addr;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use intercom_cambox::audio_loop::Shared;
use intercom_cambox::hub::HubLink;
use intercom_cambox::sender::lock;

fn tid() -> libc::pid_t {
    // SAFETY: gettid has no arguments and cannot fail.
    unsafe { libc::gettid() }
}

/// The priority the kernel runs this thread of ours at now.
fn priority(tid: libc::pid_t) -> i64 {
    let stat = std::fs::read_to_string(format!("/proc/self/task/{tid}/stat")).unwrap();
    // The name in brackets may hold spaces; the state after it is field 3.
    let after_name = stat.rsplit_once(')').unwrap().1;
    after_name
        .split_whitespace()
        .nth(18 - 3)
        .unwrap()
        .parse()
        .unwrap()
}

#[test]
fn who_holds_the_hub_link_runs_at_the_priority_of_who_waits_for_it_137() {
    let hub = HubLink::literal("cam7", Ipv4Addr::new(127, 61, 0, 1));
    let shared = Arc::new(Shared::new(hub));
    let (holding, held) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    let slow = Arc::clone(&shared);
    let holder = std::thread::spawn(move || {
        // SAFETY: plain integers; on Linux it changes the calling thread only.
        let rc = unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, 19) };
        assert_eq!(rc, 0, "{}", std::io::Error::last_os_error());
        let guard = lock(&slow.hub);
        holding.send(tid()).unwrap();
        released.recv().unwrap();
        drop(guard);
        priority(tid())
    });
    let holder_tid = held.recv().unwrap();
    let own = priority(tid());
    assert_eq!(priority(holder_tid), 39, "nobody waits: its own priority");
    assert!(own < 39, "run this test at a nice value below 19");

    let waits = Arc::clone(&shared);
    let waiter = std::thread::spawn(move || lock(&waits.hub).received_total());
    let deadline = Instant::now() + Duration::from_secs(5);
    while priority(holder_tid) != own && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(1));
    }
    let lent = priority(holder_tid);
    release.send(()).unwrap();
    assert_eq!(waiter.join().unwrap(), 0);
    assert_eq!(lent, own, "the holder runs at the waiter's priority");
    assert_eq!(holder.join().unwrap(), 39, "and gives it back");
}
