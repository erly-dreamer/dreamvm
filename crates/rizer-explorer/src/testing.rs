//! Test helpers for `rizer-explorer`.
//!
//! `FakeAdapter` implements `rizer_cluster::Adapter` with scripted replies so
//! dispatch-layer unit tests can drive `Session` without a real OTP node.
//!
//! Available when `cfg(any(test, feature = "test-helpers"))`.

use std::time::Duration;

use rizer_cluster::Adapter;
use rizer_erldist::{DistEvent, DistMessage};
use rizer_etf::Term;
use rizer_symbols::Ref;

/// An `Adapter` implementation that intercepts outgoing RPC calls and
/// returns pre-scripted reply terms wrapped in the correct OTP reply
/// envelope (`{[alias|Ref], Term}`).
///
/// The adapter is intentionally minimal: `send` captures the alias-ref from
/// the request envelope; `poll` drains one scripted reply at a time, wrapped
/// with the captured alias so the `Rpc` state machine recognises it.
///
/// # How OTP reply envelope works
///
/// `rizer-rpc::Rpc::call` builds a RegSend whose message body has the shape:
/// ```text
/// {'$gen_call', {SelfPid, [alias | AliasRef]}, {call, M, F, A, GLeader}}
/// ```
///
/// The reply from the remote node is expected as:
/// ```text
/// AliasSend { alias: AliasRef, message: {[alias | AliasRef], ReplyTerm} }
/// ```
/// (or the legacy `Send` shape with the same message body).
///
/// `FakeAdapter::send` extracts `AliasRef` from the request body and stores
/// it. `poll` then constructs the `AliasSend` shape using the scripted reply
/// term so `Rpc::on_event` matches it correctly.
pub struct FakeAdapter {
    /// Scripted reply terms to return, stored in reverse order (pop from back).
    replies: Vec<Term>,
    /// The alias reference extracted from the last sent request.
    captured_alias: Option<Ref>,
    /// The local pid extracted from the last sent request (used as `from`).
    captured_pid: Option<rizer_symbols::Pid>,
    /// When `Some`, the adapter records exactly one outgoing send and then
    /// emits `DistEvent::Closed` on the next `poll`. The bool inside tracks
    /// whether the close event has been emitted (`true` once emitted;
    /// subsequent polls return `Ok(vec![])`).
    drop_after_send: Option<bool>,
}

impl FakeAdapter {
    /// Construct a `FakeAdapter` with the given scripted reply terms.
    ///
    /// Replies are returned in the order provided.
    pub fn new(replies: Vec<Term>) -> Self {
        Self {
            replies: replies.into_iter().rev().collect(),
            captured_alias: None,
            captured_pid: None,
            drop_after_send: None,
        }
    }

    /// Construct a `FakeAdapter` that records one outgoing send and then
    /// emits [`DistEvent::Closed`] on the next `poll`, modelling a dist
    /// channel closing mid-RPC. Used to exercise the
    /// `Status::Unknown -> SessionError::NodeDown` routing path in
    /// `Session::drive` without a real OTP node.
    ///
    /// Mirrors the harness's `MockAdapter::dropping_after_send` for the
    /// `rizer_erldist_blocking::Adapter` trait family.
    pub fn dropping_after_send() -> Self {
        Self {
            replies: Vec::new(),
            captured_alias: None,
            captured_pid: None,
            drop_after_send: Some(false),
        }
    }
}

impl Adapter for FakeAdapter {
    type Error = std::convert::Infallible;

    fn send(&mut self, msg: DistMessage) -> Result<(), Self::Error> {
        // Extract the alias-ref from the `$gen_call` envelope.
        // Shape: RegSend { from, to_name: rex,
        //   message: {'$gen_call', {SelfPid, [alias|AliasRef]}, _} }
        if let DistMessage::RegSend { from, message, .. } = &msg
            && let Term::Tuple(elems) = message
            && elems.len() == 3
        {
            // elems[1] is {SelfPid, [alias|AliasRef]}
            if let Term::Tuple(from_alias) = &elems[1]
                && from_alias.len() == 2
                && let Term::List { tail, .. } = &from_alias[1]
                && let Term::Reference(r) = tail.as_ref()
            {
                self.captured_alias = Some(r.clone());
            }
            self.captured_pid = Some(from.clone());
        }
        Ok(())
    }

    fn poll(&mut self, _timeout: Duration) -> Result<Vec<DistEvent>, Self::Error> {
        // dropping_after_send mode: once a send has been recorded
        // (captured_pid is `Some`), emit `DistEvent::Closed` exactly
        // once; subsequent polls return empty (channel "closed").
        if let Some(emitted) = self.drop_after_send.as_mut() {
            if !*emitted && self.captured_pid.is_some() {
                *emitted = true;
                return Ok(vec![DistEvent::Closed]);
            }
            return Ok(Vec::new());
        }
        let reply_term = match self.replies.pop() {
            Some(t) => t,
            None => return Ok(Vec::new()),
        };

        let alias = match &self.captured_alias {
            Some(r) => r.clone(),
            // No alias captured yet (send not called): return empty so the
            // session's drive loop can make progress on the next poll.
            None => return Ok(Vec::new()),
        };

        // Construct `{[alias|AliasRef], ReplyTerm}` as the message body.
        let alias_list = Term::List {
            elements: vec![Term::Atom(
                rizer_symbols::Atom::from_utf8(b"alias").expect("known atom"),
            )],
            tail: Box::new(Term::Reference(alias.clone())),
        };
        let message = Term::Tuple(vec![alias_list, reply_term]);

        let dist_pid = self.captured_pid.clone().unwrap_or_else(|| {
            let node = rizer_symbols::Atom::from_utf8(b"fake@host").expect("known atom");
            rizer_symbols::Pid::new(node, 0, 0, 1)
        });

        let event = DistEvent::Message(DistMessage::AliasSend {
            from: dist_pid,
            alias,
            message,
        });
        Ok(vec![event])
    }
}
