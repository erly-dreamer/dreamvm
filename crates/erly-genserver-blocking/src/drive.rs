//! The concrete blocking drive loop for `erly-genserver-blocking`.
//!
//! [`run_drive_loop`] is the concrete blocking convenience driver: it owns
//! the wait (`Mailbox::recv`) against `erly-node-blocking`'s concrete `Node`,
//! converting each `MailboxEvent` into a `SubstrateEvent` and threading it
//! through the substrate-neutral [`dispatch_event`] + [`apply_outcome`] from
//! `erly-genserver-core`. A foreign substrate writes its own loop over those
//! two generic functions; only the waiting differs.

use std::time::Duration;

use erly_node_blocking::{Mailbox, MailboxError, Node};
use erly_node_substrate::SubstrateEvent;

use erly_genserver_core::{ApplyResult, GenServer, apply_outcome, dispatch_event};

/// How long the drive loop blocks waiting for a mailbox message.
const RECV_TIMEOUT: Duration = Duration::from_millis(10);

/// Drive a gen_server mailbox loop to completion on a concrete `Node`.
///
/// The **blocking convenience driver**: it owns the wait. Internally it
/// converts each concrete `MailboxEvent` into a [`SubstrateEvent`] and threads
/// it through the substrate-neutral [`dispatch_event`] + [`apply_outcome`]. A
/// foreign substrate (DREAM) writes its own loop over those two generic
/// functions -- producing `SubstrateEvent`s by yielding on its own scheduler
/// rather than blocking on `Mailbox::recv` -- and reuses the gen_server
/// callback model unchanged.
///
/// - `node`: the concrete `Node` used to send gen_call and sys replies. Must
///   be on the same thread as the `Node` owner.
/// - `mailbox`: the hosted pid's mailbox from [`spawn_genserver`](crate::spawn_genserver).
/// - `state`: the initial state produced by the caller's `G::init`.
///
/// Returns when a `Stop` callback variant fires or the mailbox is killed.
pub fn run_drive_loop<G: GenServer>(node: &mut Node, mailbox: &mut Mailbox, mut state: G::State) {
    loop {
        match mailbox.recv(RECV_TIMEOUT) {
            Err(MailboxError::Killed { reason }) => {
                // OTP's gen_server passes the parent EXIT signal's actual
                // reason verbatim to `terminate` (gen_server.erl:2377-2379:
                // `{'EXIT',Parent,Reason} -> terminate(..., Reason, ...)`).
                // `MailboxError::Killed` carries the real exit reason
                // (`shutdown`, `killed`, or a crash term); forward it rather
                // than synthesising `normal`.
                G::terminate(reason, state);
                return;
            }
            Ok(None) => continue,
            Ok(Some(event)) => {
                let outcome = dispatch_event::<G>(SubstrateEvent::from(event), state);
                match apply_outcome::<G::State, Node>(node, outcome) {
                    ApplyResult::Continue(next) => state = next,
                    ApplyResult::Stop { reason, state } => {
                        G::terminate(reason, state);
                        return;
                    }
                }
            }
        }
    }
}
