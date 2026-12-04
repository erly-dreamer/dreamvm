#![forbid(unsafe_code)]

//! Per-link inbound message fault injection for in-process test clusters.
//!
//! A [`LinkFaultController`] lives on a [`CoreDreamNode`](crate::CoreDreamNode)
//! and is consulted in the inbound receive drain after atom-cache reassembly and
//! before control/mailbox dispatch. It is empty in production and guarded by an
//! atomic fast path so normal traffic pays no lock or lookup cost.
//!
//! Faults are keyed on the receiver by the source peer (`from`). Only
//! application message frames (`DOP_SEND`, `DOP_REG_SEND`, `DOP_SEND_TT`,
//! `DOP_REG_SEND_TT`, `DOP_SEND_SENDER`, `DOP_SEND_SENDER_TT`, `DOP_ALIAS_SEND`,
//! `DOP_ALIAS_SEND_TT`, and non-exit `DOP_ALTACT_SIG_SEND`) are faulted; control
//! frames (links, monitors, exits, spawn requests/replies, group-leader updates)
//! pass through untouched and in order. Because atom-cache updates have already
//! been applied to each [`CompletedDistFrame`], dropping, duplicating, or
//! reordering frames never desynchronizes the wire atom cache.

use std::collections::HashMap;

use crate::core_dist::{
    ALTACT_FLG_EXIT, DOP_ALIAS_SEND, DOP_ALIAS_SEND_TT, DOP_ALTACT_SIG_SEND, DOP_REG_SEND,
    DOP_REG_SEND_TT, DOP_SEND, DOP_SEND_SENDER, DOP_SEND_SENDER_TT, DOP_SEND_TT,
    core_dist_ctrl_opcode_probe,
};
use dreamvm_core_heap::etf_wire::{
    CompletedDistFrame, TAG_INTEGER_EXT, TAG_LARGE_TUPLE_EXT, TAG_SMALL_INTEGER_EXT,
    TAG_SMALL_TUPLE_EXT,
};
use erly_symbols::NodeName;

/// One directed link's inbound message fault mode.
#[derive(Debug, Clone)]
pub enum LinkFaultMode {
    /// Drop the next `remaining` inbound application messages, then pass the rest through.
    Drop {
        /// Messages still to be dropped.
        remaining: usize,
    },
    /// Deliver the next `remaining` inbound application messages twice.
    Duplicate {
        /// Messages still to be duplicated.
        remaining: usize,
    },
    /// Buffer inbound application messages until `window` are held, then release
    /// that group in reverse order. Repeats for each subsequent full window.
    Reorder {
        /// Group size at which the buffer is released in reverse order.
        window: usize,
        /// Messages held awaiting a full window.
        buffer: Vec<CompletedDistFrame>,
    },
}

/// Per-source-peer inbound message faults installed on one node.
#[derive(Debug, Default)]
pub struct LinkFaultController {
    links: HashMap<NodeName, LinkFaultMode>,
}

/// Returns `true` when `frame` is an application message send (rather than a
/// link, monitor, exit, or spawn control signal).
#[must_use]
pub fn is_send_frame(frame: &CompletedDistFrame) -> bool {
    let probe = core_dist_ctrl_opcode_probe(&frame.body);
    if (probe.hi & 1) == 0 {
        return false;
    }
    let opcode = probe.lo as u8;
    match opcode {
        DOP_SEND | DOP_REG_SEND | DOP_SEND_TT | DOP_REG_SEND_TT | DOP_SEND_SENDER
        | DOP_SEND_SENDER_TT | DOP_ALIAS_SEND | DOP_ALIAS_SEND_TT => true,
        DOP_ALTACT_SIG_SEND => !altact_frame_has_exit_flag(&frame.body),
        _ => false,
    }
}

fn altact_frame_has_exit_flag(body: &[u8]) -> bool {
    // Control tuple layout: `{37, Flags, FromPid, To[, Token]}`.
    let elem0_pos = match body.first().copied() {
        Some(TAG_SMALL_TUPLE_EXT) => {
            if body.get(1).copied().unwrap_or(0) < 4 {
                return false;
            }
            2usize
        }
        Some(TAG_LARGE_TUPLE_EXT) => {
            let Some(arity_bytes) = body.get(1..5).and_then(|s| s.first_chunk::<4>()) else {
                return false;
            };
            if u32::from_be_bytes(*arity_bytes) < 4 {
                return false;
            }
            5usize
        }
        _ => return false,
    };
    // Skip element 1 (`37`).
    let elem1_pos = match body.get(elem0_pos).copied() {
        Some(TAG_SMALL_INTEGER_EXT) => elem0_pos + 2,
        Some(TAG_INTEGER_EXT) => elem0_pos + 5,
        _ => return false,
    };
    let flags = match body.get(elem1_pos).copied() {
        Some(TAG_SMALL_INTEGER_EXT) => u64::from(body.get(elem1_pos + 1).copied().unwrap_or(0)),
        Some(TAG_INTEGER_EXT) => {
            let Some(b) = body
                .get(elem1_pos + 1..elem1_pos + 5)
                .and_then(|s| s.first_chunk::<4>())
            else {
                return false;
            };
            i32::from_be_bytes(*b).max(0) as u64
        }
        _ => return false,
    };
    (flags & ALTACT_FLG_EXIT) != 0
}

impl LinkFaultController {
    /// Returns `true` when no link faults are currently installed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.links.is_empty()
    }

    /// Install (replacing any existing fault) the fault mode for messages from `from`.
    pub fn set(&mut self, from: NodeName, mode: LinkFaultMode) {
        self.links.insert(from, mode);
    }

    /// Remove any fault installed for messages from `from`, discarding any
    /// partially buffered reorder window.
    pub fn clear(&mut self, from: &NodeName) {
        self.links.remove(from);
    }

    /// Transform reassembled frames arriving from `from`, faulting application
    /// sends while passing control signals through unchanged and in order.
    pub fn apply(
        &mut self,
        from: &NodeName,
        frames: Vec<CompletedDistFrame>,
    ) -> Vec<CompletedDistFrame> {
        let Some(mode) = self.links.get_mut(from) else {
            return frames;
        };
        let mut out = Vec::with_capacity(frames.len());
        for frame in frames {
            if !is_send_frame(&frame) {
                out.push(frame);
                continue;
            }
            match mode {
                LinkFaultMode::Drop { remaining } => {
                    if *remaining > 0 {
                        *remaining -= 1;
                    } else {
                        out.push(frame);
                    }
                }
                LinkFaultMode::Duplicate { remaining } => {
                    if *remaining > 0 {
                        *remaining -= 1;
                        out.push(frame.clone());
                    }
                    out.push(frame);
                }
                LinkFaultMode::Reorder { window, buffer } => {
                    if *window <= 1 {
                        out.push(frame);
                    } else {
                        buffer.push(frame);
                        if buffer.len() >= *window {
                            while let Some(item) = buffer.pop() {
                                out.push(item);
                            }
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
    use super::*;
    use crate::core_dist::{ALTACT_FLG_EXIT, DOP_ALTACT_SIG_SEND, DOP_LINK};

    fn send_frame(marker: u8) -> CompletedDistFrame {
        // `{2, a, b}` followed by small-int payload `marker`.
        CompletedDistFrame {
            attab: Vec::new(),
            body: vec![
                TAG_SMALL_TUPLE_EXT,
                3,
                TAG_SMALL_INTEGER_EXT,
                DOP_SEND,
                TAG_SMALL_INTEGER_EXT,
                0,
                TAG_SMALL_INTEGER_EXT,
                0,
                TAG_SMALL_INTEGER_EXT,
                marker,
            ],
        }
    }

    fn link_frame(marker: u8) -> CompletedDistFrame {
        CompletedDistFrame {
            attab: Vec::new(),
            body: vec![
                TAG_SMALL_TUPLE_EXT,
                3,
                TAG_SMALL_INTEGER_EXT,
                DOP_LINK,
                TAG_SMALL_INTEGER_EXT,
                marker,
                TAG_SMALL_INTEGER_EXT,
                marker,
            ],
        }
    }

    fn peer(name: &str) -> NodeName {
        NodeName::parse(name).expect("valid node name")
    }

    fn altact_sig_frame(flags: u8) -> CompletedDistFrame {
        // `{37, Flags, FromPid, To}` with placeholder pid operands; the
        // classifier only reads the opcode and the Flags element.
        CompletedDistFrame {
            attab: Vec::new(),
            body: vec![
                TAG_SMALL_TUPLE_EXT,
                4,
                TAG_SMALL_INTEGER_EXT,
                DOP_ALTACT_SIG_SEND,
                TAG_SMALL_INTEGER_EXT,
                flags,
                TAG_SMALL_INTEGER_EXT,
                0,
                TAG_SMALL_INTEGER_EXT,
                1,
            ],
        }
    }

    #[test]
    fn altact_signal_send_classifies_by_its_exit_flag() {
        assert!(is_send_frame(&altact_sig_frame(0)));
        assert!(!is_send_frame(&altact_sig_frame(
            u8::try_from(ALTACT_FLG_EXIT).unwrap()
        )));
    }

    #[test]
    fn drop_discards_exact_count_and_preserves_controls() {
        let mut ctl = LinkFaultController::default();
        let a = peer("a@127.0.0.1");
        ctl.set(a.clone(), LinkFaultMode::Drop { remaining: 2 });

        let out = ctl.apply(
            &a,
            vec![send_frame(1), link_frame(9), send_frame(2), send_frame(3)],
        );
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].body, link_frame(9).body);
        assert_eq!(out[1].body, send_frame(3).body);
    }

    #[test]
    fn duplicate_doubles_exact_count_and_leaves_controls_single() {
        let mut ctl = LinkFaultController::default();
        let a = peer("a@127.0.0.1");
        ctl.set(a.clone(), LinkFaultMode::Duplicate { remaining: 1 });

        let out = ctl.apply(&a, vec![link_frame(7), send_frame(1), send_frame(2)]);
        assert_eq!(out.len(), 4);
        assert_eq!(out[0].body, link_frame(7).body);
        assert_eq!(out[1].body, send_frame(1).body);
        assert_eq!(out[2].body, send_frame(1).body);
        assert_eq!(out[3].body, send_frame(2).body);
    }

    #[test]
    fn reorder_reverses_each_window_while_controls_pass_immediately() {
        let mut ctl = LinkFaultController::default();
        let a = peer("a@127.0.0.1");
        ctl.set(
            a.clone(),
            LinkFaultMode::Reorder {
                window: 3,
                buffer: Vec::new(),
            },
        );

        let first = ctl.apply(&a, vec![send_frame(1), link_frame(8), send_frame(2)]);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].body, link_frame(8).body);

        let second = ctl.apply(&a, vec![send_frame(3)]);
        let markers: Vec<u8> = second.iter().map(|f| *f.body.last().unwrap()).collect();
        assert_eq!(markers, vec![3, 2, 1]);

        ctl.clear(&a);
        assert!(ctl.is_empty());
    }

    #[test]
    fn clear_discards_a_partially_buffered_reorder_window() {
        let mut ctl = LinkFaultController::default();
        let a = peer("a@127.0.0.1");
        ctl.set(
            a.clone(),
            LinkFaultMode::Reorder {
                window: 3,
                buffer: Vec::new(),
            },
        );

        // Two sends fill the reorder window partially; the link still passes.
        let out = ctl.apply(&a, vec![send_frame(1), link_frame(8), send_frame(2)]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].body, link_frame(8).body);

        // Clearing retires the buffered partial window: later sends pass through
        // immediately instead of completing the old window.
        ctl.clear(&a);
        let out = ctl.apply(&a, vec![send_frame(3), send_frame(4)]);
        let markers: Vec<u8> = out.iter().map(|f| *f.body.last().unwrap()).collect();
        assert_eq!(markers, vec![3, 4]);
    }
}
