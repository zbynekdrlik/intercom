//! The "return packets stopped" watch, ported from camera-box `src/receive_watch.rs` (issue 1539).
//!
//! Once per status window the caller hands in how many valid return packets arrived. One whole
//! window without a packet, after packets had been arriving, is one [`ReceiveEvent::Stopped`]; the
//! first packets after that are one [`ReceiveEvent::Returned`]. A box that never received a packet
//! stays quiet, and so does every further empty window.
//!
//! camera-box counted per audio run, so its watch also had to be told when a run ended. Here the
//! counter lives as long as the process: packets count no matter which run received them.

/// A change the caller logs, once each.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReceiveEvent {
    Stopped,
    Returned,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum State {
    #[default]
    NeverReceived,
    Receiving,
    Stopped,
}

#[derive(Debug, Default)]
pub struct ReceiveWatch {
    state: State,
    /// The total at the last window.
    seen: u64,
}

impl ReceiveWatch {
    /// One whole window ended with `total` packets received since the process started.
    pub fn observe_total(&mut self, total: u64) -> Option<ReceiveEvent> {
        let arrived = total > self.seen;
        self.seen = total;
        let (next, event) = match (self.state, arrived) {
            (State::NeverReceived | State::Receiving, true) => (State::Receiving, None),
            (State::Stopped, true) => (State::Receiving, Some(ReceiveEvent::Returned)),
            (State::Receiving, false) => (State::Stopped, Some(ReceiveEvent::Stopped)),
            (quiet, false) => (quiet, None),
        };
        self.state = next;
        event
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STOPPED: Option<ReceiveEvent> = Some(ReceiveEvent::Stopped);
    const RETURNED: Option<ReceiveEvent> = Some(ReceiveEvent::Returned);

    /// The events of these windows, each given as the packets that arrived in it.
    fn events(windows: &[u64]) -> Vec<Option<ReceiveEvent>> {
        let mut watch = ReceiveWatch::default();
        let mut total = 0;
        windows
            .iter()
            .map(|packets| {
                total += packets;
                watch.observe_total(total)
            })
            .collect()
    }

    #[test]
    fn no_warning_before_the_first_packet() {
        assert_eq!(events(&[0, 0, 0]), [None, None, None]);
        assert_eq!(events(&[0, 1875, 1875]), [None, None, None]);
    }

    #[test]
    fn one_warning_per_stop_and_no_repeat() {
        assert_eq!(events(&[1875, 0, 0, 0]), [None, STOPPED, None, None]);
    }

    #[test]
    fn a_window_with_any_packet_is_not_a_stop() {
        assert_eq!(events(&[1875, 1, 1875]), [None, None, None]);
    }

    #[test]
    fn the_return_is_reported_once_and_a_second_stop_warns_again() {
        assert_eq!(
            events(&[1875, 0, 0, 1, 1875, 0, 0, 1875]),
            [None, STOPPED, None, RETURNED, None, STOPPED, None, RETURNED]
        );
    }
}
