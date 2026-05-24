//! `Anchor<A>` -- peer-side cleanup-on-disconnect handle.
//!
//! Owns the peer-side anchor pid, borrows the `Rpc` state machine and
//! `Adapter` for the lifetime of the install. The peer-side process is
//! the authoritative cleanup mechanism; this handle is the user-facing
//! API for `update` / `ping` / `cleanup_now`.

use std::time::{Duration, Instant};

use rizer_companion_beams::COMPANION_PROTOCOL_VSN;
use rizer_erldist::{DistEvent, DistMessage};
use rizer_etf::Term;
use rizer_rpc::{PendingId, Rpc, Status};
use rizer_symbols::{NodeName, Pid};

use rizer_erldist::Adapter;

use crate::decoding::{
    decode_cleanup_anchor, decode_dismiss_anchor, decode_install_anchor, decode_load_binary,
    decode_otp_release, decode_ping_anchor, decode_update_anchor, decode_version,
};
use crate::encoding::{
    args_cleanup_anchor, args_dismiss_anchor, args_install_anchor, args_load_binary,
    args_ping_anchor, args_system_info_otp_release, args_update_anchor, args_version,
};
use crate::error::{AnchorError, CompanionError, OrphanState};
use crate::types::CleanupAction;

/// Compile-time minimum acceptable companion protocol version.
///
/// Equals [`rizer_companion_beams::COMPANION_PROTOCOL_VSN`]; the bundled
/// blobs must speak this version or higher.
pub const MIN_COMPANION_VERSION: u32 = COMPANION_PROTOCOL_VSN;

/// Minimum sensible cleanup timeout for an anchor with `action_count`
/// registered actions.
///
/// The companion enforces a per-action 5 s cap plus a 1 s dispatch margin
/// (matching `ACTION_TIMEOUT_MS` and `DISPATCH_MARGIN_MS` in
/// `crates/rizer-companion-beams/companion/rizer_companion.erl`'s
/// `reply_timeout_for/1`). A caller-side timeout shorter than this
/// guarantees the caller times out before the companion can report
/// [`CompanionError::CleanupTimeoutStillRunning`], collapsing useful
/// recovery signal into a generic caller-side timeout.
///
/// [`Anchor::cleanup_now`] rejects timeouts shorter than this with
/// [`AnchorError::CleanupTimeoutTooShort`].
pub fn min_cleanup_timeout(action_count: usize) -> Duration {
    // Constants must match the companion's `ACTION_TIMEOUT_MS` and
    // `DISPATCH_MARGIN_MS`. Bumping either side without the other
    // breaks the size-correctly contract; the values are duplicated
    // here deliberately so the helper has no Erlang-side dependency.
    Duration::from_secs(5) * (action_count as u32) + Duration::from_secs(1)
}

// ---------------------------------------------------------------------------
// Anchor
// ---------------------------------------------------------------------------

/// A live anchor handle for a peer-side cleanup-on-disconnect process.
///
/// Constructed by [`Anchor::install`], which:
/// 1. Queries the peer's OTP major version.
/// 2. Picks the matching `.beam` from `rizer-companion-beams`.
/// 3. Loads it onto the peer via `code:load_binary/3`.
/// 4. Probes the companion version; aborts on mismatch.
/// 5. Calls `rizer_companion:install_anchor/2` and holds the returned pid.
///
/// `Drop` is fire-and-forget: it does not issue an RPC. The peer-side
/// anchor process owns the cleanup-on-disconnect contract.
pub struct Anchor<'a, A: Adapter> {
    rpc: &'a mut Rpc,
    adapter: &'a mut A,
    anchor_pid: Pid,
    // Number of cleanup actions currently registered on the peer-side anchor.
    // Starts at the install-time action count; updated by `update`. Used to
    // compute the scaled reply timeout in `cleanup_now` so that a large
    // action list does not false-timeout while the peer is still running.
    action_count: usize,
    // Retained so callers can inspect or for future discover-and-adopt.
    #[allow(dead_code)]
    local_node: NodeName,
}

impl<'a, A: Adapter> Anchor<'a, A> {
    /// Install an anchor on the peer.
    ///
    /// Steps (in order):
    /// 1. Query `erlang:system_info(otp_release)` to determine the peer's
    ///    OTP major.
    /// 2. Pick the matching `.beam` from `rizer-companion-beams`; surface
    ///    [`CompanionError::PeerOtpUnsupported`] if none matches.
    /// 3. Load the `.beam` via `code:load_binary/3`.
    /// 4. Probe `rizer_companion:version/0`; surface
    ///    [`CompanionError::CompanionVsnMismatch`] if below
    ///    [`MIN_COMPANION_VERSION`].
    /// 5. Call `rizer_companion:install_anchor/2`; return handle.
    ///
    /// If step 5's reply fails mid-flight (adapter closed, timeout),
    /// returns [`AnchorError::OrphanedInstall`] -- the peer-side process
    /// is alive and will run cleanup on disconnect.
    pub fn install(
        rpc: &'a mut Rpc,
        adapter: &'a mut A,
        local_node: NodeName,
        actions: Vec<CleanupAction>,
        timeout: Duration,
    ) -> Result<Self, AnchorError<A::Error>> {
        let action_count = actions.len();
        // Step 1: query OTP major version.
        let (pending_id, msg) = rpc.call(
            atom("erlang"),
            atom("system_info"),
            args_system_info_otp_release(),
        );
        send_msg(adapter, msg)?;
        let release_reply = drive_pending(adapter, rpc, pending_id, timeout)?;

        let beams = rizer_companion_beams::all();
        let supported_range = otp_range(beams);
        let otp_major = decode_otp_release(release_reply, supported_range)?;

        // Step 2: pick matching .beam.
        let companion_beam = rizer_companion_beams::for_otp_major(otp_major).ok_or_else(|| {
            AnchorError::Companion(CompanionError::PeerOtpUnsupported {
                saw: otp_major,
                range: supported_range,
            })
        })?;

        // Step 3: load the .beam onto the peer.
        let (pending_id, msg) = rpc.call(
            atom("code"),
            atom("load_binary"),
            args_load_binary(companion_beam.bytes),
        );
        send_msg(adapter, msg)?;
        let load_reply = drive_pending(adapter, rpc, pending_id, timeout)?;
        decode_load_binary(load_reply)?;

        // Step 4: probe companion version.
        let (pending_id, msg) = rpc.call(atom("rizer_companion"), atom("version"), args_version());
        send_msg(adapter, msg)?;
        let vsn_reply = drive_pending(adapter, rpc, pending_id, timeout)?;
        let peer_vsn: u32 = decode_version(vsn_reply)?;
        if peer_vsn < MIN_COMPANION_VERSION {
            return Err(AnchorError::Companion(
                CompanionError::CompanionVsnMismatch {
                    peer_vsn,
                    our_vsn: MIN_COMPANION_VERSION,
                },
            ));
        }

        // Step 5: install the anchor. This is the mid-install failure zone:
        // if the RPC has been sent but the reply does not arrive, the peer
        // has already spawned the anchor process.
        let (pending_id, msg) = rpc.call(
            atom("rizer_companion"),
            atom("install_anchor"),
            args_install_anchor(&local_node, actions),
        );
        send_msg(adapter, msg)?;

        // Drive the pending with orphan-aware error handling.
        let anchor_pid = drive_install_pending(adapter, rpc, pending_id, timeout)?;

        Ok(Self {
            rpc,
            adapter,
            anchor_pid,
            action_count,
            local_node,
        })
    }

    /// Replace the cleanup action list on the live anchor.
    pub fn update(
        &mut self,
        actions: Vec<CleanupAction>,
        timeout: Duration,
    ) -> Result<(), AnchorError<A::Error>> {
        let new_count = actions.len();
        let (pending_id, msg) = self.rpc.call(
            atom("rizer_companion"),
            atom("update_anchor"),
            args_update_anchor(&self.anchor_pid, actions),
        );
        send_msg(self.adapter, msg)?;
        let reply = drive_pending(self.adapter, self.rpc, pending_id, timeout)?;
        decode_update_anchor(reply)?;
        // Update the tracked count only after the peer acknowledges the new list.
        self.action_count = new_count;
        Ok(())
    }

    /// Verify the peer-side anchor process is alive.
    pub fn ping(&mut self, timeout: Duration) -> Result<(), AnchorError<A::Error>> {
        let (pending_id, msg) = self.rpc.call(
            atom("rizer_companion"),
            atom("ping_anchor"),
            args_ping_anchor(&self.anchor_pid),
        );
        send_msg(self.adapter, msg)?;
        let reply = drive_pending(self.adapter, self.rpc, pending_id, timeout)?;
        decode_ping_anchor(reply)
    }

    /// Run cleanup actions immediately and terminate the anchor process.
    ///
    /// Consumes `self`; the synchronous reply confirms the actions
    /// completed (or surfaces the typed error).
    ///
    /// On success (`Ok(())`) all actions ran. On
    /// [`CompanionError::CleanupFailed`] the peer ran all actions but one or
    /// more raised exceptions -- the caller should escalate. On
    /// [`CompanionError::CleanupTimeoutStillRunning`] the reply window expired
    /// before the anchor responded; the anchor may still be running actions on
    /// the peer and the caller should poll or retry.
    pub fn cleanup_now(self, timeout: Duration) -> Result<(), AnchorError<A::Error>> {
        let anchor_pid = self.anchor_pid.clone();
        let action_count = self.action_count;
        let minimum = min_cleanup_timeout(action_count);
        if timeout < minimum {
            return Err(AnchorError::CleanupTimeoutTooShort {
                action_count,
                provided: timeout,
                minimum,
            });
        }
        let args = args_cleanup_anchor(&anchor_pid, action_count)?;
        let (pending_id, msg) =
            self.rpc
                .call(atom("rizer_companion"), atom("cleanup_anchor"), args);
        send_msg(self.adapter, msg)?;
        let start = Instant::now();
        let reply = drive_pending(self.adapter, self.rpc, pending_id, timeout)?;
        let elapsed = start.elapsed();
        decode_cleanup_anchor(reply, elapsed)
    }

    /// Terminate the peer-side anchor WITHOUT running its actions.
    ///
    /// Consumes `self`; the synchronous reply confirms the anchor has
    /// exited without executing the registered cleanup actions.
    ///
    /// This is the graceful-completion counterpart to
    /// [`cleanup_now`](Self::cleanup_now) (which runs them). Use `dismiss`
    /// after a destructive operation succeeds and the revert anchor should
    /// NOT fire -- for example, after `supervisor:start_child` succeeds, call
    /// `dismiss` to keep the child rather than letting the revert run on
    /// caller-death. For symmetric verbs where the revert equals the
    /// completion (e.g. `sys:suspend` -> `resume`), `cleanup_now` already
    /// suffices: both the success path and the caller-death path run
    /// `resume`.
    pub fn dismiss(self, timeout: Duration) -> Result<(), AnchorError<A::Error>> {
        let anchor_pid = self.anchor_pid.clone();
        let (pending_id, msg) = self.rpc.call(
            atom("rizer_companion"),
            atom("dismiss_anchor"),
            args_dismiss_anchor(&anchor_pid),
        );
        send_msg(self.adapter, msg)?;
        let reply = drive_pending(self.adapter, self.rpc, pending_id, timeout)?;
        decode_dismiss_anchor(reply)
    }

    /// The peer-side anchor pid. Introspection only.
    pub fn anchor_pid(&self) -> &Pid {
        &self.anchor_pid
    }
}

impl<A: Adapter> Drop for Anchor<'_, A> {
    /// Best-effort fire-and-forget. Does not issue an RPC -- the peer-side
    /// anchor process owns the cleanup-on-disconnect contract. The Rust
    /// handle going out of scope does not by itself drop the dist channel;
    /// the consumer's connection lifecycle owns that.
    ///
    /// Consumers who care about cleanup errors call `cleanup_now()`.
    fn drop(&mut self) {
        // Nothing to do: the peer-side process monitors the dist channel
        // and runs actions on {nodedown, _}. Drop is documented as
        // fire-and-forget per scope doc Behavioural guarantee #3.
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn atom(s: &str) -> rizer_symbols::Atom {
    rizer_symbols::Atom::from_utf8(s.as_bytes()).expect("static atom fits OTP cap")
}

fn send_msg<A: Adapter>(adapter: &mut A, msg: DistMessage) -> Result<(), AnchorError<A::Error>> {
    adapter.send(msg).map_err(AnchorError::Adapter)
}

/// Drive a pending RPC to completion within `timeout`.
///
/// Returns:
/// - `Ok(Term)` on `Status::Ready`.
/// - `Err(AnchorError::Rpc(Status::Unknown))` when the dist channel
///   closes (`Status::Unknown` after `Closed` event).
/// - `Err(AnchorError::Rpc(Status::Pending))` on timeout (Status::Pending
///   when deadline expires).
fn drive_pending<A: Adapter>(
    adapter: &mut A,
    rpc: &mut Rpc,
    pending_id: PendingId,
    timeout: Duration,
) -> Result<Term, AnchorError<A::Error>> {
    // Plain (non-install) drive uses the shared loop; only the orphan-aware
    // `drive_install_pending` below keeps its own loop. The timeout and
    // node-down outcomes map back onto the `Rpc(Status::_)` shape this crate's
    // callers already match (Pending == budget elapsed, Unknown == channel
    // dropped); the typed adapter error is preserved unboxed.
    rizer_rpc_blocking::drive(adapter, rpc, pending_id, timeout).map_err(|e| match e {
        rizer_rpc_blocking::DriveError::Timeout => AnchorError::Rpc(Status::Pending),
        rizer_rpc_blocking::DriveError::NodeDown => AnchorError::Rpc(Status::Unknown),
        rizer_rpc_blocking::DriveError::Adapter(e) => AnchorError::Adapter(e),
    })
}

/// Drive the install_anchor pending with orphan-aware error semantics.
///
/// If the reply arrives, decode it normally. If the connection closes
/// (`Status::Unknown`) before the reply arrives, return
/// `OrphanedInstall { last_known_state: DisconnectFired }`. If the
/// receive times out, return `OrphanedInstall { last_known_state: Unknown }`.
///
/// Note on the `|`-joined match arm pitfall (AGENTS.md): the disconnect
/// and timeout paths are written as separate arms to avoid swallowing
/// real errors with a guard.
fn drive_install_pending<A: Adapter>(
    adapter: &mut A,
    rpc: &mut Rpc,
    pending_id: PendingId,
    timeout: Duration,
) -> Result<Pid, AnchorError<A::Error>> {
    let deadline = Instant::now() + timeout;
    loop {
        let now = Instant::now();
        let remaining = deadline.saturating_duration_since(now);
        if remaining.is_zero() {
            return Err(AnchorError::OrphanedInstall {
                last_known_state: OrphanState::Unknown,
            });
        }
        let events = match adapter.poll(remaining.min(Duration::from_millis(200))) {
            Ok(evs) => evs,
            Err(_e) => {
                // Adapter error during install -- treat as disconnect fired.
                return Err(AnchorError::OrphanedInstall {
                    last_known_state: OrphanState::DisconnectFired,
                });
            }
        };
        for ev in &events {
            rpc.on_event(ev);
        }
        // Drain auto-replies (e.g. MONITOR_P_EXIT { noproc } for peer
        // monitors against our synthesised self_pid; see Rpc::on_event).
        // On adapter-send failure during install we treat it the same as
        // an adapter poll failure above: disconnect fired.
        while let Some(out) = rpc.take_outbound() {
            if adapter.send(out).is_err() {
                return Err(AnchorError::OrphanedInstall {
                    last_known_state: OrphanState::DisconnectFired,
                });
            }
        }
        // Check if the connection was reported closed in this batch.
        let closed = events
            .iter()
            .any(|ev| matches!(ev, DistEvent::Closed { .. }));
        match rpc.poll(pending_id) {
            Status::Ready(reply) => {
                // Happy path: reply arrived -- decode it.
                return decode_install_anchor(reply);
            }
            Status::Unknown => {
                // Connection dropped before reply arrived.
                return Err(AnchorError::OrphanedInstall {
                    last_known_state: OrphanState::DisconnectFired,
                });
            }
            Status::Pending => {
                if closed {
                    // Closed event landed but Rpc::poll still shows Pending
                    // (the on_event callback may have cleared pending entries
                    // already, but poll returned Pending meaning the entry is
                    // gone). Treat as disconnect.
                    return Err(AnchorError::OrphanedInstall {
                        last_known_state: OrphanState::DisconnectFired,
                    });
                }
                if Instant::now() >= deadline {
                    return Err(AnchorError::OrphanedInstall {
                        last_known_state: OrphanState::Unknown,
                    });
                }
            }
        }
    }
}

/// Compute the (min, max) OTP major range from the bundled beams slice.
fn otp_range(beams: &[rizer_companion_beams::CompanionBeam]) -> (u32, u32) {
    let min = beams.iter().map(|b| b.otp_major).min().unwrap_or(0);
    let max = beams.iter().map(|b| b.otp_major).max().unwrap_or(0);
    (min, max)
}
