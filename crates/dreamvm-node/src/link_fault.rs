//! Per-link inbound message fault injection for in-process test clusters.
//!
//! This is the frame-level half of testing-experience pillar 2. A
//! [`LinkFaultController`] lives on a [`DreamNode`](crate::DreamNode) and is
//! consulted in the inbound drive loop ([`DreamNode::poll_all`]). It is empty in
//! production and carries no cost there; entries are installed only through the
//! capability-gated test path (`LocalCluster` / `TestCluster`).
//!
//! Faults are keyed on the RECEIVER by the SOURCE peer: a receiver installs a
//! mode for messages arriving *from* a given peer, so `drop a->b` is expressed
//! as "on b, drop messages from a". Only message-carrying distribution frames
//! (the SEND family: `Send` / `RegSend` / `SendSender` / `AliasSend` /
//! `AltactSigSend`) are faulted; control frames -- links, monitors, exits,
//! spawn, ticks, fragments -- always pass through untouched and in order, so the
//! connection's own bookkeeping is never corrupted. The receiver-side model
//! reorders and drops decoded frames after the wire has delivered them, so it
//! never desynchronises the byte stream; it simulates "what if b saw these
//! messages dropped / doubled / out of order".
//!
//! Deferred: time-based `delay`. A wall-clock delay is flaky and a drive-count
//! delay is a confusing unit; message delay belongs with the pillar-3 virtual
//! clock, which advances time deterministically.

use std::collections::HashMap;

use erly_erldist_tokio::{DistEvent, DistMessage};
use erly_symbols::NodeName;

/// One directed link's inbound message fault.
#[derive(Debug)]
pub(crate) enum LinkFaultMode {
    /// Drop the next `remaining` inbound messages, then pass the rest through.
    Drop {
        /// Messages still to be dropped.
        remaining: usize,
    },
    /// Deliver the next `remaining` inbound messages twice.
    Duplicate {
        /// Messages still to be duplicated.
        remaining: usize,
    },
    /// Buffer inbound messages until `window` are held, then release that group
    /// in reverse order. Repeats for each subsequent full window.
    Reorder {
        /// The group size at which the buffer is released reversed.
        window: usize,
        /// Messages held awaiting a full window.
        buffer: Vec<DistEvent>,
    },
}

/// Per-source-peer inbound message faults installed on one node.
#[derive(Debug, Default)]
pub(crate) struct LinkFaultController {
    links: HashMap<NodeName, LinkFaultMode>,
}

/// Whether `message` is an application send (as opposed to a control signal).
fn is_send(message: &DistMessage) -> bool {
    matches!(
        message,
        DistMessage::Send { .. }
            | DistMessage::RegSend { .. }
            | DistMessage::SendSender { .. }
            | DistMessage::AliasSend { .. }
            | DistMessage::AltactSigSend { .. }
    )
}

/// Whether `event` carries an application message subject to fault injection.
fn is_message_event(event: &DistEvent) -> bool {
    matches!(event, DistEvent::Message(message) if is_send(message))
}

impl LinkFaultController {
    /// Whether any fault is installed. The drive loop skips the per-peer lookup
    /// entirely unless this is false.
    pub(crate) fn is_empty(&self) -> bool {
        self.links.is_empty()
    }

    /// Install (replacing any existing) the fault for messages from `from`.
    pub(crate) fn set(&mut self, from: NodeName, mode: LinkFaultMode) {
        self.links.insert(from, mode);
    }

    /// Remove the fault for messages from `from`. Any partially buffered reorder
    /// group is discarded (documented on the test-facing verbs).
    pub(crate) fn clear(&mut self, from: &NodeName) {
        self.links.remove(from);
    }

    /// Transform the events just gathered from `from`, applying the installed
    /// fault to message frames and passing control frames through unchanged.
    pub(crate) fn apply(&mut self, from: &NodeName, events: Vec<DistEvent>) -> Vec<DistEvent> {
        let Some(mode) = self.links.get_mut(from) else {
            return events;
        };
        let mut out = Vec::with_capacity(events.len());
        for event in events {
            if !is_message_event(&event) {
                out.push(event);
                continue;
            }
            match mode {
                LinkFaultMode::Drop { remaining } => {
                    if *remaining > 0 {
                        *remaining -= 1;
                    } else {
                        out.push(event);
                    }
                }
                LinkFaultMode::Duplicate { remaining } => {
                    if *remaining > 0 {
                        *remaining -= 1;
                        if let DistEvent::Message(message) = &event {
                            out.push(DistEvent::Message(Box::new((**message).clone())));
                        }
                    }
                    out.push(event);
                }
                LinkFaultMode::Reorder { window, buffer } => {
                    buffer.push(event);
                    if buffer.len() >= *window {
                        while let Some(held) = buffer.pop() {
                            out.push(held);
                        }
                    }
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use erly_erldist_tokio::{DistEvent, DistMessage};
    use erly_etf::Term;
    use erly_symbols::{NodeName, Pid};

    use super::{LinkFaultController, LinkFaultMode};

    fn peer() -> NodeName {
        NodeName::parse("peer@127.0.0.1").unwrap()
    }

    /// A `Send` message frame whose integer payload is `n`, so a test can read
    /// back the delivered order.
    fn message(n: i32) -> DistEvent {
        DistEvent::Message(Box::new(DistMessage::Send {
            to: Pid::new("dream@127.0.0.1".parse().unwrap(), 1, 0, 0),
            message: Term::Integer(n),
            trace_token: None,
        }))
    }

    /// A control frame (a distribution tick) that must always pass through.
    fn control() -> DistEvent {
        DistEvent::Tick
    }

    /// The integer payloads of the message frames in `events`, in order.
    fn payloads(events: &[DistEvent]) -> Vec<i32> {
        events
            .iter()
            .filter_map(|event| match event {
                DistEvent::Message(message) => match message.as_ref() {
                    DistMessage::Send {
                        message: Term::Integer(n),
                        ..
                    } => Some(*n),
                    _ => None,
                },
                _ => None,
            })
            .collect()
    }

    #[test]
    fn no_fault_passes_events_unchanged() {
        let mut controller = LinkFaultController::default();
        assert!(controller.is_empty());
        let out = controller.apply(&peer(), vec![message(1), message(2)]);
        assert_eq!(payloads(&out), [1, 2]);
    }

    #[test]
    fn drop_removes_the_next_n_messages_then_passes_the_rest() {
        let mut controller = LinkFaultController::default();
        controller.set(peer(), LinkFaultMode::Drop { remaining: 2 });
        // Split across two batches: the counter persists, control still flows.
        let first = controller.apply(&peer(), vec![message(1), control()]);
        assert_eq!(payloads(&first), Vec::<i32>::new());
        assert_eq!(first.len(), 1, "the control frame still passes through");
        let second = controller.apply(&peer(), vec![message(2), message(3)]);
        assert_eq!(payloads(&second), [3]);
    }

    #[test]
    fn duplicate_delivers_the_next_n_messages_twice() {
        let mut controller = LinkFaultController::default();
        controller.set(peer(), LinkFaultMode::Duplicate { remaining: 1 });
        let out = controller.apply(&peer(), vec![message(1), message(2)]);
        assert_eq!(payloads(&out), [1, 1, 2]);
    }

    #[test]
    fn reorder_releases_each_full_window_reversed() {
        let mut controller = LinkFaultController::default();
        controller.set(
            peer(),
            LinkFaultMode::Reorder {
                window: 3,
                buffer: Vec::new(),
            },
        );
        // The first two are held (window not full); a control frame still flows.
        let held = controller.apply(&peer(), vec![message(1), control(), message(2)]);
        assert_eq!(payloads(&held), Vec::<i32>::new());
        assert_eq!(held.len(), 1);
        // The third completes the window and releases [3, 2, 1].
        let released = controller.apply(&peer(), vec![message(3)]);
        assert_eq!(payloads(&released), [3, 2, 1]);
    }

    #[test]
    fn clear_removes_the_fault() {
        let mut controller = LinkFaultController::default();
        controller.set(peer(), LinkFaultMode::Drop { remaining: 5 });
        controller.clear(&peer());
        assert!(controller.is_empty());
        assert_eq!(payloads(&controller.apply(&peer(), vec![message(9)])), [9]);
    }
}
