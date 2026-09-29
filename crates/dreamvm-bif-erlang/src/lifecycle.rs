//! Lifecycle BIFs: `erlang:halt/{0,1,2}`, `erlang:disconnect_node/1`,
//! `erlang:set_cookie/{1,2}`, `erlang:get_cookie/{0,1}`.
//!
//! Also hosts the per-VM cookie registry consulted by `get_cookie` and
//! written by `set_cookie`.
//!
//! ## halt semantics
//!
//! OTP's `halt` bypasses all catch frames and does not run the `init:stop`
//! application-shutdown walk.
//!
//! The `flush` option is honoured: `flush=true` (the default for `halt/0`,
//! `halt/1`-integer, and `halt/2` unless `{flush,false}` is given) drains
//! pending io before the OS exit; `flush=false` exits immediately with no drain.
//!
//! DREAM honours flush by routing the flush=true integer-status path through
//! the scheduler's halt-drain (the same `SchedulerIo::pending_halt` channel
//! `init:stop` uses, but without the application-shutdown walk). The intercept
//! lives in `dreamvm-interp`'s `dispatch_erlang_runtime_bif` because only the
//! interpreter holds the `ProcessBifCtx::halt_request` handle to the scheduler.
//! These BIF bodies remain the immediate-exit fallthrough: they are reached for
//! `flush=false`, `abort`, the slogan form, and any off-slot caller (e.g. the
//! daemon) that has no scheduler drain to arm.
//!
//! ## disconnect_node
//!
//! OTP's `erlang:disconnect_node/1` delegates to `net_kernel:disconnect/1`.
//! DREAM has no `net_kernel`; the BIF reads the daemon-maintained node pool
//! snapshot for the `false` (not-connected) case and queues the disconnect for
//! the event loop. Self-disconnect and non-distributed returns `ignored`.
//!
//! ## set_cookie / get_cookie
//!
//! OTP's `erlang:set_cookie/{1,2}` and `erlang:get_cookie/{0,1}` delegate to
//! `auth:set_cookie` and `auth:get_cookie`. DREAM has no running `auth`
//! gen_server; instead these BIFs write and read a per-VM cookie store (a
//! `RwLock<CookieStore>` in a `OnceLock`).
//!
//! ## Cookie store design
//!
//! OTP's `auth` tracks a default cookie (applies to all nodes without an
//! explicit entry) and per-node overrides. DREAM mirrors this:
//!
//! - `DEFAULT_COOKIE`: the VM-wide default, read by `get_cookie/0` and
//!   written by `set_cookie/1`.
//! - `PER_NODE`: a `HashMap<atom_str, cookie_str>` for per-node overrides,
//!   written by `set_cookie/2` and read by `get_cookie/1`.
//!
//! The cookie values are stored as `String`; BIFs round-trip them through
//! atom intern to produce `Term::atom(...)`.
//!
//! ## Zero-length cookie
//!
//! An empty-string cookie is a security hazard for distributed nodes.
//! `set_cookie/1` with an empty-string atom logs a warning.  The
//! daemon's boot path also warns when no cookie is configured and
//! `~/.erlang.cookie` is absent (see `dreamvm-cli::daemon_cmd`).
//!
//! ## Node pool store
//!
//! `erlang:nodes/{0,1,2}` need to enumerate connected peers by visibility
//! category (`visible`, `hidden`, `connected`, `this`, `known`).  The BIF
//! layer (layer 6) has no direct access to the distribution pool which lives
//! in `dreamvm-node` (layer 9).  Instead, the daemon pushes a snapshot after
//! each `poll_all` cycle via [`update_node_pool_on`]. The BIFs read from the
//! snapshot.  This mirrors the OTP `net_kernel` `connections` ETS table
//! that `nodes/1` is implemented against; DREAM's approximation is eventually-
//! consistent within one poll cycle (50ms window) rather than strictly
//! synchronous.
//!
//! ## Node flags store
//!
//! `erlang:set_node_flag/2` and `erlang:get_node_flag/1` let callers control
//! two node-level distribution flags:
//!
//! - `hidden`: when `true`, this node does not advertise `DFLAG_PUBLISHED`;
//!   peers do not list it in their `nodes/0` output.  Build tools (rebar3 ct,
//!   ExUnit distributed) set this to avoid polluting the visible-node list.
//!   Note: `erlang:set_node_flag/2` is not present in OTP 29; DREAM provides
//!   it as an extension for tooling compatibility.
//! - `listen`: when `false`, stop accepting new inbound distribution
//!   connections (existing connections persist).  The daemon drains the flag
//!   change queue via [`drain_node_flag_changes_on`] and calls
//!   `DreamNode::stop_listening`.
//!
//! The flag changes are queued (via the same pattern as `disconnect_node/1`)
//! for the daemon's event loop to process.

use std::sync::{Mutex, OnceLock};

use dreamvm_bif_macro::bif;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{BifArgs, ExceptionSpec, NativeCall, TermIntegerSignMagnitude};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{Class, ResumeContext, ResumeDisposition, ResumeFailure, ResumeRecipe};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::{Exception, NativeOutcome};
pub use dreamvm_resources::net_ticktime::{
    NetTicktimeReply, NetTicktimeReq, NetTicktimeSnapshot, NetTicktimeState,
};
use dreamvm_term::Pid;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{RegionSetListItem, RegionSetListVisit, RegionSetNumber, RegionSetTermRef};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{ReprView, Term};

use crate::vm_registries::current_or_fallback;

// ---------------------------------------------------------------------------
// Cookie store (task #39a -- per-VM)
// ---------------------------------------------------------------------------
//
// The cookie store lives on the per-VM [`crate::vm_registries::VmRegistries`]
// state installed by the Scheduler at slot start. Off-slot daemon seeds and
// unit tests fall back to a process-wide singleton through
// [`current_or_fallback`]; cross-VM isolation is preserved because each
// Scheduler installs its own `Arc<VmRegistries>` per slot.

/// Initialise the cookie store's default cookie on the given per-VM
/// registry.
///
/// Called by the daemon boot path to seed the cookie from `-setcookie`
/// or `~/.erlang.cookie` before any BEAM code runs. Silently overwrites
/// any prior value; the daemon calls this at most once per VM.
///
/// Task #39a: takes an explicit `&Arc<VmRegistries>` so a two-VM test
/// (or future multi-tenant tooling) can seed each VM independently. The
/// daemon retrieves the Arc via `Scheduler::vm_registries()`.
pub fn seed_default_cookie(vm: &std::sync::Arc<crate::vm_registries::VmRegistries>, cookie: &str) {
    if let Ok(mut store) = vm.cookies.write() {
        store.default_cookie = cookie.to_owned();
    }
}

/// Read the current default cookie.
///
/// Returns an empty string when the store has not been seeded.
pub fn get_default_cookie() -> String {
    let vm = current_or_fallback();
    vm.cookies
        .read()
        .map(|s| s.default_cookie.clone())
        .unwrap_or_default()
}

/// Read the default cookie from a specific VM's store.
///
/// The companion read for [`seed_default_cookie`]: where [`get_default_cookie`]
/// resolves the thread-current VM (correct for BEAM-side reads), this reads the
/// store of the `vm` handed in. Used by the on-demand `net_kernel:start`
/// distribution bring-up, which runs on the boot-pump thread where the
/// thread-current VM is not reliably the scheduler's, so it must read the
/// scheduler's `Arc<VmRegistries>` directly. Returns an empty string when the
/// store has not been seeded.
pub fn get_default_cookie_for(vm: &std::sync::Arc<crate::vm_registries::VmRegistries>) -> String {
    vm.cookies
        .read()
        .map(|s| s.default_cookie.clone())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Node pool store (for erlang:nodes/{0,1,2})
// ---------------------------------------------------------------------------

/// Snapshot of connected peers, split by visibility category, with connection
/// IDs and exact peer creations.
///
/// The daemon pushes an updated snapshot after each `DreamNode::poll_all`
/// cycle via [`update_node_pool_on`]. The `nodes/{0,1,2}` BIFs read from here.
/// Lives per-VM on [`VmRegistries::node_pool`].
#[derive(Default, Clone)]
pub(crate) struct NodePoolView {
    /// Peers that negotiated `DFLAG_PUBLISHED` (visible in `nodes/0`).
    /// Each entry is `(node_name, connection_id)`.
    pub visible: Vec<(String, u64)>,
    /// Peers that did NOT negotiate `DFLAG_PUBLISHED` (hidden nodes).
    /// Each entry is `(node_name, connection_id)`.
    pub hidden: Vec<(String, u64)>,
    /// Exact creation advertised by each currently connected peer.
    ///
    /// This is the BIF-layer mirror of the live distribution entry's
    /// `creation`. Text identity parsers use it only after confirming the
    /// channel names a peer in `visible` or `hidden`.
    pub creations: std::collections::HashMap<String, u32>,
}

/// Push a new connected-peer snapshot from the daemon.
///
/// Called by `dreamvm-cli::daemon_cmd` after each `DreamNode::poll_all` to
/// keep the BIF layer's view of connected peers up to date. The snapshot is a
/// split of the pool into visible (`DFLAG_PUBLISHED` negotiated) and hidden
/// (not negotiated), with each physical connection's `connection_id` and the
/// peer creation advertised by its successful handshake
/// (`erts_find_or_insert_dist_entry` analogue).
///
/// Routes through [`current_or_fallback`]: the scheduler slot has the daemon's
/// `Arc<VmRegistries>` installed, so on-slot writes land in the same store BIFs
/// read. The daemon itself runs off-slot on its own thread (where `CURRENT_VM`
/// is not installed) and must use [`update_node_pool_on`] with the scheduler's
/// explicit `Arc` -- otherwise the push lands in the fallback rather than the
/// scheduler's registries. OTP analogue: the `connections` ETS table in
/// `net_kernel` is kept up-to-date in real time; DREAM approximates this with a
/// ~50ms poll-cycle push.
pub fn update_node_pool(visible: Vec<(String, u64, u32)>, hidden: Vec<(String, u64, u32)>) {
    update_node_pool_on(&current_or_fallback(), visible, hidden);
}

/// Per-VM variant for the daemon's off-slot push.
///
/// The daemon drives distribution on its own thread where `CURRENT_VM` is not
/// installed; [`current_or_fallback`] would resolve to the process-wide
/// fallback rather than the scheduler's registries (a fresh `Arc<VmRegistries>`
/// owned by the `Scheduler`, distinct from the fallback). Passing the
/// scheduler's `Arc` explicitly keeps the push and the on-slot BIF reads
/// consistent. Mirrors the `seed_default_cookie(&Arc<VmRegistries>, ...)`
/// daemon-seed pattern.
pub fn update_node_pool_on(
    vm: &std::sync::Arc<crate::vm_registries::VmRegistries>,
    visible: Vec<(String, u64, u32)>,
    hidden: Vec<(String, u64, u32)>,
) {
    if let Ok(mut view) = vm.node_pool.write() {
        view.creations.clear();
        view.creations.extend(
            visible
                .iter()
                .chain(&hidden)
                .map(|(name, _, creation)| (name.clone(), *creation)),
        );
        view.visible = visible
            .into_iter()
            .map(|(name, connection_id, _)| (name, connection_id))
            .collect();
        view.hidden = hidden
            .into_iter()
            .map(|(name, connection_id, _)| (name, connection_id))
            .collect();
    }
}

/// The current connected-node snapshot (visible + hidden names), for the native
/// `Env::monitor_nodes` verb (v0.8 C7).
///
/// The same eventually-consistent VM node pool `erlang:nodes(connected)` reads,
/// pushed by the daemon after each `poll_all` cycle. Empty on a non-distributed
/// / escript VM. `dreamvm-interp`'s `ProcessImpl::monitor_nodes` calls this
/// (interp -> bif-erlang is an allowed dep) rather than re-plumbing the pool
/// through a scheduler context slot.
pub fn connected_node_names() -> Vec<String> {
    let mut names = read_visible_peers_bif();
    names.extend(read_hidden_peers_bif());
    names
}

/// Read the current visible-peer snapshot (names only, for use by BIF implementations).
pub(crate) fn read_visible_peers_bif() -> Vec<String> {
    current_or_fallback()
        .node_pool
        .read()
        .map(|v| v.visible.iter().map(|(n, _)| n.clone()).collect())
        .unwrap_or_default()
}

/// Read the current hidden-peer snapshot (names only, for use by BIF implementations).
pub(crate) fn read_hidden_peers_bif() -> Vec<String> {
    current_or_fallback()
        .node_pool
        .read()
        .map(|v| v.hidden.iter().map(|(n, _)| n.clone()).collect())
        .unwrap_or_default()
}

/// Whether `node_name` is currently in this VM's connection pool snapshot
/// (visible or hidden).
///
/// The same eventually-consistent store `erlang:nodes/{0,1,2}` and
/// `disconnect_node/1` read, pushed by the daemon after each `poll_all` cycle.
/// On a non-distributed / escript VM the pool is always empty, so this is always
/// `false` -- which is exactly what a cross-node `spawn_request` /
/// `dist_spawn_request` needs to short-circuit to an immediate `noconnection`
/// reply rather than queueing a pending request the (absent) daemon never drains.
pub(crate) fn is_node_connected_bif(node_name: &str) -> bool {
    read_visible_peers_bif().iter().any(|n| n == node_name)
        || read_hidden_peers_bif().iter().any(|n| n == node_name)
}

/// Resolve the exact creation of a currently connected peer.
///
/// OTP's `list_to_pid/1`, `list_to_port/1`, and `list_to_ref/1` accept a
/// non-local channel only when `erts_channel_no_to_dist_entry` finds a live
/// distribution entry (`dep->cid` is not `nil`), then stamp the resulting
/// external identity with `dep->creation`. The daemon's per-VM node-pool
/// snapshot is DREAM's corresponding authority: an interned atom by itself is
/// deliberately insufficient.
pub(crate) fn connected_peer_creation_bif(node_name: &str) -> Option<u32> {
    current_or_fallback()
        .node_pool
        .read()
        .ok()
        .and_then(|view| {
            let connected = view.visible.iter().any(|(name, _)| name == node_name)
                || view.hidden.iter().any(|(name, _)| name == node_name);
            if connected {
                view.creations.get(node_name).copied()
            } else {
                None
            }
        })
}

/// Read the current visible-peer snapshot with connection IDs (for `nodes/2`).
pub(crate) fn read_visible_peers_with_ids_bif() -> Vec<(String, u64)> {
    current_or_fallback()
        .node_pool
        .read()
        .map(|v| v.visible.clone())
        .unwrap_or_default()
}

/// Read the current hidden-peer snapshot with connection IDs (for `nodes/2`).
pub(crate) fn read_hidden_peers_with_ids_bif() -> Vec<(String, u64)> {
    current_or_fallback()
        .node_pool
        .read()
        .map(|v| v.hidden.clone())
        .unwrap_or_default()
}

/// A connected-peer snapshot for the ERTS break-menu `d` (distribution) dump.
///
/// The visible / hidden peer split each host currently holds, with per-peer
/// `connection_id`s, exactly as the daemon last pushed via [`update_node_pool`]
/// -- the same store `erlang:nodes/{0,1,2}` read from, so the two never diverge.
#[derive(Debug, Default, Clone)]
pub struct ConnectedPeers {
    /// Peers that negotiated `DFLAG_PUBLISHED` (the `nodes/0` set). Each entry
    /// is `(node_name, connection_id)`.
    pub visible: Vec<(String, u64)>,
    /// Peers that did NOT negotiate `DFLAG_PUBLISHED` (hidden nodes). Each entry
    /// is `(node_name, connection_id)`.
    pub hidden: Vec<(String, u64)>,
}

/// Snapshot the connected-peer pool for the break-menu distribution render.
///
/// This is the layer-clean read hatch the scheduler's break-info renderer uses
/// for the `d` key: the connected-node and dist-entry table is owned by the
/// daemon-loop `DreamNode` (`dreamvm-node`, a higher layer the scheduler thread
/// cannot depend on), but the daemon already mirrors it into this per-VM pool
/// store after every `poll_all` cycle so `erlang:nodes/{0,1,2}` can answer
/// BEAM-side. `dreamvm_sched` already depends on this crate, so it reads the
/// mirror here rather than routing a redundant query back to the daemon, and it
/// is single-sourced with `nodes/0` by construction. On a non-distributed or
/// escript VM the pool is empty, so both vectors are empty.
///
/// Routes through [`current_or_fallback`]. The break-menu renderer in
/// `dreamvm-sched` runs on the scheduler thread and may fire outside a normal
/// dispatch slot (signal interrupt between slots), where `CURRENT_VM` is not
/// installed; that caller uses [`connected_peers_snapshot_on`] with the
/// scheduler's own `Arc<VmRegistries>` so it reads the same store the daemon
/// pushes via [`update_node_pool_on`].
pub fn connected_peers_snapshot() -> ConnectedPeers {
    connected_peers_snapshot_on(&current_or_fallback())
}

/// Per-VM variant for callers that hold an explicit `&Arc<VmRegistries>`,
/// notably the break-menu renderer in `dreamvm-sched`, which runs on the
/// scheduler thread outside a dispatch slot (where `CURRENT_VM` is not
/// installed). Mirrors the `get_system_monitor_snapshot_on` /
/// `msacc::is_enabled_on` pattern for post-slot per-VM reads.
pub fn connected_peers_snapshot_on(vm: &crate::vm_registries::VmRegistries) -> ConnectedPeers {
    let guard = vm.node_pool.read().unwrap_or_else(|e| e.into_inner());
    ConnectedPeers {
        visible: guard.visible.clone(),
        hidden: guard.hidden.clone(),
    }
}

/// Return the local node as a `Term::atom`.
///
/// Returns the live node atom when one has been seeded (distributed node);
/// falls back to `nonode@nohost` for non-distributed nodes. Used by
/// `nodes(this)` and `nodes(known)` in the BIF layer.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn local_node_term() -> dreamvm_term::Term {
    use dreamvm_term::Term;
    if let Some(a) = live_node_atom() {
        Term::atom(a)
    } else {
        static NONODE: std::sync::OnceLock<erly_symbols::Atom> = std::sync::OnceLock::new();
        let a = NONODE
            .get_or_init(|| {
                erly_symbols::Atom::from_utf8(b"nonode@nohost")
                    .expect("nonode@nohost is valid atom")
            })
            .clone();
        Term::atom(a)
    }
}

// ---------------------------------------------------------------------------
// Node flags store (for erlang:set_node_flag/2, erlang:get_node_flag/1)
// ---------------------------------------------------------------------------

/// A pending node-flag change queued by `set_node_flag/2`.
///
/// The daemon's event loop drains these via [`drain_node_flag_changes_on`] and
/// applies each to the live `DreamNode`.
#[derive(Debug, Clone)]
pub enum NodeFlagChange {
    /// Set the `hidden` flag: when `true`, this node does not advertise
    /// `DFLAG_PUBLISHED` to new peers.
    Hidden(bool),
    /// Set the `listen` flag: when `false`, the daemon stops accepting new
    /// inbound distribution connections.
    Listen(bool),
}

/// Current node flag values (mirror of what was last set). Lives per-VM on
/// [`VmRegistries::node_flags`].
#[derive(Clone)]
pub(crate) struct NodeFlags {
    pub hidden: bool,
    pub listen: bool,
}

impl Default for NodeFlags {
    fn default() -> Self {
        // Defaults: not hidden, listening (the normal published-node posture).
        NodeFlags {
            hidden: false,
            listen: true,
        }
    }
}

/// Drain standalone-test node-flag changes without constructing a scheduler.
/// Runtime distribution loops use [`drain_node_flag_changes_on`] with their
/// explicit VM handle.
#[cfg(test)]
fn drain_node_flag_changes() -> Vec<NodeFlagChange> {
    drain_node_flag_changes_on(&current_or_fallback())
}

/// Per-VM variant for the daemon's off-slot drain. See
/// [`update_node_pool_on`] for why the daemon passes the scheduler's explicit
/// `Arc<VmRegistries>` rather than going through `current_or_fallback`.
pub fn drain_node_flag_changes_on(
    vm: &std::sync::Arc<crate::vm_registries::VmRegistries>,
) -> Vec<NodeFlagChange> {
    if let Ok(mut q) = vm.node_flag_queue.lock() {
        std::mem::take(&mut *q)
    } else {
        Vec::new()
    }
}

// ---------------------------------------------------------------------------
// Atom helpers
// ---------------------------------------------------------------------------

#[inline]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn atom_true() -> Term {
    static TRUE: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let a = TRUE
        .get_or_init(|| erly_symbols::Atom::from_utf8(b"true").expect("true is valid atom"))
        .clone();
    Term::atom(a)
}

#[inline]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn atom(s: &'static [u8]) -> Term {
    // Caller is responsible for passing a valid atom byte string.
    Term::atom(erly_symbols::Atom::from_utf8(s).expect("static atom is valid"))
}

// ---------------------------------------------------------------------------
// erlang:halt/{0,1,2} -- supporting types and helpers
// ---------------------------------------------------------------------------

/// The action to take when a halt BIF call is validated.
///
/// Separates *validation* from *execution* so unit tests can exercise the
/// argument-parsing logic without terminating the process.
///
/// Produced by [`parse_halt_status`]; consumed by the BIF bodies.
///
/// `pub` so the interpreter's `erlang:halt` intercept (layer 7) can reuse the
/// same OTP-faithful argument validation before deciding whether to route the
/// halt through the scheduler's halt-drain (flush=true) or exit immediately
/// (flush=false / `abort` / slogan).
#[derive(Debug, PartialEq)]
pub enum HaltAction {
    /// Exit the OS process. Code is already masked to the `i32` range.
    ExitCode(i32),
    /// Abort the OS process (atom `abort`).
    Abort,
    /// Print slogan to stderr and exit with code 1 (charlist form).
    ///
    /// Per OTP `bif.c:4376`: the crash-dump slogan form calls
    /// `erts_exit(ERTS_DUMP_EXIT, ...)` which exits with 1 after writing a
    /// crash dump. DREAM has no crash-dump writer; we log and exit(1).
    SloganExit(String),
}

/// OTP's selected halt argument failure, before any VM-wide effect is armed.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectedHaltParseError {
    BadOptions,
    BadStatus,
    Projection,
}

/// Parse the C BIF's option list before reading the status argument.
///
/// `bif.c::halt_2` accepts `flush_timeout` through `term_to_Uint32`. On
/// 64-bit OTP that accepts every nonnegative small, truncating to 32 bits,
/// and rejects bignums and `infinity`.
#[cfg(feature = "term-heap-kernel-migration")]
pub fn parse_selected_halt_options(
    options: RegionSetTermRef<'_>,
) -> Result<bool, SelectedHaltParseError> {
    let mut flush = true;
    let mut failure = None;
    let visit = options
        .visit_list(usize::MAX, |item| {
            let RegionSetListItem::Element(option) = item else {
                failure = Some(SelectedHaltParseError::BadOptions);
                return false;
            };
            let parsed = (|| {
                if option.tuple_arity().map_err(|_| SelectedHaltParseError::Projection)? != Some(2) {
                    return Err(SelectedHaltParseError::BadOptions);
                }
                let key = option
                    .with_tuple_element(0, |key| {
                        if key.atom_name_is("flush")? {
                            Ok(0_u8)
                        } else if key.atom_name_is("flush_timeout")? {
                            Ok(1_u8)
                        } else {
                            Ok(2_u8)
                        }
                    })
                    .map_err(|_| SelectedHaltParseError::Projection)?
                    .ok_or(SelectedHaltParseError::Projection)?
                    .map_err(|_| SelectedHaltParseError::Projection)?;
                match key {
                    0 => {
                        let value = option
                            .with_tuple_element(1, |value| {
                                if value.atom_name_is("true")? {
                                    Ok(Some(true))
                                } else if value.atom_name_is("false")? {
                                    Ok(Some(false))
                                } else {
                                    Ok(None)
                                }
                            })
                            .map_err(|_| SelectedHaltParseError::Projection)?
                            .ok_or(SelectedHaltParseError::Projection)?
                            .map_err(|_| SelectedHaltParseError::Projection)?
                            .ok_or(SelectedHaltParseError::BadOptions)?;
                        flush = value;
                    }
                    1 => {
                        let value = option
                            .with_tuple_element(1, |value| {
                                if cfg!(target_pointer_width = "64") {
                                    Ok(value.as_small().is_some_and(|number| number >= 0))
                                } else {
                                    Ok(matches!(
                                        value.integer_sign_magnitude()?,
                                        dreamvm_term::RegionSetIntegerSignMagnitude::Nonnegative(number)
                                            if number <= u64::from(u32::MAX)
                                    ))
                                }
                            })
                            .map_err(|_| SelectedHaltParseError::Projection)?
                            .ok_or(SelectedHaltParseError::Projection)?
                            .map_err(|_| SelectedHaltParseError::Projection)?;
                        if !value {
                            return Err(SelectedHaltParseError::BadOptions);
                        }
                    }
                    _ => return Err(SelectedHaltParseError::BadOptions),
                }
                Ok(())
            })();
            if let Err(error) = parsed {
                failure = Some(error);
                return false;
            }
            true
        })
        .map_err(|_| SelectedHaltParseError::Projection)?;
    if let Some(error) = failure {
        return Err(error);
    }
    if !matches!(visit, RegionSetListVisit::Proper { .. }) {
        return Err(SelectedHaltParseError::BadOptions);
    }
    Ok(flush)
}

/// Parse OTP's nonnegative status, `abort`, or bounded Unicode slogan.
#[cfg(feature = "term-heap-kernel-migration")]
pub fn parse_selected_halt_status(
    status: RegionSetTermRef<'_>,
) -> Result<HaltAction, SelectedHaltParseError> {
    let number = status
        .as_number()
        .map_err(|_| SelectedHaltParseError::Projection)?;
    match number {
        Some(RegionSetNumber::Small(value)) if value >= 0 => {
            return Ok(HaltAction::ExitCode((value & i64::from(i32::MAX)) as i32));
        }
        Some(RegionSetNumber::BigInt(value)) if value.sign() != num_bigint::Sign::Minus => {
            let (_, bytes) = value.to_bytes_le();
            let mut low = [0_u8; 4];
            let len = bytes.len().min(low.len());
            low[..len].copy_from_slice(&bytes[..len]);
            return Ok(HaltAction::ExitCode(
                (u32::from_le_bytes(low) & i32::MAX as u32) as i32,
            ));
        }
        Some(_) => return Err(SelectedHaltParseError::BadStatus),
        None => {}
    }
    if status
        .atom_name_is("abort")
        .map_err(|_| SelectedHaltParseError::Projection)?
    {
        return Ok(HaltAction::Abort);
    }
    let mut slogan = String::new();
    let mut failure = None;
    // `bif.c::halt_2` passes HALT_MSG_SIZE=1023 to
    // `erts_unicode_list_to_buf`. Its `-2` length result is accepted as a
    // truncated slogan, so bytes past that prefix are not validated.
    let visit = status
        .visit_list(1023, |item| {
            let RegionSetListItem::Element(value) = item else {
                failure = Some(SelectedHaltParseError::BadStatus);
                return false;
            };
            let Some(character) = value
                .as_small()
                .and_then(|value| u32::try_from(value).ok())
                .and_then(char::from_u32)
            else {
                failure = Some(SelectedHaltParseError::BadStatus);
                return false;
            };
            if slogan.try_reserve(character.len_utf8()).is_err() {
                failure = Some(SelectedHaltParseError::Projection);
                return false;
            }
            slogan.push(character);
            true
        })
        .map_err(|_| SelectedHaltParseError::Projection)?;
    if let Some(error) = failure {
        return Err(error);
    }
    if !matches!(
        visit,
        RegionSetListVisit::Proper { .. } | RegionSetListVisit::Limit { .. }
    ) {
        return Err(SelectedHaltParseError::BadStatus);
    }
    Ok(HaltAction::SloganExit(slogan))
}

/// Parse and validate the `Status` argument to `erlang:halt/{1,2}`.
///
/// Implements OTP's `halt_2` argument semantics from
/// `erts/emulator/beam/bif.c:4299`:
///
/// - Non-negative integer (small or bignum): accepted. Exit code is
///   `(status & i32::MAX as u64) as i32`, matching OTP's
///   `(int)(code & INT_MAX)` at bif.c:4340.
/// - Atom `abort`: triggers `std::process::abort()`.
/// - Charlist (list of valid Unicode scalar values): slogan form. OTP calls
///   `erts_unicode_list_to_buf`; DREAM collects and encodes as UTF-8.
///   Non-integer elements or invalid Unicode scalar values raise `badarg`.
/// - Empty list `[]`: valid empty charlist, exits with code 1.
/// - Anything else: `badarg`.
///
/// OTP source: `erts/emulator/beam/bif.c` `halt_2`, lines 4339-4379.
///
/// `pub` so the layer-7 `erlang:halt` intercept can validate the status
/// before routing the flush=true path through the scheduler's halt-drain.
///
/// # Errors
///
/// Returns `Err` with a `badarg` [`Exception`] for a negative integer or
/// bignum, a charlist containing a non-integer element or a codepoint
/// outside the valid Unicode scalar value range (surfaced from
/// `collect_halt_charlist`), or any `status` shape other than integer,
/// bignum, the atom `abort`, or a charlist/`[]`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn parse_halt_status(status: &Term) -> Result<HaltAction, Exception> {
    match status.view() {
        ReprView::Int(code) => {
            let c = code;
            if c < 0 {
                return Err(Exception::badarg_no_interner());
            }
            // Mask to i32 range, matching OTP's `(int)(code & INT_MAX)`.
            let exit_code = (c & i32::MAX as i64) as i32;
            Ok(HaltAction::ExitCode(exit_code))
        }
        ReprView::BigInt(big) => {
            // Positive bignum: take the value modulo 2^64 then mask to i32::MAX,
            // matching OTP's `term_to_Uint_mask` (picks first digit) followed by
            // `(int)(code & INT_MAX)`. Negative bignums raise badarg.
            //
            // OTP source: big.c:2352 `term_to_Uint_mask` + bif.c:4340.
            use num_bigint::Sign;
            if big.sign() == Sign::Minus {
                return Err(Exception::badarg_no_interner());
            }
            // Extract the low 8 bytes of the bignum as little-endian.
            let (_, bytes) = big.to_bytes_le();
            let mut le8 = [0u8; 8];
            let copy_len = bytes.len().min(8);
            le8[..copy_len].copy_from_slice(&bytes[..copy_len]);
            let low_word = u64::from_le_bytes(le8);
            let exit_code = (low_word & i32::MAX as u64) as i32;
            Ok(HaltAction::ExitCode(exit_code))
        }
        ReprView::Atom(a) if a.atom().as_str() == "abort" => Ok(HaltAction::Abort),
        ReprView::Cons(_, _) | ReprView::Nil => {
            // Charlist slogan. OTP uses erts_unicode_list_to_buf which accepts
            // any valid Unicode scalar value (0..=0x10FFFF excluding surrogates).
            // Non-integer elements or invalid codepoints -> badarg.
            //
            // OTP source: bif.c:4363-4377 (halt_2 charlist branch).
            let slogan = collect_halt_charlist(status)?;
            Ok(HaltAction::SloganExit(slogan))
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Parse `erlang:halt/2` options list, returning the effective `flush` flag.
///
/// Accepts:
/// - `[]` -- no options. Returns `true` (OTP's default: `int flush = 1`).
/// - `[{flush, true | false}]` -- flush flag. Value must be exactly `true` or
///   `false`. The returned bool decides whether the halt drains pending io
///   before exit (`true`) or exits immediately (`false`).
/// - `[{flush_timeout, T}]` where T is `0..=2_147_483_647` or `infinity`.
///   Validated for OTP compat. DREAM's halt-drain uses a fixed slot budget
///   rather than a wall-clock timeout, so the value is accepted but does not
///   tune the drain (see the scope doc's halt entry).
///
/// Unknown keys or malformed values raise `badarg`, matching OTP's
/// `bad_options` label in `bif.c:4299`.
///
/// OTP source: `erts/emulator/beam/bif.c` `halt_2` option-parsing loop
/// (`int flush = 1; ... if (tp[1] == am_flush) { ... }`), lines 4302-4336.
///
/// # Errors
///
/// Returns `Err` with a `badarg` [`Exception`] if `options` is not a proper
/// list, contains a non-2-tuple element, an unrecognized key, a `flush`
/// value other than the atoms `true`/`false`, or a `flush_timeout` value
/// other than a non-negative integer in `0..=2_147_483_647` or the atom
/// `infinity`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn parse_halt_options(options: &Term) -> Result<bool, Exception> {
    // OTP's `halt_2` initialises `int flush = 1` before the option loop.
    let mut flush = true;
    let mut cur = options;
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                let opt = &cell_h;
                match opt.view() {
                    ReprView::Tuple(elems) if elems.len() == 2 => {
                        match elems[0].view() {
                            ReprView::Atom(a) if a.atom().as_str() == "flush" => {
                                // Value must be exactly `true` or `false`.
                                match elems[1].view() {
                                    ReprView::Atom(b) if b.atom().as_str() == "true" => {
                                        flush = true
                                    }
                                    ReprView::Atom(b) if b.atom().as_str() == "false" => {
                                        flush = false
                                    }
                                    _ => return Err(Exception::badarg_no_interner()),
                                }
                            }
                            ReprView::Atom(a) if a.atom().as_str() == "flush_timeout" => {
                                // Value must be 0..=2_147_483_647 or `infinity`.
                                // OTP: term_to_Uint32 (0..=4294967295). Erlang spec
                                // says 0..2147483647; DREAM follows the spec.
                                match elems[1].view() {
                                    ReprView::Int(n) if (0..=2_147_483_647).contains(&n) => {}
                                    ReprView::Atom(a) if a.atom().as_str() == "infinity" => {}
                                    _ => return Err(Exception::badarg_no_interner()),
                                }
                            }
                            _ => return Err(Exception::badarg_no_interner()),
                        }
                        cur = cell_t;
                    }
                    _ => return Err(Exception::badarg_no_interner()),
                }
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
    Ok(flush)
}

/// Best-effort flush of the Rust-side buffered stdout/stderr before an
/// immediate `process::exit`.
///
/// This is the fallthrough flush for callers that reach the halt BIF bodies
/// directly rather than through the interpreter's halt-drain intercept --
/// namely off-slot callers (the daemon) writing diagnostics through Rust's
/// `std::io::Stdout`. OTP's flush=true exit uses libc `exit()`, which flushes
/// stdio; this mirrors that for any output already written to the Rust-side
/// handles.
///
/// Note: interactive BEAM output (`io:format`, the `dreamvm erl` REPL) does NOT
/// flow through `std::io::Stdout` -- `prim_tty:write_nif` writes straight to
/// the OS fd, so this flush does not touch it. That output reaches the tty via
/// the scheduler's halt-drain (the interpreter intercept arms it for the
/// flush=true integer path), which gives the still-runnable io processes their
/// slots before the VM exits. See this module's header.
fn flush_std_io() {
    use std::io::Write;
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
}

/// Complete an already validated immediate halt without returning to BEAM.
///
/// The interpreter uses the scheduler terminal for the flushing integer path.
/// These remaining paths are OTP's `_exit`, abort, and crash-dump exits.
#[cfg(feature = "term-heap-kernel-migration")]
pub fn execute_selected_halt_immediate(action: HaltAction, flush: bool) -> ! {
    crate::prim_tty::force_restore_tty();
    match action {
        HaltAction::ExitCode(code) => {
            if flush {
                flush_std_io();
            }
            dreamvm_resources::process_exit::exit(code)
        }
        HaltAction::Abort => dreamvm_resources::process_exit::abort(),
        HaltAction::SloganExit(slogan) => {
            tracing::warn!(
                slogan = %slogan,
                "erlang:halt/2 requested a crash dump slogan; DREAM exits without a dump"
            );
            flush_std_io();
            dreamvm_resources::process_exit::exit(1)
        }
    }
}

// ---------------------------------------------------------------------------
// erlang:halt/0
// ---------------------------------------------------------------------------

/// `erlang:halt/0` -- terminate the VM with exit code 0.
///
/// Equivalent to `erlang:halt(0, [])` per OTP `erlang.erl:3357`. The default
/// is `flush=true`: the interpreter's `erlang:halt` intercept routes this
/// through the scheduler halt-drain so pending io reaches the tty before the
/// VM exits. This BIF body is the immediate-exit fallthrough (off-slot
/// callers); it flushes buffered stdio then exits, bypassing all catch frames.
///
/// OTP source: `erts/preloaded/src/erlang.erl` `halt/0`.
/// Real BIF in ERTS: `halt_2(0, [])` (flush=1 default) ->
/// `erts_halt(0, -1 /* flush_timeout: -1 == infinity */)`.
// #[interp_override_ok]
// The interp's dispatch_erlang_runtime_bif intercept routes the flush=true
// integer path through the scheduler halt-drain; this BIF body is the
// immediate-exit fallthrough for off-slot callers.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(module = "erlang", name = "halt", arity = 0, cost = 1)]
pub fn bif_halt_0() -> Result<Term, Exception> {
    crate::prim_tty::force_restore_tty();
    flush_std_io();
    dreamvm_resources::process_exit::exit(0)
}

// ---------------------------------------------------------------------------
// erlang:halt/1
// ---------------------------------------------------------------------------

/// `erlang:halt/1` -- terminate the VM.
///
/// Accepts:
/// - A non-negative integer status code: exits with `(status & i32::MAX)`.
///   OTP does not restrict to 0-255; the OS truncates high bits at the
///   platform level (OTP `bif.c:4340`: `(int)(code & INT_MAX)`).
/// - The atom `abort`: produces a core dump via `std::process::abort()`.
/// - A charlist of valid Unicode scalar values: "crash dump slogan".
///   DREAM has no crash dump writer; the slogan is logged and exit code 1
///   is used, matching OTP's `ERTS_DUMP_EXIT` path (`bif.c:4376`).
/// - Empty list `[]`: valid empty slogan; exits with code 1.
///
/// Raises `badarg` for negative integers, invalid charlists, or any other
/// term type (including binaries -- OTP does not accept them here).
///
/// OTP source: `erts/preloaded/src/erlang.erl` `halt/1` (tail-calls
/// `halt/2`); real ERTS BIF is `halt_2` in `erts/emulator/beam/bif.c`.
// #[interp_override_ok]
// The interp intercept routes flush=true integer status through the scheduler
// halt-drain; this body handles the immediate exit (abort / slogan / off-slot)
// fallthrough.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(module = "erlang", name = "halt", arity = 1, cost = 1)]
pub fn bif_halt_1(status: Term) -> Result<Term, Exception> {
    match parse_halt_status(&status)? {
        HaltAction::ExitCode(code) => {
            // Restore the terminal to cooked mode (our `sys_tty_reset`) before
            // the destructor-skipping `process::exit`, then flush stdio.
            crate::prim_tty::force_restore_tty();
            // Integer status defaults to flush=true; flush stdio before exit.
            flush_std_io();
            dreamvm_resources::process_exit::exit(code)
        }
        // `abort` exits via abort() (OTP ERTS_ABORT_EXIT -> abort()); no flush.
        HaltAction::Abort => {
            crate::prim_tty::force_restore_tty();
            dreamvm_resources::process_exit::abort()
        }
        HaltAction::SloganExit(slogan) => {
            tracing::warn!(
                slogan = %slogan,
                "erlang:halt/1 called with crash dump slogan -- \
                 DREAM does not write erl_crash.dump; exiting with code 1"
            );
            crate::prim_tty::force_restore_tty();
            flush_std_io();
            dreamvm_resources::process_exit::exit(1)
        }
    }
}

// ---------------------------------------------------------------------------
// erlang:halt/2
// ---------------------------------------------------------------------------

/// `erlang:halt/2` -- terminate the VM with options.
///
/// Status forms are the same as `halt/1`. Options is a proplist that may
/// contain:
/// - `{flush, true | false}`: when `true` (the default), pending io is
///   drained before exit; when `false`, the VM exits immediately. The drain
///   for the flush=true integer-status case is performed by the interpreter's
///   `erlang:halt` intercept via the scheduler halt-drain; this BIF body
///   honours flush for the immediate-exit fallthrough by flushing buffered
///   stdio when `flush=true`.
/// - `{flush_timeout, T}`: flush timeout (0..2147483647 or `infinity`).
///   Validated for OTP compat; DREAM's halt-drain uses a fixed slot budget
///   rather than a wall-clock timeout.
///
/// Unknown keys or malformed values raise `badarg`, matching OTP's
/// `bad_options` label in `bif.c:4299`.
///
/// OTP source: `erts/emulator/beam/bif.c` `halt_2` (`flush ? erts_halt(...) :
/// erts_exit(...)`).
// #[interp_override_ok]
// The interp intercept routes the flush=true integer path through the
// scheduler halt-drain; this body handles flush=false / abort / slogan /
// off-slot immediate exits.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(module = "erlang", name = "halt", arity = 2, cost = 1)]
pub fn bif_halt_2(status: Term, options: Term) -> Result<Term, Exception> {
    // Validate options before dispatching on status (OTP order). The returned
    // flag decides whether to flush buffered stdio before the immediate exit.
    let flush = parse_halt_options(&options)?;
    match parse_halt_status(&status)? {
        HaltAction::ExitCode(code) => {
            // Restore cooked tty before the destructor-skipping exit (our
            // `sys_tty_reset`). Independent of `flush`: the terminal must be
            // returned to cooked mode regardless of the io-drain flag.
            crate::prim_tty::force_restore_tty();
            if flush {
                flush_std_io();
            }
            dreamvm_resources::process_exit::exit(code)
        }
        // `abort` always aborts (OTP ERTS_ABORT_EXIT -> abort()); flush N/A.
        HaltAction::Abort => {
            crate::prim_tty::force_restore_tty();
            dreamvm_resources::process_exit::abort()
        }
        HaltAction::SloganExit(slogan) => {
            tracing::warn!(
                slogan = %slogan,
                "erlang:halt/2 called with crash dump slogan -- \
                 DREAM does not write erl_crash.dump; exiting with code 1"
            );
            crate::prim_tty::force_restore_tty();
            // Slogan form is the crash-dump path; OTP still flushes on exit.
            flush_std_io();
            dreamvm_resources::process_exit::exit(1)
        }
    }
}

// ---------------------------------------------------------------------------
// erlang:is_alive/0
// ---------------------------------------------------------------------------

/// `erlang:is_alive/0` -- `true` once the node is distributed.
///
/// OTP: `is_alive() -> erlang:node() =/= nonode@nohost orelse
/// erts_internal:dynamic_node_name()` (`erts/preloaded/src/erlang.erl`).
///
/// DREAM computes this straight from the SAME per-VM sources `erlang:node/0`
/// and `erts_internal:dynamic_node_name/0` read, so the three BIFs are
/// consistent by construction and cannot drift:
///
/// - `live_node_atom()` carries the started node name (seeded at daemon boot
///   for `-name`/`-sname` and by the on-demand `net_kernel:start` path). It is
///   `None` exactly when the node is non-distributed, which is where `node/0`
///   reports `nonode@nohost` -- so `Some(name)` with `name =/= nonode@nohost`
///   is OTP's `node() =/= nonode@nohost` clause.
/// - `dynamic_node_name()` is OTP's `orelse` clause: a dynamic node that has
///   enabled dynamic naming (`erts_internal:dynamic_node_name(true)`, as
///   `net_kernel` does) but not yet been assigned a concrete name still reports
///   itself alive while `node() =:= nonode@nohost` holds.
///
/// The prior implementation read the standalone `is_alive` gate flag
/// (`is_alive_override()`) that also guards the distribution front doors
/// (`disconnect_node`, `set_cookie`, ...). That flag happens to track node
/// identity today -- every writer sets it alongside the node name / dynamic
/// flag -- so the observable result is unchanged. Reading node identity
/// directly removes the dependency on that parallel-state invariant: a future
/// path that seeds a live node name without also flipping the gate flag would
/// have made `is_alive/0` disagree with `node/0`, and now cannot. The gate flag
/// keeps its own job for the front doors.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(module = "erlang", name = "is_alive", arity = 0, cost = 1)]
pub fn bif_is_alive() -> Result<Term, Exception> {
    let named = live_node_atom().is_some_and(|node| node.as_bytes() != b"nonode@nohost");
    if named || dynamic_node_name() {
        Ok(atom_true())
    } else {
        Ok(atom(b"false"))
    }
}

/// Return the VM's live node state through the selected destination owner.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(module = "erlang", name = "is_alive", arity = 0, cost = 1)]
pub fn bif_is_alive_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let named = live_node_atom().is_some_and(|node| node.as_bytes() != b"nonode@nohost");
    let value = if named || dynamic_node_name() {
        "true"
    } else {
        "false"
    };
    call.return_built(args, &[], move |builder| {
        let value = builder.atom(erly_symbols::Atom::known(value))?;
        builder.select(value)
    })
    .unwrap_or_else(|_| {
        call.raise(ExceptionSpec::SystemLimit)
            .expect("a rejected is_alive result leaves the exception terminal available")
    })
}

// ---------------------------------------------------------------------------
// erlang:setnode/2 -- older distribution-setup form (local node activation)
// ---------------------------------------------------------------------------

/// `is_node_name(Name)` -- the `name@host` shape test OTP's `setnode/2` applies.
///
/// Mirrors `erts/emulator/beam/dist.c:815` `is_node_name`: the part before the
/// `@` must be a non-empty run of `[-_A-Za-z0-9]`, the `@` must be present with
/// text on both sides, and there must be no second `@`. (The host part after
/// the `@` may contain any byte except a second `@`.) `nonode@nohost` passes
/// this test -- OTP rejects it separately, which `bif_setnode_2` does too.
fn is_node_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    let len = bytes.len();
    let mut pos = 0usize;
    let mut c = 0u8;
    while pos < len {
        c = bytes[pos];
        pos += 1;
        let name_char = c == b'-'
            || c == b'_'
            || c.is_ascii_lowercase()
            || c.is_ascii_uppercase()
            || c.is_ascii_digit();
        if !name_char {
            break;
        }
    }
    // Want a '@' with text before (pos >= 2) and after (pos != len) it.
    if c != b'@' || pos < 2 || pos == len {
        return false;
    }
    // No second '@' in the host part.
    while pos < len {
        c = bytes[pos];
        pos += 1;
        if c == b'@' {
            return false;
        }
    }
    true
}

/// `true` when `creation` is a non-negative integer that fits in a `u32`
/// (OTP `term_to_Uint32`). A valid EPMD creation is always `< 2^32`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn valid_creation_u32(creation: &Term) -> bool {
    match creation.view() {
        ReprView::Int(n) => (0..=(u32::MAX as i64)).contains(&n),
        // A bignum creation is always out of u32 range -> invalid.
        _ => false,
    }
}

/// `erlang:setnode(NodeName, Creation) -> true`.
///
/// The older distribution-setup form: it activates *this* node, giving it a
/// name and EPMD creation, marking the emulator alive, and handing the
/// `F_DISTRIBUTION` flag to the registered `net_kernel` process so node-down
/// cleanup runs when `net_kernel` dies. (This is distinct from `setnode/3`,
/// which sets up a *connection* to a remote node.) OTP raises `badarg` unless
/// every guard holds: `Creation` fits a `u32`, `NodeName` is a `name@host`
/// atom that is not `nonode@nohost`, the node is *not* already alive, and a
/// `net_kernel` process is registered to receive the `F_DISTRIBUTION` handoff
/// (`erts/emulator/beam/dist.c:4977` `setnode_2`).
///
/// ## DREAM behaviour
///
/// DREAM's node activation is daemon-driven: `dreamvm-cli` calls
/// `DreamNode::listen()` then seeds the live node atom / creation / alive flag
/// ([`seed_live_node`] / [`seed_node_creation`] / [`seed_node_alive`]) -- the
/// `erts_set_this_node` analogue. The OTP `net_kernel` / `dist_util` startup
/// path that calls `setnode/2` is never run as bytecode (net_kernel is a DREAM
/// surrogate, not a real `net_kernel.beam` process), so there is no
/// `F_DISTRIBUTION` handoff target. That is exactly the state of a
/// non-distributed OTP node, where `whereis(net_kernel) == undefined` and
/// `setnode/2` therefore raises `badarg`; and when the node *is* alive
/// (daemon-driven), OTP's `erts_is_alive` guard likewise raises `badarg`.
/// Both user-reachable states raise `badarg`, so DREAM mirrors OTP observably
/// by validating the argument shape and then raising `badarg` -- the
/// `net_kernel`-handoff success path is unreachable from DREAM bytecode.
///
/// OTP source: `erts/emulator/beam/dist.c:4977` (`setnode_2`),
/// `dist.c:815` (`is_node_name`); `lib/kernel/src/net_kernel.erl`,
/// `lib/kernel/src/dist_util.erl` (callers).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(module = "erlang", name = "setnode", arity = 2, cost = 2)]
pub fn bif_setnode_2(node_name: Term, creation: Term) -> Result<Term, Exception> {
    // OTP guard order: Creation first, then NodeName.
    if !valid_creation_u32(&creation) {
        return Err(Exception::badarg_no_interner());
    }
    let name_ok = match node_name.view() {
        ReprView::Atom(a) => {
            let s = a.atom().as_str();
            // `name@host` shape, and not the `nonode@nohost` sentinel.
            is_node_name(s) && s != "nonode@nohost"
        }
        _ => false,
    };
    if !name_ok {
        return Err(Exception::badarg_no_interner());
    }
    // Shape is valid, but DREAM has no live `net_kernel` process to receive the
    // `F_DISTRIBUTION` handoff (node activation is daemon-driven), so the
    // success path is unreachable -- raise `badarg`, matching OTP on a node
    // without a started `net_kernel` (and on an already-alive node).
    Err(Exception::badarg_no_interner())
}

/// DREAM's daemon owns node activation, so this BEAM handoff always raises
/// `badarg` for an application caller on the selected runtime as well.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(module = "erlang", name = "setnode", arity = 2, cost = 2)]
pub fn bif_setnode_2_selected<'call>(
    call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(ExceptionSpec::Badarg)
        .expect("setnode has no application handoff terminal")
}

/// Read the per-VM `is_alive` override.
///
/// Replaces the prior `static IS_ALIVE_OVERRIDE: AtomicBool` global. The
/// flag lives on the slot-scoped `VmRegistries`; off-slot callers (and
/// unit tests) read through the process-wide fallback.
pub(crate) fn is_alive_override() -> bool {
    let vm = current_or_fallback();
    vm.is_alive.load(std::sync::atomic::Ordering::Relaxed)
}

/// Set the per-VM `is_alive` override.
///
/// Replaces direct stores into the prior `static IS_ALIVE_OVERRIDE`. Test
/// code uses this in place of `IS_ALIVE_OVERRIDE.store(...)`.
#[cfg(test)]
pub(crate) fn set_is_alive_override(alive: bool) {
    let vm = current_or_fallback();
    vm.is_alive
        .store(alive, std::sync::atomic::Ordering::Relaxed);
}

/// Signal that the VM has a live node name, making `is_alive/0` return `true`.
///
/// Called by `dreamvm-cli::daemon_cmd` when `config.node` is `Some(_)`.
/// Task #39b: takes an explicit `&Arc<VmRegistries>` so two-VM tests
/// can drive each VM's alive flag independently.
pub fn seed_node_alive(vm: &std::sync::Arc<crate::vm_registries::VmRegistries>, alive: bool) {
    vm.is_alive
        .store(alive, std::sync::atomic::Ordering::Relaxed);
}

/// Record whether the VM is using a peer-assigned dynamic node name.
///
/// OTP keeps this separately from node liveness in
/// `erts_internal:dynamic_node_name/0`. Dynamic `erl -remsh` clients use it to
/// report `name_type => dynamic` even after the target has assigned a name.
pub fn seed_dynamic_node_name(
    vm: &std::sync::Arc<crate::vm_registries::VmRegistries>,
    dynamic: bool,
) {
    vm.dynamic_node_name
        .store(dynamic, std::sync::atomic::Ordering::Relaxed);
}

/// Return whether the current VM uses a peer-assigned dynamic node name.
pub(crate) fn dynamic_node_name() -> bool {
    current_or_fallback()
        .dynamic_node_name
        .load(std::sync::atomic::Ordering::Relaxed)
}

// The live node atom, seeded by the daemon at boot for distributed nodes.
//
// Used by `term_to_binary` to substitute the actual node name into Pid terms
// that carry the `nonode@nohost` boot sentinel. OTP's `enc_term`
// (`erts/emulator/beam/external.c`) substitutes `erts_this_node` into any
// locally-owned Pid's node field at encode time; DREAM mirrors that at the
// BIF layer by reading this store.
//
// `None` (the default) means non-distributed; the sentinel `nonode@nohost`
// is preserved verbatim.
//
// Task #39c: lives on the per-VM `VmRegistries`; previously was a process-
// wide `static OnceLock<Atom>`. Off-slot callers (daemon seed, unit tests)
// route through the fallback Arc.

/// Seed the live node atom for `term_to_binary` pid-rewrite.
///
/// Called by `dreamvm-cli::daemon_cmd` alongside `seed_node_alive`.
/// After this call, `term_to_binary` substitutes the live node name for
/// `nonode@nohost` in any Pid terms it encodes.
///
/// Task #39c: takes an explicit `&Arc<VmRegistries>` so two-VM tests
/// (and future tooling that holds multiple Schedulers) can seed each
/// VM's live-node atom independently.
pub fn seed_live_node(vm: &std::sync::Arc<crate::vm_registries::VmRegistries>, node_name: &str) {
    if let Ok(atom) = erly_symbols::Atom::from_utf8(node_name.as_bytes())
        && let Ok(mut slot) = vm.live_node.write()
    {
        *slot = Some(atom);
    }
}

/// Return the live node atom if one has been seeded, otherwise `None`.
///
/// Used by `term_to_binary/1,2` to rewrite `nonode@nohost` Pid node fields.
/// Returns an owned clone since the atom now lives behind a per-VM `RwLock`
/// rather than a `'static OnceLock`.
pub(crate) fn live_node_atom() -> Option<erly_symbols::Atom> {
    let vm = current_or_fallback();
    vm.live_node.read().ok().and_then(|g| g.clone())
}

// ---------------------------------------------------------------------------
// Node name domain (the `shortnames` / `longnames` distribution is running under)
//
// OTP records this in the `net_kernel` process dictionary
// (`put(longnames, ...)` in `net_kernel:init/1`) and answers
// `net_kernel:longnames/0` from it, so the answer describes the distribution
// that is RUNNING. A node brought up by `net_kernel:start/1,2` therefore
// reports its name domain exactly like one brought up by `-name` / `-sname`.
//
// DREAM answers `net_kernel:longnames/0` through an interp intercept (OTP's
// `net_kernel.erl` would `gen_server:call` a process DREAM does not run as a
// gen_server). The intercept used to read the boot init flags alone, which are
// empty for a runtime bring-up -- so `longnames/0` answered `ignored` on a live
// node, and `slave:start/5` took its `ignored -> exit(not_alive)` arm
// (`lib/stdlib/src/slave.erl`). This store is the live fact the intercept
// consults first.
// ---------------------------------------------------------------------------

/// Tri-state encoding of [`crate::vm_registries::VmRegistries::node_name_domain`].
const NAME_DOMAIN_UNSET: u8 = 0;
const NAME_DOMAIN_SHORT: u8 = 1;
const NAME_DOMAIN_LONG: u8 = 2;

/// Record the name domain distribution came up under, or clear it on teardown.
///
/// `Some(true)` is `longnames`, `Some(false)` is `shortnames`, and `None` means
/// the node is not distributed (`net_kernel:longnames/0` answers `ignored`).
pub fn seed_node_name_domain(
    vm: &std::sync::Arc<crate::vm_registries::VmRegistries>,
    longnames: Option<bool>,
) {
    let encoded = match longnames {
        None => NAME_DOMAIN_UNSET,
        Some(false) => NAME_DOMAIN_SHORT,
        Some(true) => NAME_DOMAIN_LONG,
    };
    vm.node_name_domain
        .store(encoded, std::sync::atomic::Ordering::Relaxed);
}

/// The name domain distribution is running under on the current VM.
///
/// `None` when no distribution has been brought up, which is what makes
/// `net_kernel:longnames/0` answer `ignored`.
#[must_use]
pub fn node_name_domain() -> Option<bool> {
    match current_or_fallback()
        .node_name_domain
        .load(std::sync::atomic::Ordering::Relaxed)
    {
        NAME_DOMAIN_SHORT => Some(false),
        NAME_DOMAIN_LONG => Some(true),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Node creation (EPMD-assigned incarnation counter)
//
// OTP: `erts_this_node->creation` in `erl_node_tables.c`. Initialised to
// `0` for `nonode@nohost`; set to the EPMD-assigned value on `setnode/2`.
// Surfaced by `erlang:system_info(creation)` and `erts_internal:get_creation/0`.
//
// Task #95: lives on the per-VM `VmRegistries`; follows the `is_alive` /
// `live_node` ownership pattern.
// ---------------------------------------------------------------------------

/// Record the EPMD-assigned creation on the per-VM registries.
///
/// Called by `dreamvm-cli::daemon_cmd` immediately after
/// `DreamNode::listen()` returns the bound address and the EPMD
/// registration completes. After this call, `erlang:system_info(creation)`
/// and `erts_internal:get_creation/0` return the assigned value.
///
/// OTP analogue: `erts_set_this_node(name, creation)` in `dist.c:5036`.
pub fn seed_node_creation(vm: &std::sync::Arc<crate::vm_registries::VmRegistries>, creation: u32) {
    vm.node_creation
        .store(creation, std::sync::atomic::Ordering::Relaxed);
}

/// Return the node creation for `erlang:system_info(creation)`.
///
/// `0` for non-distributed nodes (matches OTP: `nonode@nohost` has
/// `erts_this_node->creation == 0`). Returns the EPMD-assigned value
/// after `seed_node_creation` has been called.
///
/// Also called from `dreamvm-interp` for the `erlang:system_info(creation)`
/// arm and from `dreamvm-bif-erlang` for `erts_internal:get_creation/0`.
pub fn node_creation_value() -> u32 {
    let vm = current_or_fallback();
    vm.node_creation.load(std::sync::atomic::Ordering::Relaxed)
}

// ---------------------------------------------------------------------------
// erlang:disconnect_node/1
// ---------------------------------------------------------------------------

// Pending disconnect requests queued by `bif_disconnect_node`.
//
// The BIF layer (layer 6) cannot reach the connection pool at layer 9
// synchronously. Instead, `bif_disconnect_node` pushes the target node name
// into the per-VM [`VmRegistries::disconnect_queue`]; the daemon's event loop
// drains it each iteration and calls `DreamNode::disconnect` for each entry.
//
// Pushes accumulate but have no effect until the daemon starts draining (the
// daemon is the only drainer, and it is not running until distribution starts).
// The `is_alive_override` gate in [`push_disconnect_request`] mirrors OTP's
// `net_kernel`-registered precondition.

/// Push a disconnect request from the BIF layer.
///
/// Used by [`bif_disconnect_node`] to queue a disconnect to be processed
/// by the daemon on its next event-loop iteration. Returns `true` if the
/// push succeeded (i.e. distribution is running and the queue is live),
/// `false` otherwise. Routes through [`current_or_fallback`].
fn push_disconnect_request(node_name: &str) -> bool {
    // Distribution is "running" when IS_ALIVE_OVERRIDE is set: the daemon
    // has set it just before starting the dist handshake loop. This is the
    // same flag `erlang:is_alive/0` checks.
    if !is_alive_override() {
        return false;
    }
    let vm = current_or_fallback();
    if let Ok(mut q) = vm.disconnect_queue.lock() {
        q.push(node_name.to_owned());
        true
    } else {
        false
    }
}

/// Drain standalone-test disconnect requests without constructing a scheduler.
/// Runtime distribution loops use [`drain_disconnect_requests_on`] with their
/// explicit VM handle.
#[cfg(test)]
fn drain_disconnect_requests() -> Vec<String> {
    drain_disconnect_requests_on(&current_or_fallback())
}

/// Per-VM variant for the daemon's off-slot drain. See
/// [`update_node_pool_on`] for why the daemon passes the scheduler's explicit
/// `Arc<VmRegistries>` rather than going through `current_or_fallback`.
pub fn drain_disconnect_requests_on(
    vm: &std::sync::Arc<crate::vm_registries::VmRegistries>,
) -> Vec<String> {
    if let Ok(mut q) = vm.disconnect_queue.lock() {
        std::mem::take(&mut *q)
    } else {
        Vec::new()
    }
}

// ---------------------------------------------------------------------------
// BEAM-triggered outbound connect (net_kernel:connect_node/1 + auto-connect)
// ---------------------------------------------------------------------------

// The connect-state TYPE lives in `dreamvm-resources` (layer 5) so BOTH this
// BIF surface (the `dreamvm_internal:connect_node/1` trap + the auto-connect hook)
// AND the native `net_kernel` host (`dreamvm-host-runtime`, layer 8) reach it
// without a new upward dep edge. The functions below stay here as the
// liveness-gated front doors (`is_alive_override` is this crate's state) and as
// the public names the daemon + BIF callers already use; they delegate to the
// per-VM state. `ConnectReq` is re-exported so `dreamvm_bif_erlang::ConnectReq`
// keeps resolving for the daemon serve loop.
pub use dreamvm_resources::connect_queue::ConnectReq;

/// Queue a `net_kernel:connect_node/1` request and return the receiver the
/// caller (the `dreamvm_internal:connect_node` BIF trap) awaits for the `true`/
/// `false` result.
///
/// Returns `None` only when distribution is not running (the BIF then resolves
/// `false`, matching `net_kernel:connect_node` on a non-distributed node, which
/// returns `ignored` -- the shim maps a non-`true` result to that).
///
/// The reply is delivered through a `tokio::oneshot`: the BIF trap awaits the
/// returned receiver, and the daemon serve loop invokes the queued callback
/// (which forwards the bool onto the sender) once the dial resolves.
pub fn request_connect_node(node_name: &str) -> Option<tokio::sync::oneshot::Receiver<bool>> {
    if !is_alive_override() {
        return None;
    }
    let node_name = erly_symbols::NodeName::parse(node_name).ok()?;
    let (tx, rx) = tokio::sync::oneshot::channel();
    current_or_fallback().connect_state.push(ConnectReq {
        node: node_name,
        reply: Some(Box::new(move |connected| {
            let _ = tx.send(connected);
        })),
    });
    Some(rx)
}

/// Queue an AUTO-connect request for `node_name` (no reply) and mark it pending.
///
/// Called by the monitor hook when a BEAM process references a remote
/// registered name on a not-yet-connected node (the `gen:call` connect
/// trigger). Idempotent: if an auto-connect to this node is already pending, it
/// does nothing (so repeated references do not storm the dialer). A no-op when
/// distribution is not running.
pub fn enqueue_auto_connect(node_name: &str) {
    if !is_alive_override() {
        return;
    }
    // Dedupe on the pending set; `mark_connect_pending` returns false if already
    // present (or the lock is poisoned).
    let vm = current_or_fallback();
    let Ok(node_name) = erly_symbols::NodeName::parse(node_name) else {
        return;
    };
    if !vm.connect_state.mark_pending(&node_name) {
        return;
    }
    vm.connect_state.push(ConnectReq {
        node: node_name,
        reply: None,
    });
}

/// Whether an auto-connect to `node_name` is currently in flight (the node is in
/// the pending set).
///
/// Drives `erlang:send/3 [noconnect]`'s buffer-vs-drop decision: a send to a
/// node whose connection is being set up buffers rather than returning the atom
/// `noconnect`.
pub(crate) fn is_connect_pending(node_name: &str) -> bool {
    erly_symbols::NodeName::parse(node_name)
        .is_ok_and(|name| current_or_fallback().connect_state.is_pending(&name))
}

/// Clear a pending auto-connect in an explicitly selected VM.
pub fn clear_connect_pending_on(
    state: &dreamvm_resources::connect_queue::ConnectState,
    node_name: &erly_symbols::NodeName,
) {
    state.clear_pending(node_name);
}

/// Drain connect requests from an explicitly selected VM.
///
/// The daemon runs off-slot and must pass the state cloned from its scheduler;
/// using the thread-local fallback here would target unrelated default state.
pub fn drain_connect_requests_on(
    state: &dreamvm_resources::connect_queue::ConnectState,
) -> Vec<ConnectReq> {
    state.drain()
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn net_ticktime_u64(term: &Term) -> Option<u64> {
    match term.view() {
        ReprView::Int(value) => u64::try_from(value).ok(),
        ReprView::BigInt(value) => u64::try_from(value).ok(),
        _ => None,
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn net_ticktime_integer(value: u64) -> Term {
    Term::bigint_or_int(num_bigint::BigInt::from(value))
}

/// Read the live net tick time in OTP's internal millisecond shape.
///
/// stability: internal -- VM plumbing behind `net_kernel:get_net_ticktime/0`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "dreamvm_internal",
    name = "get_net_ticktime",
    arity = 0,
    cost = 1
)]
pub fn bif_dreamvm_internal_get_net_ticktime() -> Result<Term, Exception> {
    Ok(match current_or_fallback().net_ticktime_state.snapshot() {
        NetTicktimeSnapshot::Stable(milliseconds) => net_ticktime_integer(milliseconds),
        NetTicktimeSnapshot::ChangingTo(milliseconds) => Term::tuple(vec![
            atom(b"ongoing_change_to"),
            net_ticktime_integer(milliseconds),
        ]),
    })
}

/// Read the per-VM ticktime snapshot into the selected destination.
///
/// The internal result remains in milliseconds; OTP's `net_kernel.beam`
/// converts its public result to seconds.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(
    module = "dreamvm_internal",
    name = "get_net_ticktime",
    arity = 0,
    cost = 1
)]
pub fn bif_dreamvm_internal_get_net_ticktime_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let snapshot = current_or_fallback().net_ticktime_state.snapshot();
    match call.return_built(args, &[], move |builder| {
        let milliseconds = match snapshot {
            NetTicktimeSnapshot::Stable(value) | NetTicktimeSnapshot::ChangingTo(value) => value,
        };
        let value = builder.bigint(num_bigint::BigInt::from(milliseconds))?;
        let result = match snapshot {
            NetTicktimeSnapshot::Stable(_) => value,
            NetTicktimeSnapshot::ChangingTo(_) => {
                let tag = builder.atom(erly_symbols::Atom::known("ongoing_change_to"))?;
                builder.tuple(&[tag, value])?
            }
        };
        builder.select(result)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => call
            .raise(crate::arith::selected_install_exception(rejection))
            .expect("rejected ticktime result leaves the exception terminal available"),
    }
}

/// Ask the distribution owner to execute OTP's live ticktime transition.
///
/// stability: internal -- VM plumbing behind `net_kernel:set_net_ticktime/1,2`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "dreamvm_internal",
    name = "set_net_ticktime",
    arity = 2,
    cost = 2
)]
pub fn bif_dreamvm_internal_set_net_ticktime(
    milliseconds: Term,
    transition_period_ms: Term,
) -> Result<NativeOutcome, Exception> {
    let milliseconds = net_ticktime_u64(&milliseconds)
        .filter(|value| *value > 0)
        .ok_or_else(Exception::badarg_no_interner)?;
    let transition_period_ms =
        net_ticktime_u64(&transition_period_ms).ok_or_else(Exception::badarg_no_interner)?;
    let receiver = current_or_fallback()
        .net_ticktime_state
        .request(milliseconds, transition_period_ms);
    Ok(NativeOutcome::Trap(Box::pin(async move {
        let reply = tokio::task::unconstrained(receiver)
            .await
            .unwrap_or(NetTicktimeReply::SystemLimit);
        net_ticktime_reply_term(reply)
    })))
}

/// Queue a validated ticktime mutation only after the selected trap is armed.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(
    module = "dreamvm_internal",
    name = "set_net_ticktime",
    arity = 2,
    cost = 2
)]
pub fn bif_dreamvm_internal_set_net_ticktime_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let milliseconds = match selected_net_ticktime_u64(args, 0) {
        Ok(value) if value > 0 => value,
        Ok(_) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("ticktime value terminal");
        }
        Err(spec) => return call.raise(spec).expect("ticktime value terminal"),
    };
    let transition_period_ms = match selected_net_ticktime_u64(args, 1) {
        Ok(value) => value,
        Err(spec) => return call.raise(spec).expect("ticktime period terminal"),
    };
    let vm = current_or_fallback();
    dreamvm_bif_traits::NativeOutcome::TrapFuture(Box::pin(async move {
        let receiver = vm
            .net_ticktime_state
            .request(milliseconds, transition_period_ms);
        let reply = tokio::task::unconstrained(receiver)
            .await
            .unwrap_or(NetTicktimeReply::SystemLimit);
        dreamvm_error::TrapCompletion::Resume(Box::new(NetTicktimeResumeRecipe { reply }))
    }))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_net_ticktime_u64(args: BifArgs<'_>, index: usize) -> Result<u64, ExceptionSpec> {
    match args
        .with_term_ref(index, |value| value.integer_sign_magnitude())
        .map_err(crate::arith::selected_access_exception)?
        .map_err(crate::arith::selected_projection_exception)?
    {
        TermIntegerSignMagnitude::Nonnegative(value) => Ok(value),
        _ => Err(ExceptionSpec::Badarg),
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn net_ticktime_reply_term(reply: NetTicktimeReply) -> Result<Term, Exception> {
    Ok(match reply {
        NetTicktimeReply::Unchanged => atom(b"unchanged"),
        NetTicktimeReply::ChangeInitiated => atom(b"change_initiated"),
        NetTicktimeReply::OngoingChangeTo(milliseconds) => Term::tuple(vec![
            atom(b"ongoing_change_to"),
            net_ticktime_integer(milliseconds),
        ]),
        NetTicktimeReply::SystemLimit => return Err(Exception::system_limit_no_interner()),
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
struct NetTicktimeResumeRecipe {
    reply: NetTicktimeReply,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResumeRecipe for NetTicktimeResumeRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        let reply = self.reply;
        match reply {
            NetTicktimeReply::Unchanged => context.return_term_or_retry(self, |builder, roots| {
                debug_assert!(roots.is_empty());
                let unchanged = builder.atom(erly_symbols::Atom::known("unchanged"))?;
                builder.select_result(unchanged)
            }),
            NetTicktimeReply::ChangeInitiated => {
                context.return_term_or_retry(self, |builder, roots| {
                    debug_assert!(roots.is_empty());
                    let initiated = builder.atom(erly_symbols::Atom::known("change_initiated"))?;
                    builder.select_result(initiated)
                })
            }
            NetTicktimeReply::OngoingChangeTo(milliseconds) => {
                context.return_term_or_retry(self, move |builder, roots| {
                    debug_assert!(roots.is_empty());
                    let tag = builder.atom(erly_symbols::Atom::known("ongoing_change_to"))?;
                    let milliseconds = builder.unsigned_integer(milliseconds)?;
                    let tuple = builder.tuple(&[tag, milliseconds])?;
                    builder.select_result(tuple)
                })
            }
            NetTicktimeReply::SystemLimit => {
                context.raise_term_or_retry(Class::Error, self, |builder, roots| {
                    debug_assert!(roots.is_empty());
                    let reason = builder.atom(erly_symbols::Atom::known("system_limit"))?;
                    builder.select_result(reason)
                })
            }
        }
    }
}

/// `dreamvm_internal:connect_node(Node) -> boolean()` -- the BEAM-triggered outbound
/// connect primitive the `net_kernel` surrogate (`dreamvm_net_kernel.erl`) and
/// the native `net_kernel` host route `net_kernel:connect_node/1` through.
///
/// OTP's `net_kernel:connect_node/1` is `gen_server:call(net_kernel, {connect,
/// normal, Node})`; the gen_server runs `setup/5`, which drives the dist
/// handshake and replies `true`/`false` once it resolves. DREAM owns the dist
/// transport outside the BEAM `net_kernel`, so this BIF is the bridge: it
/// enqueues a [`ConnectReq`] the daemon serve loop drains (calling
/// `DreamNode::connect`) and TRAPS, resolving to `true` when the dial succeeds
/// (or the node was already connected) and `false` when it fails -- exactly the
/// `connect_node/1` contract. Connecting to the local node is `true` (OTP:
/// `connect_node(node()) -> true`). On a non-distributed node it resolves
/// `false` (the caller surrogate maps that to `net_kernel:connect_node`'s
/// `ignored`).
///
/// OTP source: `lib/kernel/src/net_kernel.erl` `connect_node/1` -> `request/1`
/// -> `handle_call({connect, _, Node}, ...)` -> `setup/5`.
///
/// stability: internal -- VM plumbing behind the `net_kernel:connect_node/1`
/// surrogate, not an author-facing verb. Call `net_kernel:connect_node/1`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "dreamvm_internal",
    name = "connect_node",
    arity = 1,
    cost = 2
)]
pub fn bif_dreamvm_internal_connect_node(node: Term) -> Result<NativeOutcome, Exception> {
    let ReprView::Atom(a) = node.view() else {
        return Err(Exception::badarg_no_interner());
    };
    let node_name = a.atom().as_str().to_owned();

    // connect_node(node()) -> true (OTP self-connect is a no-op success).
    if node_name == local_node_name_str() {
        return Ok(NativeOutcome::Return(atom_true()));
    }

    // Not distributed: nothing to dial. Resolve false (the surrogate maps a
    // non-`true` reply to `net_kernel:connect_node`'s `ignored`).
    let Some(rx) = request_connect_node(&node_name) else {
        return Ok(NativeOutcome::Return(atom(b"false")));
    };

    // Trap until the daemon serve loop drives the dial and answers the
    // one-shot.
    let fut: std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Term, Exception>> + Send + 'static>,
    > = Box::pin(async move {
        // Preserve normal wake behavior while exempting this manually
        // polled VM trap from Tokio's cooperative task budget.
        let connected = tokio::task::unconstrained(rx).await.unwrap_or(false);
        Ok(connect_node_term(connected))
    });
    Ok(NativeOutcome::Trap(fut))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn connect_node_term(connected: bool) -> Term {
    if connected {
        atom_true()
    } else {
        atom(b"false")
    }
}

/// Queue a selected connection request after trap admission and retain its
/// boolean answer until the caller's result can be published.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(
    module = "dreamvm_internal",
    name = "connect_node",
    arity = 1,
    cost = 2
)]
pub fn bif_dreamvm_internal_connect_node_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let node = match selected_cookie_atom(args, 0) {
        Ok(Some(node)) => node,
        Ok(None) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("node argument terminal");
        }
        Err(spec) => return call.raise(spec).expect("node argument terminal"),
    };
    let node_name = match selected_cookie_string(&node) {
        Ok(node_name) => node_name,
        Err(spec) => return call.raise(spec).expect("node name terminal"),
    };
    if node_name == local_node_name_str() {
        return selected_connect_node_reply(call, args, true);
    }
    if !is_alive_override() {
        return selected_connect_node_reply(call, args, false);
    }
    dreamvm_bif_traits::NativeOutcome::TrapFuture(Box::pin(async move {
        let connected = match request_connect_node(&node_name) {
            Some(receiver) => tokio::task::unconstrained(receiver).await.unwrap_or(false),
            None => false,
        };
        dreamvm_error::TrapCompletion::Resume(Box::new(ConnectNodeResumeRecipe { connected }))
    }))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_connect_node_reply<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    connected: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    match call.return_built(args, &[], move |builder| {
        let result = builder.atom(erly_symbols::Atom::known(if connected {
            "true"
        } else {
            "false"
        }))?;
        builder.select(result)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => call
            .raise(crate::arith::selected_install_exception(rejection))
            .expect("rejected connect result leaves the exception terminal available"),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct ConnectNodeResumeRecipe {
    connected: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResumeRecipe for ConnectNodeResumeRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        let connected = self.connected;
        context.return_term_or_retry(self, move |builder, roots| {
            debug_assert!(roots.is_empty());
            let reply = builder.atom(erly_symbols::Atom::known(if connected {
                "true"
            } else {
                "false"
            }))?;
            builder.select_result(reply)
        })
    }
}

// ---------------------------------------------------------------------------
// net_kernel:start/1,2 -- on-demand distribution bring-up
// ---------------------------------------------------------------------------

/// The validated option set behind one `net_kernel:start/1,2` call.
///
/// Every field is already normalised to the value OTP's
/// `net_kernel:make_init_opts/1` would compute
/// (`lib/kernel/src/net_kernel.erl`), so the drive loop applies these
/// directly and never re-derives a default. Validation and normalisation both
/// happen once, in the `dreamvm-interp` intercept that builds this; an option
/// map that would not survive OTP's own `maps:foreach` guard never reaches
/// here at all.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NetKernelStartOpts {
    /// `true` for the `longnames` name domain (FQDN host part), `false` for
    /// `shortnames` (short hostname). OTP default when unspecified is longnames.
    pub longnames: bool,
    /// Net tick time in MILLISECONDS, already rounded up to a whole multiple of
    /// `net_tickintensity`.
    ///
    /// OTP keeps this in milliseconds internally even though the option is
    /// given in seconds (`make_init_opts/1`: `NTT0*1000`, then round up so
    /// `NTT rem NTI =:= 0`), because the ticker's period is
    /// `NetTicktime div NetTickIntensity` (`net_kernel:init/1`). Whole seconds
    /// cannot express that: the default 60s at the default intensity 4 is a
    /// 15 000 ms tick interval, and an intensity of 7 divides 60 000 ms into
    /// periods that are not whole seconds at all.
    pub net_ticktime_ms: u64,
    /// Net tick intensity: how many tick periods make up one net tick time.
    /// OTP constrains this to `4..1000` and defaults it to 4.
    pub net_tickintensity: u32,
    /// `Some(false)` when the caller explicitly asked NOT to listen for
    /// incoming connections; `None` when the option was absent and the node's
    /// own boot-derived flag stands (OTP: `dist_listen_argument()`).
    pub dist_listen: Option<bool>,
    /// `Some(_)` when the caller explicitly asked for (or against) hidden mode;
    /// `None` when the option was absent and the node's own boot-derived flag
    /// stands (OTP: `hidden_argument()`).
    ///
    /// The intercept has already applied OTP's implication that
    /// `dist_listen => false` forces `hidden => true`.
    pub hidden: Option<bool>,
}

impl NetKernelStartOpts {
    /// OTP's default net tick time, in milliseconds.
    ///
    /// `make_init_opts/1` reads `application:get_env(kernel, net_ticktime)`
    /// when the option is absent and falls back to 60 000 ms when that is unset
    /// or not an integer. DREAM has no kernel `net_ticktime` application
    /// variable, so the fallback is the only default.
    pub const DEFAULT_NET_TICKTIME_MS: u64 = 60_000;

    /// OTP's default net tick intensity (`make_init_opts/1`).
    pub const DEFAULT_NET_TICKINTENSITY: u32 = 4;
}

impl Default for NetKernelStartOpts {
    /// The option set `net_kernel:start(Name, #{})` produces: OTP's defaults,
    /// with both node flags left to this node's boot-derived values.
    fn default() -> Self {
        Self {
            longnames: true,
            net_ticktime_ms: Self::DEFAULT_NET_TICKTIME_MS,
            net_tickintensity: Self::DEFAULT_NET_TICKINTENSITY,
            dist_listen: None,
            hidden: None,
        }
    }
}

/// A pending `net_kernel:start/1,2` request queued by the `net_kernel:start`
/// trap intercept in `dreamvm-interp`.
///
/// The intercept (layer 6) cannot reach the `DreamNode` (layer 9) to bring up a
/// distribution listener synchronously, and the bring-up must run on the drive
/// thread that owns the `Scheduler`. The intercept therefore queues this request
/// and traps; the drive loop drains it via [`drain_net_kernel_start_requests`],
/// brings distribution up, and answers on `reply`. This mirrors the
/// existing disconnect and node-flag queue pattern, with the addition of a
/// per-request oneshot so the trapped caller resolves with the started
/// `net_kernel` supervisor pid (or an error reason).
pub struct NetKernelStartReq {
    /// The requested node name (bare, e.g. `n1`, or already `name@host`). The
    /// drive loop qualifies a bare name with the local hostname.
    pub name: String,
    /// The caller's validated, OTP-normalised options.
    pub opts: NetKernelStartOpts,
    /// The reply channel: the drive loop sends the started `net_kernel`
    /// supervisor pid on success (the trap resolves to `{ok, Pid}`), or an error
    /// reason string on failure (resolves to `{error, Reason}`).
    pub reply: tokio::sync::oneshot::Sender<Result<Pid, String>>,
}

/// Apply the `dist_listen` / `hidden` options of one `net_kernel:start/1,2`
/// call to the freshly started node.
///
/// Only options the caller stated explicitly are applied. An absent option
/// leaves this node's own boot-derived flag standing, which is what OTP does:
/// `make_init_opts/1` falls back to `dist_listen_argument()` /
/// `hidden_argument()`, the `-dist_listen` and `-hidden` command-line flags,
/// exactly the values DREAM already seeded into this VM's node flags at boot.
///
/// OTP's rule that `dist_listen => false` implies `hidden => true` has already
/// been applied by the interpreter intercept that built the options, so this
/// applies what it is given without re-deriving it.
///
/// The queued [`NodeFlagChange`]s are drained by the distribution driver, which
/// stops the listener and clears `DFLAG_PUBLISHED` on the live node.
pub fn apply_net_kernel_start_node_flags(
    vm: &std::sync::Arc<crate::vm_registries::VmRegistries>,
    opts: &NetKernelStartOpts,
) {
    if let Some(hidden) = opts.hidden {
        if let Ok(mut flags) = vm.node_flags.write() {
            flags.hidden = hidden;
        }
        if let Ok(mut queue) = vm.node_flag_queue.lock() {
            queue.push(NodeFlagChange::Hidden(hidden));
        }
    }
    if let Some(listen) = opts.dist_listen {
        if let Ok(mut flags) = vm.node_flags.write() {
            flags.listen = listen;
        }
        if let Ok(mut queue) = vm.node_flag_queue.lock() {
            queue.push(NodeFlagChange::Listen(listen));
        }
    }
}

/// Pending on-demand distribution starts owned by one VM.
pub struct NetKernelStartQueue {
    requests: Mutex<Vec<NetKernelStartReq>>,
}

impl NetKernelStartQueue {
    /// Create an empty queue for one VM.
    #[must_use]
    pub fn new() -> Self {
        Self {
            requests: Mutex::new(Vec::new()),
        }
    }

    /// Number of requests awaiting this VM's drive loop.
    #[must_use]
    pub fn len(&self) -> usize {
        self.requests.lock().map(|q| q.len()).unwrap_or_default()
    }

    /// Whether this VM currently has no pending starts.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl Default for NetKernelStartQueue {
    fn default() -> Self {
        Self::new()
    }
}

/// Queue an on-demand `net_kernel:start` request and return the receiver the
/// trap future awaits.
///
/// Called by the `net_kernel:start/1,2` intercept. Returns `None` only when the
/// queue lock is poisoned (the intercept then resolves with an error rather than
/// hanging).
pub fn request_net_kernel_start(
    queue: &NetKernelStartQueue,
    name: &str,
    opts: NetKernelStartOpts,
) -> Option<tokio::sync::oneshot::Receiver<Result<Pid, String>>> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let req = NetKernelStartReq {
        name: name.to_owned(),
        opts,
        reply: tx,
    };
    if let Ok(mut q) = queue.requests.lock() {
        q.push(req);
        Some(rx)
    } else {
        None
    }
}

/// Drain all pending `net_kernel:start` requests from the queue.
///
/// Called by the non-distributed drive loop each outer iteration. Returns an
/// empty `Vec` for any code that never called `net_kernel:start` (the common
/// case -- a single `Mutex::lock` + `mem::take` of an empty queue).
pub fn drain_net_kernel_start_requests(queue: &NetKernelStartQueue) -> Vec<NetKernelStartReq> {
    if let Ok(mut q) = queue.requests.lock() {
        std::mem::take(&mut *q)
    } else {
        Vec::new()
    }
}

// ---------------------------------------------------------------------------
// net_kernel:stop/0 -- on-demand distribution teardown
// ---------------------------------------------------------------------------

/// A pending `net_kernel:stop/0` request for the runtime owner.
pub struct NetKernelStopReq {
    /// Completion of the full distribution-incarnation teardown.
    pub reply: tokio::sync::oneshot::Sender<Result<(), NetKernelStopError>>,
}

/// A stop request which lost the race with another completed stop.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NetKernelStopError {
    /// No active dynamically started distribution owner remains.
    NotFound,
}

/// Pending on-demand distribution stops owned by one VM.
pub struct NetKernelStopQueue {
    requests: Mutex<Vec<NetKernelStopReq>>,
}

impl NetKernelStopQueue {
    /// Create an empty queue for one VM.
    #[must_use]
    pub fn new() -> Self {
        Self {
            requests: Mutex::new(Vec::new()),
        }
    }

    /// Number of requests awaiting this VM's runtime owner.
    #[must_use]
    pub fn len(&self) -> usize {
        self.requests.lock().map(|q| q.len()).unwrap_or_default()
    }

    /// Whether this VM currently has no pending stops.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl Default for NetKernelStopQueue {
    fn default() -> Self {
        Self::new()
    }
}

/// Queue an on-demand distribution stop and return its completion receiver.
pub fn request_net_kernel_stop(
    queue: &NetKernelStopQueue,
) -> Option<tokio::sync::oneshot::Receiver<Result<(), NetKernelStopError>>> {
    let (reply, receiver) = tokio::sync::oneshot::channel();
    if let Ok(mut requests) = queue.requests.lock() {
        requests.push(NetKernelStopReq { reply });
        Some(receiver)
    } else {
        None
    }
}

/// Drain every stop request currently owned by this VM.
pub fn drain_net_kernel_stop_requests(queue: &NetKernelStopQueue) -> Vec<NetKernelStopReq> {
    if let Ok(mut requests) = queue.requests.lock() {
        std::mem::take(&mut *requests)
    } else {
        Vec::new()
    }
}

/// Mark whether the current distribution incarnation belongs to the
/// restartable on-demand owner.
pub fn seed_dynamic_distribution_stop_allowed(
    vm: &std::sync::Arc<crate::vm_registries::VmRegistries>,
    allowed: bool,
) {
    vm.dynamic_distribution_stop_allowed
        .store(allowed, std::sync::atomic::Ordering::Release);
}

/// Whether `net_kernel:stop/0` may ask this VM's runtime owner to stop.
#[must_use]
pub fn dynamic_distribution_stop_allowed(
    vm: &std::sync::Arc<crate::vm_registries::VmRegistries>,
) -> bool {
    vm.dynamic_distribution_stop_allowed
        .load(std::sync::atomic::Ordering::Acquire)
}

/// Reset the BIF-visible state owned by a completed distribution incarnation.
///
/// The runtime owner calls this only after listener admission, worker ingress,
/// peers, and scheduler-owned node-down effects have been settled.
pub fn reset_distribution_incarnation(vm: &std::sync::Arc<crate::vm_registries::VmRegistries>) {
    seed_dynamic_distribution_stop_allowed(vm, false);
    seed_node_alive(vm, false);
    seed_dynamic_node_name(vm, false);
    // OTP's `net_kernel:stop/0` terminates the process holding `put(longnames,
    // ...)`, so `net_kernel:longnames/0` falls back to `ignored`. Clearing the
    // domain here keeps a stopped node from claiming a name domain it no
    // longer has.
    seed_node_name_domain(vm, None);
    if let Ok(mut live_node) = vm.live_node.write() {
        *live_node = None;
    }
    seed_node_creation(vm, 0);
    update_node_pool_on(vm, Vec::new(), Vec::new());
    if let Ok(mut flags) = vm.node_flags.write() {
        *flags = NodeFlags::default();
    }
    let _ = drain_node_flag_changes_on(vm);
    let _ = drain_disconnect_requests_on(vm);
    let _ = vm.connect_state.reset_distribution_incarnation();
}

/// Check whether `node_name` is present in the BIF-layer node pool snapshot.
///
/// Consults both the visible and hidden peer snapshots that the daemon pushes
/// after each `DreamNode::poll_all` cycle. This is the same store that
/// `erlang:nodes/{0,1,2}` reads, so the answer is eventually-consistent within
/// one poll cycle (~50ms) -- correct for `disconnect_node`'s needs: a node that
/// was connected at call time is in the snapshot; a node never connected is not.
fn is_node_in_pool(node_name: &str) -> bool {
    read_visible_peers_bif().iter().any(|n| n == node_name)
        || read_hidden_peers_bif().iter().any(|n| n == node_name)
}

/// Return the local node name as an owned `String`, falling back to
/// `"nonode@nohost"`.
///
/// Used by `bif_disconnect_node` to detect a self-disconnect attempt.
/// Returns owned rather than `&'static str` because the underlying atom
/// now lives behind a per-VM `RwLock`.
fn local_node_name_str() -> String {
    live_node_atom()
        .map(|a| a.as_str().to_owned())
        .unwrap_or_else(|| "nonode@nohost".to_owned())
}

/// `erlang:disconnect_node/1` -- disconnect a dist peer.
///
/// OTP: delegates to `net_kernel:disconnect(Node)`. Returns:
/// - `ignored` when distribution is not started (local node is not alive).
/// - `false` when `Node == node()` (self-disconnect, distribution is running).
/// - `false` when the node is not currently connected.
/// - `true` when the node was connected; the disconnect is queued for the
///   daemon's event loop to process asynchronously (typically <5ms).
///
/// # OTP semantics for self-disconnect
///
/// `net_kernel:disconnect/1` (`lib/kernel/src/net_kernel.erl`) handles the
/// self case at the gen_server level with an explicit pattern match:
/// ```erlang
/// handle_call({disconnect, Node}, From, State) when Node =:= node() ->
///     async_reply({reply, false, State}, From);
/// ```
/// The `ignored` atom is returned only when net_kernel is not running (i.e.
/// the distribution was never started). When alive, self-disconnect returns
/// `false` -- the self node can never be "connected" in the peer sense.
///
/// # DREAM implementation
///
/// The connection pool lives in `dreamvm-node::DreamNode` at layer 9. A direct
/// synchronous call from the BIF layer (layer 6) would violate the layered
/// architecture. Instead, DREAM uses the same eventually-consistent node pool
/// snapshot that `erlang:nodes/{0,1,2}` reads -- pushed by the daemon after each
/// `DreamNode::poll_all` cycle. This gives correct `false` semantics for nodes
/// that were never connected, and correctly returns `true` for live peers.
///
/// The disconnect itself is queued in [`disconnect_queue`]; the daemon drains it
/// on the next event-loop iteration. OTP callers that re-check `nodes()` immediately
/// after `disconnect_node` may observe a brief window where the peer is still
/// listed; in practice `net_adm:disconnect_node/1` and cluster scripts treat
/// `true` as "disconnect was initiated", not "disconnect is complete".
///
/// OTP source: `erts/preloaded/src/erlang.erl` `disconnect_node/1`;
/// `lib/kernel/src/net_kernel.erl` `handle_call({disconnect, Node}, ...)`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(module = "erlang", name = "disconnect_node", arity = 1, cost = 2)]
pub fn bif_disconnect_node(node: Term) -> Result<Term, Exception> {
    match node.view() {
        ReprView::Atom(a) => {
            let name = a.atom().as_str();
            // Distribution not started: ignored for all nodes including self.
            // OTP: net_kernel:request/1 returns `ignored` when net_kernel is
            // not registered (erlang.erl doc: "If the local node is not alive,
            // `ignored` is returned.").
            if !is_alive_override() {
                return Ok(atom(b"ignored"));
            }
            // Distribution running + self-disconnect: OTP net_kernel returns
            // `false` (net_kernel.erl handle_call clause for `Node =:= node()`).
            // The self node is never in the peer pool, so `false` is consistent
            // with the not-connected path below, but we check explicitly to avoid
            // relying on a pool invariant about self.
            if name == local_node_name_str() {
                return Ok(atom(b"false"));
            }
            // Distribution running but node is not in the connection pool.
            if !is_node_in_pool(name) {
                return Ok(atom(b"false"));
            }
            // Node is connected: queue the disconnect and report true.
            let _ = push_disconnect_request(name);
            Ok(atom_true())
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Return the selected disconnect result after the accepted trap queues any
/// live peer request. The loaded BEAM caller observes the same atom replies.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(module = "erlang", name = "disconnect_node", arity = 1, cost = 2)]
pub fn bif_disconnect_node_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let node = match selected_cookie_atom(args, 0) {
        Ok(Some(node)) => node,
        Ok(None) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("disconnect argument terminal");
        }
        Err(spec) => return call.raise(spec).expect("disconnect argument terminal"),
    };
    if !is_alive_override() {
        return selected_disconnect_node_reply(call, args, "ignored");
    }
    let node_name = match selected_cookie_string(&node) {
        Ok(node_name) => node_name,
        Err(spec) => return call.raise(spec).expect("disconnect node name terminal"),
    };
    if node_name == local_node_name_str() || !is_node_in_pool(&node_name) {
        return selected_disconnect_node_reply(call, args, "false");
    }
    dreamvm_bif_traits::NativeOutcome::TrapFuture(Box::pin(async move {
        let _ = push_disconnect_request(&node_name);
        dreamvm_error::TrapCompletion::Resume(Box::new(ConnectNodeResumeRecipe { connected: true }))
    }))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_disconnect_node_reply<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    reply: &'static str,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    match call.return_built(args, &[], move |builder| {
        let result = builder.atom(erly_symbols::Atom::known(reply))?;
        builder.select(result)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => call
            .raise(crate::arith::selected_install_exception(rejection))
            .expect("rejected disconnect result leaves the exception terminal available"),
    }
}

// ---------------------------------------------------------------------------
// erlang:set_node_flag/2 + erlang:get_node_flag/1
// ---------------------------------------------------------------------------

/// `erlang:set_node_flag(Flag, Value)` -- set a distribution node flag.
///
/// Stores the flag change and queues it for the daemon's event loop to apply
/// to the live `DreamNode`. Returns the previous value of the flag.
///
/// # Supported flags
///
/// - `hidden`: `boolean()`. When `true`, this node does not advertise
///   `DFLAG_PUBLISHED` to new peers; peers do not list it in their
///   `nodes/0` output. Build tools (rebar3 ct, ExUnit distributed) set this
///   to avoid polluting the visible-node list.
/// - `listen`: `boolean()`. When `false`, the daemon stops accepting new
///   inbound distribution connections. Existing connections persist.
///   Note: `dist_listen = false` implies `hidden = true` in OTP
///   (`net_kernel.erl:984`); DREAM applies that implication here too.
///
/// # Note on OTP compatibility
///
/// `erlang:set_node_flag/2` is NOT present in OTP 29.  The hidden/listen
/// semantics in OTP are controlled through `net_kernel:start/2` options.
/// DREAM provides this as a DREAM extension for tooling compatibility
/// (rebar3 ct, ExUnit distributed, `peer` module support).
///
/// # Errors
///
/// Raises `badarg` for an unrecognised flag or a non-boolean value.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(module = "erlang", name = "set_node_flag", arity = 2, cost = 2)]
pub fn bif_set_node_flag_2(flag: Term, value: Term) -> Result<Term, Exception> {
    let flag_name = match flag.view() {
        ReprView::Atom(a) => a.atom().as_str(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    let bool_val = match value.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "true" => true,
            "false" => false,
            _ => return Err(Exception::badarg_no_interner()),
        },
        _ => return Err(Exception::badarg_no_interner()),
    };

    let vm = current_or_fallback();
    let prev = match flag_name {
        "hidden" => {
            let prev = vm.node_flags.read().map(|f| f.hidden).unwrap_or(false);
            if let Ok(mut flags) = vm.node_flags.write() {
                flags.hidden = bool_val;
            }
            if let Ok(mut q) = vm.node_flag_queue.lock() {
                q.push(NodeFlagChange::Hidden(bool_val));
            }
            prev
        }
        "listen" => {
            let prev = vm.node_flags.read().map(|f| f.listen).unwrap_or(true);
            if let Ok(mut flags) = vm.node_flags.write() {
                flags.listen = bool_val;
                // OTP net_kernel.erl:984: dist_listen=false implies hidden=true.
                if !bool_val {
                    flags.hidden = true;
                }
            }
            if let Ok(mut q) = vm.node_flag_queue.lock() {
                q.push(NodeFlagChange::Listen(bool_val));
                if !bool_val {
                    q.push(NodeFlagChange::Hidden(true));
                }
            }
            prev
        }
        _ => return Err(Exception::badarg_no_interner()),
    };

    if prev {
        Ok(atom_true())
    } else {
        Ok(atom(b"false"))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum SelectedNodeFlag {
    Hidden,
    Listen,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SetNodeFlagResumeRecipe {
    vm: std::sync::Arc<crate::vm_registries::VmRegistries>,
    flag: SelectedNodeFlag,
    value: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResumeRecipe for SetNodeFlagResumeRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        use dreamvm_error::ResumeFailureKind;

        // Keep the mirror and daemon queue in one transaction. The daemon
        // drains only the queue; other lifecycle writers release the flag
        // lock before taking the queue lock.
        let mut flags = self
            .vm
            .node_flags
            .write()
            .map_err(|_| ResumeFailure::new(ResumeFailureKind::Install, false))?;
        let mut queue = self
            .vm
            .node_flag_queue
            .lock()
            .map_err(|_| ResumeFailure::new(ResumeFailureKind::Install, false))?;
        let changes = match (self.flag, self.value) {
            (SelectedNodeFlag::Listen, false) => 2,
            _ => 1,
        };
        if queue.try_reserve(changes).is_err() {
            drop(queue);
            drop(flags);
            return context.raise_term(Class::Error, |builder, roots| {
                debug_assert!(roots.is_empty());
                let reason = builder.atom(erly_symbols::Atom::known("system_limit"))?;
                builder.select_result(reason)
            });
        }

        let previous = match self.flag {
            SelectedNodeFlag::Hidden => flags.hidden,
            SelectedNodeFlag::Listen => flags.listen,
        };
        // This publishes X0 in the exact process before any VM or daemon
        // state changes. A rejected build/install leaves both untouched.
        let disposition = context.return_term(move |builder, roots| {
            debug_assert!(roots.is_empty());
            let result = builder.atom(erly_symbols::Atom::known(if previous {
                "true"
            } else {
                "false"
            }))?;
            builder.select_result(result)
        })?;

        match self.flag {
            SelectedNodeFlag::Hidden => {
                flags.hidden = self.value;
                queue.push(NodeFlagChange::Hidden(self.value));
            }
            SelectedNodeFlag::Listen => {
                flags.listen = self.value;
                queue.push(NodeFlagChange::Listen(self.value));
                if !self.value {
                    // OTP net_kernel.erl:984: dist_listen=false implies hidden.
                    flags.hidden = true;
                    queue.push(NodeFlagChange::Hidden(true));
                }
            }
        }
        Ok(disposition)
    }
}

/// Set one DREAM distribution flag through an exact destination transaction.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(module = "erlang", name = "set_node_flag", arity = 2, cost = 2)]
pub fn bif_set_node_flag_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let flag = match selected_cookie_atom(args, 0) {
        Ok(Some(atom)) if atom.as_str() == "hidden" => SelectedNodeFlag::Hidden,
        Ok(Some(atom)) if atom.as_str() == "listen" => SelectedNodeFlag::Listen,
        Ok(Some(_)) | Ok(None) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("node flag terminal");
        }
        Err(spec) => return call.raise(spec).expect("node flag projection terminal"),
    };
    let value = match selected_cookie_atom(args, 1) {
        Ok(Some(atom)) if atom.as_str() == "true" => true,
        Ok(Some(atom)) if atom.as_str() == "false" => false,
        Ok(Some(_)) | Ok(None) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("node value terminal");
        }
        Err(spec) => return call.raise(spec).expect("node value projection terminal"),
    };
    let recipe = SetNodeFlagResumeRecipe {
        vm: current_or_fallback(),
        flag,
        value,
    };
    dreamvm_bif_traits::NativeOutcome::TrapFuture(Box::pin(async move {
        dreamvm_error::TrapCompletion::Resume(Box::new(recipe))
    }))
}

/// `erlang:get_node_flag(Flag)` -- read a distribution node flag.
///
/// Returns the current value of the named flag as a boolean atom.
///
/// # Supported flags
///
/// - `hidden`: `boolean()`. `true` when this node is in hidden mode.
/// - `listen`: `boolean()`. `true` when this node is accepting inbound
///   distribution connections.
///
/// # Note on OTP compatibility
///
/// `erlang:get_node_flag/1` is NOT present in OTP 29. DREAM provides it as
/// the read-back counterpart of `set_node_flag/2` for tooling compatibility.
///
/// # Errors
///
/// Raises `badarg` for an unrecognised flag.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(module = "erlang", name = "get_node_flag", arity = 1, cost = 1)]
pub fn bif_get_node_flag_1(flag: Term) -> Result<Term, Exception> {
    let flag_name = match flag.view() {
        ReprView::Atom(a) => a.atom().as_str(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    let vm = current_or_fallback();
    match flag_name {
        "hidden" => {
            let v = vm.node_flags.read().map(|f| f.hidden).unwrap_or(false);
            Ok(if v { atom_true() } else { atom(b"false") })
        }
        "listen" => {
            let v = vm.node_flags.read().map(|f| f.listen).unwrap_or(true);
            Ok(if v { atom_true() } else { atom(b"false") })
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Read one DREAM distribution flag through the selected lexical argument.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(module = "erlang", name = "get_node_flag", arity = 1, cost = 1)]
pub fn bif_get_node_flag_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let flag = match selected_cookie_atom(args, 0) {
        Ok(Some(atom)) if atom.as_str() == "hidden" => SelectedNodeFlag::Hidden,
        Ok(Some(atom)) if atom.as_str() == "listen" => SelectedNodeFlag::Listen,
        Ok(Some(_)) | Ok(None) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("node flag terminal");
        }
        Err(spec) => return call.raise(spec).expect("node flag projection terminal"),
    };
    let vm = current_or_fallback();
    let Ok(flags) = vm.node_flags.read() else {
        return call
            .raise(ExceptionSpec::RustPanic)
            .expect("node flags lock terminal");
    };
    let value = match flag {
        SelectedNodeFlag::Hidden => flags.hidden,
        SelectedNodeFlag::Listen => flags.listen,
    };
    drop(flags);
    call.return_atom(
        args,
        erly_symbols::Atom::known(if value { "true" } else { "false" }),
    )
    .unwrap_or_else(|_| {
        call.raise(ExceptionSpec::SystemLimit)
            .expect("a rejected node flag result leaves the exception terminal available")
    })
}

// ---------------------------------------------------------------------------
// erlang:set_cookie/1
// ---------------------------------------------------------------------------

/// `erlang:set_cookie/1` -- set the default cookie for all nodes.
///
/// Writes to the per-VM cookie store. Returns `true`.
///
/// OTP: `set_cookie(C) when is_atom(C) -> auth:set_cookie(C)`. `auth:set_cookie/1`
/// raises `error(distribution_not_started)` when distribution is not running
/// (the `auth` gen_server is only registered once `net_kernel` starts), so on a
/// non-distributed node `erlang:set_cookie/1` errors and never stores a cookie.
/// The argument-type `badarg` check (the `is_atom(C)` guard in `erlang.erl`)
/// takes precedence over the distribution check, mirroring OTP's guard-then-
/// delegate ordering.
///
/// OTP source: `erts/preloaded/src/erlang.erl` `set_cookie/1` ->
/// `lib/kernel/src/auth.erl` `set_cookie/1`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(module = "erlang", name = "set_cookie", arity = 1, cost = 1)]
pub fn bif_set_cookie_1(cookie: Term) -> Result<Term, Exception> {
    match cookie.view() {
        ReprView::Atom(a) => {
            let s = a.atom().as_str().to_owned();
            // OTP `auth:set_cookie/1`: `whereis(auth)` is `undefined` until
            // distribution starts -> `error(distribution_not_started)`. No
            // cookie is stored on the failing path.
            if !is_alive_override() {
                return Err(distribution_not_started());
            }
            if s.is_empty() {
                tracing::warn!(
                    "erlang:set_cookie/1 called with an empty-string cookie -- \
                     this is a security hazard for distributed nodes"
                );
            }
            let vm = current_or_fallback();
            if let Ok(mut store) = vm.cookies.write() {
                store.default_cookie = s;
            }
            Ok(atom_true())
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_cookie_atom(
    args: BifArgs<'_>,
    index: usize,
) -> Result<Option<erly_symbols::Atom>, ExceptionSpec> {
    match args.with_term_ref(index, |value| value.as_atom()) {
        Ok(Ok(atom)) => Ok(atom),
        Ok(Err(dreamvm_term::RegionSetTermProjectionRejection::Allocation))
        | Err(dreamvm_bif_traits::BifArgAccessRejection::Projection(
            dreamvm_term::RegionSetTermProjectionRejection::Allocation,
        )) => Err(ExceptionSpec::SystemLimit),
        Ok(Err(_)) | Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_cookie_string(atom: &erly_symbols::Atom) -> Result<String, ExceptionSpec> {
    let mut value = String::new();
    value
        .try_reserve_exact(atom.as_str().len())
        .map_err(|_| ExceptionSpec::SystemLimit)?;
    value.push_str(atom.as_str());
    Ok(value)
}

/// Install the default cookie from one selected, source-free atom argument.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(module = "erlang", name = "set_cookie", arity = 1, cost = 1)]
pub fn bif_set_cookie_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let cookie = match selected_cookie_atom(args, 0) {
        Ok(Some(cookie)) => cookie,
        Ok(None) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("cookie badarg terminal");
        }
        Err(spec) => return call.raise(spec).expect("cookie projection terminal"),
    };
    if !is_alive_override() {
        return call
            .raise(ExceptionSpec::CookieDistributionNotStarted)
            .expect("cookie distribution terminal");
    }
    let cookie_value = match selected_cookie_string(&cookie) {
        Ok(value) => value,
        Err(spec) => return call.raise(spec).expect("cookie allocation terminal"),
    };
    if cookie_value.is_empty() {
        tracing::warn!("erlang:set_cookie/1 called with an empty-string cookie");
    }
    let vm = current_or_fallback();
    let Ok(mut store) = vm.cookies.write() else {
        return call
            .raise(ExceptionSpec::RustPanic)
            .expect("poisoned cookie store terminal");
    };
    let outcome = match call.return_prepared_atom(args, erly_symbols::Atom::known("true")) {
        Ok(outcome) => outcome,
        Err(_) => {
            drop(store);
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("prepared cookie result terminal");
        }
    };
    store.default_cookie = cookie_value;
    drop(store);
    outcome
}

/// `error(distribution_not_started)` -- the exception OTP's `auth` module raises
/// from `set_cookie/{1,2}` when the `auth` gen_server is not registered (i.e. the
/// node is not distributed). Class `error`, reason atom `distribution_not_started`.
///
/// OTP source: `lib/kernel/src/auth.erl` `set_cookie/{1,2}`
/// (`erlang:error(distribution_not_started)`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn distribution_not_started() -> Exception {
    Exception::error(atom(b"distribution_not_started"))
}

// ---------------------------------------------------------------------------
// erlang:set_cookie/2
// ---------------------------------------------------------------------------

/// `erlang:set_cookie/2` -- set the cookie for a specific node.
///
/// Writes a per-node override into the cookie store. Returns `true`.
///
/// OTP: `set_cookie(Node, C) when Node =/= nonode@nohost, is_atom(Node),
///   is_atom(C) -> auth:set_cookie(Node, C)`. Raises `badarg` when Node is
/// `nonode@nohost`; OTP's fallback `badarg_with_info/1` owns this failure.
///
/// `auth:set_cookie/2` has a first clause `set_cookie(Node, Cookie) when Node
/// =:= node() -> set_cookie(Cookie)`, so naming the *local* node sets the
/// VM-wide default rather than a per-node override. That is the form
/// `auth:cookie/1` and every harness that configures its own cookie
/// programmatically uses, and it is what makes the new cookie apply to
/// subsequent connections to *all* peers.
///
/// `auth:set_cookie/2` likewise raises `error(distribution_not_started)` when
/// distribution is not running (it delegates to `set_cookie/1` for the local
/// node, and checks `whereis(auth)` for a remote node -- both error on a
/// non-distributed node). The `erlang.erl` argument guards run first, so a
/// `nonode@nohost` / non-atom argument still trips `badarg` ahead of the
/// distribution check.
///
/// OTP source: `erts/preloaded/src/erlang.erl` `set_cookie/2` ->
/// `lib/kernel/src/auth.erl` `set_cookie/2`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(module = "erlang", name = "set_cookie", arity = 2, cost = 1)]
pub fn bif_set_cookie_2(node: Term, cookie: Term) -> Result<Term, Exception> {
    let node_str = match node.view() {
        ReprView::Atom(a) => {
            if a.atom().as_str() == "nonode@nohost" {
                return Err(Exception::badarg_no_interner());
            }
            a.atom().as_str().to_owned()
        }
        _ => return Err(Exception::badarg_no_interner()),
    };
    let cookie_str = match cookie.view() {
        ReprView::Atom(a) => a.atom().as_str().to_owned(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    // Args validated; now the distribution precondition. A non-distributed node
    // has no `auth` gen_server, so the cookie is never stored.
    if !is_alive_override() {
        return Err(distribution_not_started());
    }
    let vm = current_or_fallback();
    if let Ok(mut store) = vm.cookies.write() {
        if is_local_node(&node_str) {
            // `auth:set_cookie(Node, C) when Node =:= node() -> set_cookie(C)`.
            // Drop any stale override recorded for this name before it became
            // ours, so `get_cookie(node())` and `get_cookie()` cannot disagree
            // (OTP reconciles the same way in `auth`'s `sync_cookie`).
            store.per_node.remove(&node_str);
            store.default_cookie = cookie_str;
        } else {
            store.per_node.insert(node_str, cookie_str);
        }
    }
    Ok(atom_true())
}

/// Set a selected node's override, or its default when it names this VM.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(module = "erlang", name = "set_cookie", arity = 2, cost = 1)]
pub fn bif_set_cookie_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let node = match selected_cookie_atom(args, 0) {
        Ok(Some(node)) if node.as_str() != "nonode@nohost" => node,
        Ok(_) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("cookie node badarg terminal");
        }
        Err(spec) => return call.raise(spec).expect("cookie node projection terminal"),
    };
    let cookie = match selected_cookie_atom(args, 1) {
        Ok(Some(cookie)) => cookie,
        Ok(None) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("cookie badarg terminal");
        }
        Err(spec) => return call.raise(spec).expect("cookie projection terminal"),
    };
    if !is_alive_override() {
        return call
            .raise(ExceptionSpec::CookieDistributionNotStarted)
            .expect("cookie distribution terminal");
    }
    let node_value = match selected_cookie_string(&node) {
        Ok(value) => value,
        Err(spec) => return call.raise(spec).expect("cookie node allocation terminal"),
    };
    let cookie_value = match selected_cookie_string(&cookie) {
        Ok(value) => value,
        Err(spec) => return call.raise(spec).expect("cookie allocation terminal"),
    };
    let local = is_local_node(&node_value);
    let vm = current_or_fallback();
    let Ok(mut store) = vm.cookies.write() else {
        return call
            .raise(ExceptionSpec::RustPanic)
            .expect("poisoned cookie store terminal");
    };
    if !local && store.per_node.try_reserve(1).is_err() {
        drop(store);
        return call
            .raise(ExceptionSpec::SystemLimit)
            .expect("cookie override allocation terminal");
    }
    let outcome = match call.return_prepared_atom(args, erly_symbols::Atom::known("true")) {
        Ok(outcome) => outcome,
        Err(_) => {
            drop(store);
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("prepared cookie result terminal");
        }
    };
    if local {
        store.per_node.remove(&node_value);
        store.default_cookie = cookie_value;
    } else {
        store.per_node.insert(node_value, cookie_value);
    }
    drop(store);
    outcome
}

/// Whether `node_str` names the node this VM is currently running as.
///
/// `auth:set_cookie/2` and `auth:get_cookie/1` both special-case `Node =:=
/// node()`, routing to the VM-wide default cookie instead of the per-node
/// override table.
fn is_local_node(node_str: &str) -> bool {
    live_node_atom().is_some_and(|node| node.as_bytes() == node_str.as_bytes())
}

// ---------------------------------------------------------------------------
// erlang:get_cookie/0
// ---------------------------------------------------------------------------

/// `erlang:get_cookie/0` -- return the default cookie, or `nocookie`.
///
/// OTP: `auth:get_cookie()` returns `nocookie` when `whereis(auth)` is
/// `undefined` -- i.e. on a non-distributed node, regardless of any cookie
/// loaded from `~/.erlang.cookie` or an init arg. DREAM mirrors that: on a
/// non-distributed node `get_cookie/0` is always `nocookie`; once distribution
/// is up it returns the seeded default cookie.
///
/// OTP source: `erts/preloaded/src/erlang.erl` `get_cookie/0` ->
/// `lib/kernel/src/auth.erl` `get_cookie/0`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(module = "erlang", name = "get_cookie", arity = 0, cost = 1)]
pub fn bif_get_cookie_0() -> Result<Term, Exception> {
    // OTP: `whereis(auth) =:= undefined` -> `nocookie` on a non-distributed node.
    if !is_alive_override() {
        return Ok(atom(b"nocookie"));
    }
    let cookie = get_default_cookie();
    if cookie.is_empty() {
        return Ok(atom(b"nocookie"));
    }
    let a = erly_symbols::Atom::from_utf8(cookie.as_bytes())
        .map_err(|_| Exception::badarg_no_interner())?;
    Ok(Term::atom(a))
}

/// Read the VM's default distribution cookie into the selected destination.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(module = "erlang", name = "get_cookie", arity = 0, cost = 1)]
pub fn bif_get_cookie_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    // OTP's auth process is absent before distribution starts, even when the
    // daemon has already seeded a cookie for a future distributed node.
    let cookie = if is_alive_override() {
        get_default_cookie()
    } else {
        String::new()
    };
    let atom = if cookie.is_empty() {
        erly_symbols::Atom::known("nocookie")
    } else {
        match erly_symbols::Atom::from_utf8(cookie.as_bytes()) {
            Ok(atom) => atom,
            Err(_) => {
                return call
                    .raise(ExceptionSpec::Badarg)
                    .expect("an invalid cookie leaves the exception terminal available");
            }
        }
    };
    call.return_built(args, &[], move |builder| {
        let result = builder.atom(atom)?;
        builder.select(result)
    })
    .unwrap_or_else(|_| {
        call.raise(ExceptionSpec::SystemLimit)
            .expect("a rejected cookie result leaves the exception terminal available")
    })
}

// ---------------------------------------------------------------------------
// erlang:get_cookie/1
// ---------------------------------------------------------------------------

/// `erlang:get_cookie/1` -- return the cookie for a specific node.
///
/// Returns the per-node cookie when one was set via `set_cookie/2`, else
/// the default cookie. Returns the atom `nocookie` when no cookie is
/// configured, or whenever the node is not distributed (OTP: `whereis(auth)`
/// is `undefined`). The `is_atom(Node)` guard in `erlang.erl` runs first, so a
/// non-atom argument trips `badarg` ahead of the distribution check.
///
/// `auth:get_cookie(Node) when Node =:= node() -> get_cookie()`: asking for the
/// local node's cookie is asking for the default, never for an override.
///
/// OTP source: `erts/preloaded/src/erlang.erl` `get_cookie/1` ->
/// `lib/kernel/src/auth.erl` `get_cookie/1`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(module = "erlang", name = "get_cookie", arity = 1, cost = 1)]
pub fn bif_get_cookie_1(node: Term) -> Result<Term, Exception> {
    let node_str = match node.view() {
        ReprView::Atom(a) => a.atom().as_str().to_owned(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    // OTP: `whereis(auth) =:= undefined` -> `nocookie` on a non-distributed node.
    if !is_alive_override() {
        return Ok(atom(b"nocookie"));
    }
    let local = is_local_node(&node_str);
    let vm = current_or_fallback();
    let cookie = vm
        .cookies
        .read()
        .map(|s| {
            if local {
                return s.default_cookie.clone();
            }
            s.per_node
                .get(&node_str)
                .cloned()
                .unwrap_or_else(|| s.default_cookie.clone())
        })
        .unwrap_or_default();
    if cookie.is_empty() {
        return Ok(atom(b"nocookie"));
    }
    let a = erly_symbols::Atom::from_utf8(cookie.as_bytes())
        .map_err(|_| Exception::badarg_no_interner())?;
    Ok(Term::atom(a))
}

/// Read one node's cookie through the selected destination owner.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(module = "erlang", name = "get_cookie", arity = 1, cost = 1)]
pub fn bif_get_cookie_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    // The erlang.erl atom guard precedes auth's distribution-state check.
    let node = match args.with_term_ref(0, |value| value.as_atom()) {
        Ok(Ok(Some(node))) => node,
        Ok(Ok(None)) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("a non-atom node leaves the exception terminal available");
        }
        Ok(Err(dreamvm_term::RegionSetTermProjectionRejection::Allocation))
        | Err(dreamvm_bif_traits::BifArgAccessRejection::Projection(
            dreamvm_term::RegionSetTermProjectionRejection::Allocation,
        )) => {
            return call
                .raise(ExceptionSpec::SystemLimit)
                .expect("a rejected node projection leaves the exception terminal available");
        }
        Ok(Err(_)) | Err(_) => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("an invalid node projection leaves the exception terminal available");
        }
    };
    let cookie = if is_alive_override() {
        let local = is_local_node(node.as_str());
        current_or_fallback()
            .cookies
            .read()
            .map(|store| {
                if local {
                    store.default_cookie.clone()
                } else {
                    store
                        .per_node
                        .get(node.as_str())
                        .cloned()
                        .unwrap_or_else(|| store.default_cookie.clone())
                }
            })
            .unwrap_or_default()
    } else {
        String::new()
    };
    let atom = if cookie.is_empty() {
        erly_symbols::Atom::known("nocookie")
    } else {
        match erly_symbols::Atom::from_utf8(cookie.as_bytes()) {
            Ok(atom) => atom,
            Err(_) => {
                return call
                    .raise(ExceptionSpec::Badarg)
                    .expect("an invalid cookie leaves the exception terminal available");
            }
        }
    };
    call.return_atom(args, atom).unwrap_or_else(|_| {
        call.raise(ExceptionSpec::SystemLimit)
            .expect("a rejected cookie result leaves the exception terminal available")
    })
}

// ---------------------------------------------------------------------------
// Charlist helper
// ---------------------------------------------------------------------------

/// Walk a proper charlist and collect it as a Rust `String`.
///
/// Returns `Err(badarg)` for:
/// - Non-integer list elements.
/// - Negative integers.
/// - Codepoints that are not valid Unicode scalar values (surrogates
///   0xD800..=0xDFFF, or values > 0x10FFFF).
/// - Improper list tails (non-nil terminator).
///
/// Mirrors OTP's `erts_unicode_list_to_buf` used in the `erlang:halt` charlist
/// path (`bif.c:4363`). Binaries are not accepted -- OTP halt only takes
/// charlists, not binaries.
///
/// OTP source: `erts/emulator/beam/bif.c` `halt_2`, lines 4363-4377.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn collect_halt_charlist(term: &Term) -> Result<String, Exception> {
    let mut buf = String::new();
    let mut cur = term;
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                match cell_h.view() {
                    ReprView::Int(cp) if cp >= 0 => match char::from_u32(cp as u32) {
                        Some(ch) => buf.push(ch),
                        None => return Err(Exception::badarg_no_interner()),
                    },
                    _ => return Err(Exception::badarg_no_interner()),
                }
                cur = cell_t;
            }
            // Improper list tail.
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
    Ok(buf)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use super::*;
    use dreamvm_error::Class;

    fn atom_term(s: &'static str) -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("valid atom"))
    }

    /// Run `f` against a fresh per-test `VmRegistries` so each test owns its
    /// own node pool / flags / disconnect queue / cookie store / `is_alive`
    /// flag, installed via `set_current_vm`. The BIF read/write helpers route
    /// through `current_or_fallback`, which resolves to this fresh Arc; the
    /// thread-local is per-thread, so parallel test threads see two different
    /// `Arc`s and no inter-test serialisation is needed. Replaces the former
    /// `test_global_lock` now that every lifecycle static it guarded is per-VM.
    fn with_test_vm<F: FnOnce()>(f: F) {
        let vm = std::sync::Arc::new(crate::vm_registries::VmRegistries::new());
        crate::vm_registries::set_current_vm(vm);
        f();
        crate::vm_registries::clear_current_vm();
    }

    /// Run `f` with the per-VM `is_alive` flag forced to `alive`. The cookie
    /// BIFs gate on this flag (OTP's `whereis(auth)` precondition), so the
    /// store-success tests must run "distributed". Runs against a fresh
    /// per-test VM (no restore needed; the VM is dropped on exit).
    fn with_alive<F: FnOnce()>(alive: bool, f: F) {
        with_test_vm(|| {
            set_is_alive_override(alive);
            f();
        });
    }

    #[test]
    fn connect_requests_follow_the_current_vm_state() {
        let vm_a = std::sync::Arc::new(crate::vm_registries::VmRegistries::new());
        let vm_b = std::sync::Arc::new(crate::vm_registries::VmRegistries::new());
        seed_node_alive(&vm_a, true);
        seed_node_alive(&vm_b, true);

        crate::vm_registries::set_current_vm(std::sync::Arc::clone(&vm_a));
        let mut waiter_a = request_connect_node("same-peer@host").expect("A request");
        crate::vm_registries::set_current_vm(std::sync::Arc::clone(&vm_b));
        let mut waiter_b = request_connect_node("same-peer@host").expect("B request");
        crate::vm_registries::clear_current_vm();

        let request_a = drain_connect_requests_on(&vm_a.connect_state)
            .pop()
            .expect("A queued request");
        (request_a.reply.expect("A reply"))(true);
        assert_eq!(waiter_a.try_recv(), Ok(true));
        assert!(matches!(
            waiter_b.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));
        assert_eq!(vm_b.connect_state.depth(), 1);
    }

    /// OTP's defaults with the `shortnames` name domain -- the option set
    /// `net_kernel:start(Name, #{name_domain => shortnames})` produces.
    fn shortnames_opts() -> NetKernelStartOpts {
        NetKernelStartOpts {
            longnames: false,
            ..NetKernelStartOpts::default()
        }
    }

    #[test]
    fn net_kernel_start_queues_and_replies_are_vm_owned() {
        let vm_a = std::sync::Arc::new(crate::vm_registries::VmRegistries::new());
        let vm_b = std::sync::Arc::new(crate::vm_registries::VmRegistries::new());
        let mut waiter_a =
            request_net_kernel_start(&vm_a.net_kernel_start_queue, "a", shortnames_opts())
                .expect("A request");
        let mut waiter_b = request_net_kernel_start(
            &vm_b.net_kernel_start_queue,
            "b",
            NetKernelStartOpts::default(),
        )
        .expect("B request");

        let requests_a = drain_net_kernel_start_requests(&vm_a.net_kernel_start_queue);
        assert_eq!(requests_a.len(), 1);
        assert_eq!(requests_a[0].name, "a");
        assert!(!requests_a[0].opts.longnames);
        assert!(vm_a.net_kernel_start_queue.is_empty());
        assert_eq!(vm_b.net_kernel_start_queue.len(), 1);
        assert!(matches!(
            waiter_b.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));

        let domain_a = dreamvm_term::VmIdentityDomain::new();
        let domain_b = dreamvm_term::VmIdentityDomain::new();
        let reply_a = domain_a.mint_pid(41, 0).expect("valid local pid");
        requests_a
            .into_iter()
            .next()
            .expect("A request")
            .reply
            .send(Ok(reply_a.clone()))
            .expect("A waiter live");
        let received_a = waiter_a
            .try_recv()
            .expect("A reply ready")
            .expect("A start succeeded");
        assert_eq!(received_a, reply_a);
        assert_eq!(received_a.local_parts(&domain_a), Some((41, 0)));
        assert_eq!(
            received_a.local_parts(&domain_b),
            None,
            "the reply channel must retain the originating VM identity"
        );

        let requests_b = drain_net_kernel_start_requests(&vm_b.net_kernel_start_queue);
        assert_eq!(requests_b.len(), 1);
        assert_eq!(requests_b[0].name, "b");
        assert!(requests_b[0].opts.longnames);
    }

    #[test]
    fn net_kernel_start_reply_survives_current_vm_context_clear() {
        let vm = std::sync::Arc::new(crate::vm_registries::VmRegistries::new());
        crate::vm_registries::set_current_vm(std::sync::Arc::clone(&vm));
        let mut waiter =
            request_net_kernel_start(&vm.net_kernel_start_queue, "ctx", shortnames_opts())
                .expect("request");
        crate::vm_registries::clear_current_vm();

        let request = drain_net_kernel_start_requests(&vm.net_kernel_start_queue)
            .pop()
            .expect("queued request");
        let domain = dreamvm_term::VmIdentityDomain::new();
        let reply = domain.mint_pid(42, 0).expect("valid local pid");
        request.reply.send(Ok(reply.clone())).expect("waiter live");
        let received = waiter
            .try_recv()
            .expect("reply ready")
            .expect("start succeeded");
        assert_eq!(received, reply);
        assert_eq!(
            received.local_parts(&domain),
            Some((42, 0)),
            "clearing the routing context must not erase reply provenance"
        );
    }

    #[test]
    fn net_kernel_stop_queue_and_owner_gate_are_vm_owned() {
        let vm_a = std::sync::Arc::new(crate::vm_registries::VmRegistries::new());
        let vm_b = std::sync::Arc::new(crate::vm_registries::VmRegistries::new());
        seed_dynamic_distribution_stop_allowed(&vm_a, true);
        assert!(dynamic_distribution_stop_allowed(&vm_a));
        assert!(!dynamic_distribution_stop_allowed(&vm_b));

        let mut reply =
            request_net_kernel_stop(&vm_a.net_kernel_stop_queue).expect("A stop request");
        assert_eq!(vm_a.net_kernel_stop_queue.len(), 1);
        assert!(vm_b.net_kernel_stop_queue.is_empty());
        let request = drain_net_kernel_stop_requests(&vm_a.net_kernel_stop_queue)
            .pop()
            .expect("A request");
        request.reply.send(Ok(())).expect("live receiver");
        assert!(matches!(reply.try_recv(), Ok(Ok(()))));
    }

    #[test]
    fn distribution_reset_restores_bif_visible_nonode_state() {
        let vm = std::sync::Arc::new(crate::vm_registries::VmRegistries::new());
        seed_node_alive(&vm, true);
        seed_dynamic_node_name(&vm, true);
        seed_live_node(&vm, "active@host");
        seed_node_creation(&vm, 17);
        seed_dynamic_distribution_stop_allowed(&vm, true);
        update_node_pool_on(
            &vm,
            vec![("visible@host".to_owned(), 1, 11)],
            vec![("hidden@host".to_owned(), 2, 12)],
        );

        reset_distribution_incarnation(&vm);

        assert!(!vm.is_alive.load(std::sync::atomic::Ordering::Relaxed));
        assert!(
            !vm.dynamic_node_name
                .load(std::sync::atomic::Ordering::Relaxed)
        );
        assert!(vm.live_node.read().unwrap().is_none());
        assert_eq!(
            vm.node_creation.load(std::sync::atomic::Ordering::Relaxed),
            0
        );
        assert!(!dynamic_distribution_stop_allowed(&vm));
        let peers = connected_peers_snapshot_on(&vm);
        assert!(peers.visible.is_empty() && peers.hidden.is_empty());
    }

    #[test]
    fn set_cookie_1_stores_and_get_cookie_0_reads_back() {
        with_alive(true, || {
            let cookie = atom_term("test_secret_abc");
            let result = bif_set_cookie_1_inner(cookie);
            assert!(result.is_ok());
            let got = bif_get_cookie_0_inner();
            assert!(got.is_ok());
            // The returned term is an atom matching the cookie.
            let got_term = got.unwrap();
            match got_term.view() {
                ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "test_secret_abc"),
                other => panic!("expected atom, got {other:?}"),
            }
        });
    }

    #[test]
    fn set_cookie_2_per_node_override() {
        with_alive(true, || {
            let node = atom_term("peer@host");
            let cookie = atom_term("peer_secret_xyz");
            let result = bif_set_cookie_2_inner(node.clone(), cookie);
            assert!(result.is_ok());
            let got = bif_get_cookie_1_inner(node);
            assert!(got.is_ok());
            match got.unwrap().view() {
                ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "peer_secret_xyz"),
                other => panic!("expected atom, got {other:?}"),
            }
        });
    }

    #[test]
    fn get_cookie_0_returns_nocookie_when_empty() {
        with_alive(true, || {
            // Seed with empty so we know the state. Uses the fallback Arc
            // (no slot active in unit-test context).
            let vm = crate::vm_registries::current_or_fallback();
            seed_default_cookie(&vm, "");
            let got = bif_get_cookie_0_inner();
            assert!(got.is_ok());
            match got.unwrap().view() {
                ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "nocookie"),
                other => panic!("expected nocookie atom, got {other:?}"),
            }
        });
    }

    /// OTP contract (non-distributed node): `auth:set_cookie/1` errors with
    /// `distribution_not_started` because `whereis(auth)` is `undefined`, and
    /// no cookie is stored. DREAM gates the BIF on the same `is_alive` flag.
    #[test]
    fn set_cookie_1_errors_distribution_not_started_when_not_alive() {
        with_alive(false, || {
            let vm = crate::vm_registries::current_or_fallback();
            seed_default_cookie(&vm, "");
            let result = bif_set_cookie_1_inner(atom_term("should_not_store"));
            let exc = result.expect_err("set_cookie/1 must error when not distributed");
            assert_eq!(exc.class, Class::Error);
            match exc.value.view() {
                ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "distribution_not_started"),
                other => panic!("expected distribution_not_started atom, got {other:?}"),
            }
            // The cookie must NOT have been stored on the failing path.
            assert_eq!(get_default_cookie(), "");
        });
    }

    /// Argument-type `badarg` takes precedence over the distribution check, so a
    /// non-atom cookie still raises `badarg` (not `distribution_not_started`)
    /// even when not distributed -- the `is_atom(C)` guard runs first in OTP.
    #[test]
    fn set_cookie_1_badarg_precedes_distribution_check() {
        with_alive(false, || {
            let result = bif_set_cookie_1_inner(Term::from(42i64));
            let exc = result.expect_err("non-atom cookie must badarg");
            assert_eq!(exc.class, Class::Error);
            match exc.value.view() {
                ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "badarg"),
                other => panic!("expected badarg, got {other:?}"),
            }
        });
    }

    /// `set_cookie/2` for a real node likewise errors `distribution_not_started`
    /// when not distributed (OTP `auth:set_cookie/2` `whereis(auth)` undefined).
    #[test]
    fn set_cookie_2_errors_distribution_not_started_when_not_alive() {
        with_alive(false, || {
            let result =
                bif_set_cookie_2_inner(atom_term("peer@host"), atom_term("should_not_store"));
            let exc = result.expect_err("set_cookie/2 must error when not distributed");
            assert_eq!(exc.class, Class::Error);
            match exc.value.view() {
                ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "distribution_not_started"),
                other => panic!("expected distribution_not_started, got {other:?}"),
            }
        });
    }

    /// `get_cookie/0` returns `nocookie` on a non-distributed node regardless of
    /// any seeded cookie value (OTP: `whereis(auth)` undefined -> `nocookie`).
    #[test]
    fn get_cookie_0_returns_nocookie_when_not_alive() {
        with_alive(false, || {
            let vm = crate::vm_registries::current_or_fallback();
            seed_default_cookie(&vm, "some_seeded_cookie");
            let got = bif_get_cookie_0_inner().expect("get_cookie/0 ok");
            match got.view() {
                ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "nocookie"),
                other => panic!("expected nocookie, got {other:?}"),
            }
        });
    }

    /// `get_cookie/1` returns `nocookie` on a non-distributed node, but a
    /// non-atom argument still trips `badarg` first (the `is_atom(Node)` guard).
    #[test]
    fn get_cookie_1_nocookie_when_not_alive_but_badarg_first() {
        with_alive(false, || {
            let vm = crate::vm_registries::current_or_fallback();
            seed_default_cookie(&vm, "seeded");
            let got = bif_get_cookie_1_inner(atom_term("a@b")).expect("ok");
            match got.view() {
                ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "nocookie"),
                other => panic!("expected nocookie, got {other:?}"),
            }
            // Non-atom argument: badarg precedes the distribution check.
            let bad = bif_get_cookie_1_inner(Term::from(42i64));
            assert!(bad.is_err());
        });
    }

    #[test]
    fn set_cookie_1_rejects_non_atom() {
        let bad = Term::from(42i64);
        let result = bif_set_cookie_1_inner(bad);
        assert!(result.is_err());
    }

    #[test]
    fn set_cookie_2_rejects_nonode_nohost() {
        let nonode = atom_term("nonode@nohost");
        let cookie = atom_term("anything");
        let result = bif_set_cookie_2_inner(nonode, cookie);
        assert!(result.is_err());
    }

    #[test]
    fn disconnect_node_returns_ignored_when_not_alive() {
        with_test_vm(|| {
            // Ensure distribution is not active.
            set_is_alive_override(false);
            let node = atom_term("some_node@host");
            let result = bif_disconnect_node_inner(node);
            assert!(result.is_ok());
            match result.unwrap().view() {
                ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "ignored"),
                other => panic!("expected ignored atom, got {other:?}"),
            }
        });
    }

    #[test]
    fn disconnect_node_returns_true_and_queues_when_alive() {
        with_test_vm(|| {
            // Temporarily set IS_ALIVE_OVERRIDE so the BIF thinks distribution is running.
            let was_alive = is_alive_override();
            set_is_alive_override(true);
            // Seed the node pool snapshot so the BIF sees "peer@host" as connected.
            update_node_pool(vec![("peer@host".to_owned(), 1, 11)], vec![]);
            // Drain any pre-existing requests so we get a clean count.
            let _ = drain_disconnect_requests();

            let node = atom_term("peer@host");
            let result = bif_disconnect_node_inner(node);
            assert!(result.is_ok());
            match result.unwrap().view() {
                ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "true"),
                other => panic!("expected true atom, got {other:?}"),
            }
            // Verify the request was queued.
            let drained = drain_disconnect_requests();
            assert_eq!(
                drained,
                vec!["peer@host"],
                "disconnect request should be queued"
            );

            // Restore pool and alive flag.
            update_node_pool(vec![], vec![]);
            set_is_alive_override(was_alive);
        });
    }

    #[test]
    fn disconnect_node_returns_false_when_node_not_connected() {
        with_test_vm(|| {
            let was_alive = is_alive_override();
            set_is_alive_override(true);
            // Pool is empty -- "ghost@host" is not connected.
            update_node_pool(vec![], vec![]);

            let node = atom_term("ghost@host");
            let result = bif_disconnect_node_inner(node).expect("no exception expected");
            match result.view() {
                ReprView::Atom(a) => assert_eq!(
                    a.atom().as_str(),
                    "false",
                    "not-connected node must return false"
                ),
                other => panic!("expected false atom, got {other:?}"),
            }
            // Nothing should have been queued.
            assert!(
                drain_disconnect_requests().is_empty(),
                "no disconnect request should be queued for an unconnected node"
            );

            set_is_alive_override(was_alive);
        });
    }

    #[test]
    fn disconnect_node_self_returns_ignored_when_not_alive() {
        with_test_vm(|| {
            let was_alive = is_alive_override();
            // Self-disconnect when distribution is NOT started: ignored.
            // OTP: net_kernel:request/1 returns `ignored` when net_kernel is not
            // registered (erlang.erl doc: "If the local node is not alive,
            // `ignored` is returned.").
            set_is_alive_override(false);
            // The local node is "nonode@nohost" when LIVE_NODE_ATOM is unset.
            let self_node = atom_term("nonode@nohost");
            let result = bif_disconnect_node_inner(self_node).expect("no exception expected");
            match result.view() {
                ReprView::Atom(a) => assert_eq!(
                    a.atom().as_str(),
                    "ignored",
                    "self-disconnect when not alive must return ignored"
                ),
                other => panic!("expected ignored atom, got {other:?}"),
            }
            set_is_alive_override(was_alive);
        });
    }

    #[test]
    fn disconnect_node_self_returns_false_when_alive() {
        with_test_vm(|| {
            let was_alive = is_alive_override();
            // Self-disconnect when distribution IS running: false.
            // OTP: net_kernel handle_call({disconnect, Node}, ...) when Node =:= node()
            // replies {reply, false, State} (net_kernel.erl:1184-1185).
            set_is_alive_override(true);
            // The local node is "nonode@nohost" when LIVE_NODE_ATOM is unset.
            let self_node = atom_term("nonode@nohost");
            let result = bif_disconnect_node_inner(self_node).expect("no exception expected");
            match result.view() {
                ReprView::Atom(a) => assert_eq!(
                    a.atom().as_str(),
                    "false",
                    "self-disconnect when alive must return false per OTP net_kernel"
                ),
                other => panic!("expected false atom, got {other:?}"),
            }
            set_is_alive_override(was_alive);
        });
    }

    #[test]
    fn disconnect_node_returns_false_for_hidden_peer_absent_from_pool() {
        with_test_vm(|| {
            let was_alive = is_alive_override();
            set_is_alive_override(true);
            // Seed only a hidden peer; asking about a different node returns false.
            update_node_pool(vec![], vec![("hidden@host".to_owned(), 2, 12)]);

            let node = atom_term("other@host");
            let result = bif_disconnect_node_inner(node).expect("no exception expected");
            match result.view() {
                ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "false"),
                other => panic!("expected false atom, got {other:?}"),
            }

            // Cleanup.
            update_node_pool(vec![], vec![]);
            set_is_alive_override(was_alive);
        });
    }

    #[test]
    fn disconnect_node_returns_true_for_hidden_connected_peer() {
        with_test_vm(|| {
            let was_alive = is_alive_override();
            set_is_alive_override(true);
            // Seed as a hidden peer.
            update_node_pool(vec![], vec![("hidden@host".to_owned(), 3, 13)]);
            let _ = drain_disconnect_requests();

            let node = atom_term("hidden@host");
            let result = bif_disconnect_node_inner(node).expect("no exception expected");
            match result.view() {
                ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "true"),
                other => panic!("expected true atom, got {other:?}"),
            }
            let drained = drain_disconnect_requests();
            assert_eq!(drained, vec!["hidden@host"]);

            update_node_pool(vec![], vec![]);
            set_is_alive_override(was_alive);
        });
    }

    #[test]
    fn disconnect_node_rejects_non_atom() {
        let bad = Term::from(42i64);
        let result = bif_disconnect_node_inner(bad);
        assert!(result.is_err());
    }

    // ---- parse_halt_status ----

    fn charlist_term(s: &str) -> Term {
        // Build a proper charlist from the string's Unicode codepoints.
        let mut acc = Term::nil();
        for ch in s.chars().rev() {
            acc = Term::cons(Term::from(ch as i64), acc);
        }
        acc
    }

    #[test]
    fn parse_halt_status_exit_code_zero() {
        // halt(0) -> ExitCode(0). OTP: erlang:halt(0) exits with code 0.
        let result = parse_halt_status(&Term::from(0i64));
        assert_eq!(result.unwrap(), HaltAction::ExitCode(0));
    }

    #[test]
    fn parse_halt_status_exit_code_255() {
        // halt(255) -> ExitCode(255). Common POSIX max (OS honors low 8 bits).
        let result = parse_halt_status(&Term::from(255i64));
        assert_eq!(result.unwrap(), HaltAction::ExitCode(255));
    }

    #[test]
    fn parse_halt_status_accepts_large_int() {
        // OTP accepts integers > 255 (bif.c:4340 masks with INT_MAX).
        // halt(256) is valid per OTP; the OS truncates at the platform level.
        let result = parse_halt_status(&Term::from(256i64));
        assert_eq!(result.unwrap(), HaltAction::ExitCode(256));
    }

    #[test]
    fn parse_halt_status_masks_to_i32_max() {
        // Any non-negative integer is accepted; masked with i32::MAX.
        // (i32::MAX + 1) & i32::MAX == 0.
        let result = parse_halt_status(&Term::from(i32::MAX as i64 + 1));
        assert_eq!(result.unwrap(), HaltAction::ExitCode(0));
    }

    #[test]
    fn parse_halt_status_rejects_negative() {
        // halt(-1) -> badarg. OTP: term_to_Uint_mask returns 0 for negatives.
        let result = parse_halt_status(&Term::from(-1i64));
        assert!(result.is_err(), "negative integer must be badarg");
    }

    #[test]
    fn parse_halt_status_abort_atom() {
        // halt(abort) -> Abort.
        let result = parse_halt_status(&atom_term("abort"));
        assert_eq!(result.unwrap(), HaltAction::Abort);
    }

    #[test]
    fn parse_halt_status_rejects_non_abort_atom() {
        // Only `abort` is a valid atom for halt; other atoms are badarg.
        let result = parse_halt_status(&atom_term("stop"));
        assert!(result.is_err(), "non-abort atom must be badarg");
    }

    #[test]
    fn parse_halt_status_charlist_slogan() {
        // halt("oops") -> SloganExit("oops"), exits with code 1.
        // OTP: erts_exit(ERTS_DUMP_EXIT, ...) -> exit(1) after crash dump.
        let result = parse_halt_status(&charlist_term("oops"));
        assert_eq!(result.unwrap(), HaltAction::SloganExit("oops".to_owned()));
    }

    #[test]
    fn parse_halt_status_empty_charlist() {
        // halt([]) -> SloganExit(""). Empty list is a valid charlist in OTP.
        let result = parse_halt_status(&Term::nil());
        assert_eq!(result.unwrap(), HaltAction::SloganExit(String::new()));
    }

    #[test]
    fn parse_halt_status_unicode_charlist() {
        // OTP's erts_unicode_list_to_buf accepts any valid Unicode scalar value.
        let result = parse_halt_status(&charlist_term("\u{263A}"));
        assert_eq!(
            result.unwrap(),
            HaltAction::SloganExit("\u{263A}".to_owned())
        );
    }

    #[test]
    fn parse_halt_status_rejects_surrogate_codepoint() {
        // Surrogates (0xD800..=0xDFFF) are not valid Unicode scalar values.
        // OTP's erts_unicode_list_to_buf rejects them; DREAM must too.
        let surrogate = Term::cons(Term::from(0xD800_i64), Term::nil());
        let result = parse_halt_status(&surrogate);
        assert!(result.is_err(), "surrogate codepoint must be badarg");
    }

    #[test]
    fn parse_halt_status_rejects_non_integer_in_charlist() {
        // A non-integer element in the charlist -> badarg.
        let list = Term::cons(atom_term("not_an_int"), Term::nil());
        let result = parse_halt_status(&list);
        assert!(
            result.is_err(),
            "non-integer charlist element must be badarg"
        );
    }

    #[test]
    fn parse_halt_status_rejects_binary() {
        // OTP halt_2 does not accept binaries -- only charlists and integers.
        let result = parse_halt_status(&Term::binary(b"msg".to_vec()));
        assert!(result.is_err(), "binary must be badarg for halt status");
    }

    #[test]
    fn parse_halt_status_rejects_float() {
        let result = parse_halt_status(&Term::float(1.5));
        assert!(result.is_err(), "float must be badarg");
    }

    // ---- parse_halt_options ----

    #[test]
    fn parse_halt_options_empty_list_defaults_flush_true() {
        // OTP `halt_2` initialises `int flush = 1`; an empty options list
        // leaves it true.
        assert!(
            parse_halt_options(&Term::nil()).unwrap(),
            "empty options must default to flush=true (OTP halt_2 default)"
        );
    }

    #[test]
    fn parse_halt_options_flush_true_returns_true() {
        let opt = Term::tuple(vec![atom_term("flush"), atom_term("true")]);
        let opts = Term::cons(opt, Term::nil());
        assert!(parse_halt_options(&opts).unwrap());
    }

    #[test]
    fn parse_halt_options_flush_false_returns_false() {
        let opt = Term::tuple(vec![atom_term("flush"), atom_term("false")]);
        let opts = Term::cons(opt, Term::nil());
        assert!(
            !parse_halt_options(&opts).unwrap(),
            "{{flush, false}} must report flush=false so halt exits immediately"
        );
    }

    #[test]
    fn parse_halt_options_flush_timeout_integer_keeps_flush_default() {
        let opt = Term::tuple(vec![atom_term("flush_timeout"), Term::from(5000i64)]);
        let opts = Term::cons(opt, Term::nil());
        // flush_timeout alone does not change the flush flag.
        assert!(parse_halt_options(&opts).unwrap());
    }

    #[test]
    fn parse_halt_options_flush_timeout_infinity_is_ok() {
        let opt = Term::tuple(vec![atom_term("flush_timeout"), atom_term("infinity")]);
        let opts = Term::cons(opt, Term::nil());
        assert!(parse_halt_options(&opts).is_ok());
    }

    #[test]
    fn parse_halt_options_rejects_flush_with_non_bool_value() {
        // {flush, 42} -- value must be true or false.
        let opt = Term::tuple(vec![atom_term("flush"), Term::from(42i64)]);
        let opts = Term::cons(opt, Term::nil());
        assert!(parse_halt_options(&opts).is_err());
    }

    #[test]
    fn parse_halt_options_rejects_unknown_key() {
        let opt = Term::tuple(vec![atom_term("unknown_opt"), atom_term("true")]);
        let opts = Term::cons(opt, Term::nil());
        assert!(
            parse_halt_options(&opts).is_err(),
            "unknown option key must be badarg"
        );
    }

    #[test]
    fn parse_halt_options_rejects_non_tuple_element() {
        let opts = Term::cons(atom_term("not_a_tuple"), Term::nil());
        assert!(parse_halt_options(&opts).is_err());
    }

    #[test]
    fn parse_halt_options_rejects_non_list() {
        assert!(parse_halt_options(&atom_term("flush")).is_err());
    }

    // ---- set_node_flag/2 + get_node_flag/1 ----

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn set_node_flag_hidden_returns_prev_and_stores() {
        with_test_vm(|| {
            // Reset flag to known state (false) before the test.
            let _ = bif_set_node_flag_2_inner(atom_term("hidden"), atom_term("false"));
            let _ = drain_node_flag_changes();

            // Set hidden = true; previous value should be false.
            let prev = bif_set_node_flag_2_inner(atom_term("hidden"), atom_term("true")).unwrap();
            match prev.view() {
                ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "false"),
                other => panic!("expected false atom, got {other:?}"),
            }

            // Read back via get_node_flag.
            let got = bif_get_node_flag_1_inner(atom_term("hidden")).unwrap();
            match got.view() {
                ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "true"),
                other => panic!("expected true atom, got {other:?}"),
            }

            // Change should be queued.
            let changes = drain_node_flag_changes();
            assert!(
                changes
                    .iter()
                    .any(|c| matches!(c, NodeFlagChange::Hidden(true))),
                "hidden=true change should be queued"
            );

            // Restore.
            let _ = bif_set_node_flag_2_inner(atom_term("hidden"), atom_term("false"));
            let _ = drain_node_flag_changes();
        });
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn set_node_flag_listen_false_implies_hidden_true() {
        with_test_vm(|| {
            // Reset flags.
            let _ = bif_set_node_flag_2_inner(atom_term("hidden"), atom_term("false"));
            let _ = bif_set_node_flag_2_inner(atom_term("listen"), atom_term("true"));
            let _ = drain_node_flag_changes();

            // Set listen=false; should also set hidden=true (OTP net_kernel.erl:984).
            let _ = bif_set_node_flag_2_inner(atom_term("listen"), atom_term("false")).unwrap();

            // hidden should now be true.
            let hidden = bif_get_node_flag_1_inner(atom_term("hidden")).unwrap();
            match hidden.view() {
                ReprView::Atom(a) => assert_eq!(
                    a.atom().as_str(),
                    "true",
                    "listen=false should imply hidden=true"
                ),
                other => panic!("expected true, got {other:?}"),
            }

            // Restore.
            let _ = bif_set_node_flag_2_inner(atom_term("hidden"), atom_term("false"));
            let _ = bif_set_node_flag_2_inner(atom_term("listen"), atom_term("true"));
            let _ = drain_node_flag_changes();
        });
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn set_node_flag_rejects_unknown_flag() {
        let result = bif_set_node_flag_2_inner(atom_term("unknown_flag"), atom_term("true"));
        assert!(result.is_err());
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn set_node_flag_rejects_non_atom_flag() {
        let result = bif_set_node_flag_2_inner(Term::from(42i64), atom_term("true"));
        assert!(result.is_err());
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn set_node_flag_rejects_non_boolean_value() {
        let result = bif_set_node_flag_2_inner(atom_term("hidden"), atom_term("yes"));
        assert!(result.is_err());
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn get_node_flag_rejects_unknown_flag() {
        let result = bif_get_node_flag_1_inner(atom_term("not_a_flag"));
        assert!(result.is_err());
    }

    // ---- setnode/2 ----

    #[test]
    fn is_node_name_shape_matches_otp() {
        // Valid: name@host, both parts present, single '@'.
        assert!(is_node_name("foo@bar"));
        assert!(is_node_name("nonode@nohost")); // valid SHAPE (rejected separately)
        assert!(is_node_name("a@127.0.0.1")); // host part may contain '.'
        // Invalid: empty name, empty host, no '@', or a second '@'.
        assert!(!is_node_name("foo"));
        assert!(!is_node_name("@host"));
        assert!(!is_node_name("name@"));
        assert!(!is_node_name("a@b@c"));
        assert!(!is_node_name(""));
        // Name part rejects non-[-_A-Za-z0-9] before the '@'.
        assert!(!is_node_name("na me@host"));
    }

    #[test]
    fn setnode_2_valid_shape_raises_badarg() {
        // DREAM has no live net_kernel handoff target, so a well-formed call
        // still raises badarg -- matching OTP on a node without net_kernel.
        let result = bif_setnode_2_inner(atom_term("foo@bar"), Term::from(1i64));
        assert!(result.is_err());
    }

    #[test]
    fn setnode_2_rejects_nonode_sentinel() {
        let result = bif_setnode_2_inner(atom_term("nonode@nohost"), Term::from(0i64));
        assert!(result.is_err());
    }

    #[test]
    fn setnode_2_rejects_bad_node_name_and_creation() {
        // Non-atom node name.
        assert!(bif_setnode_2_inner(Term::from(42i64), Term::from(1i64)).is_err());
        // Atom without '@'.
        assert!(bif_setnode_2_inner(atom_term("notanode"), Term::from(1i64)).is_err());
        // Negative / out-of-u32-range creation.
        assert!(bif_setnode_2_inner(atom_term("foo@bar"), Term::from(-1i64)).is_err());
        assert!(bif_setnode_2_inner(atom_term("foo@bar"), Term::from(1i64 << 40)).is_err());
        // Non-integer creation.
        assert!(bif_setnode_2_inner(atom_term("foo@bar"), atom_term("nope")).is_err());
    }

    // ---- update_node_pool + nodes BIFs ----

    #[test]
    fn update_node_pool_is_reflected_in_reads() {
        with_test_vm(|| {
            update_node_pool(
                vec![("visible_peer@host".to_owned(), 1u64, 11)],
                vec![("hidden_peer@host".to_owned(), 2u64, 12)],
            );
            let visible = read_visible_peers_bif();
            let hidden = read_hidden_peers_bif();
            assert!(visible.contains(&"visible_peer@host".to_owned()));
            assert!(hidden.contains(&"hidden_peer@host".to_owned()));
            assert_eq!(connected_peer_creation_bif("visible_peer@host"), Some(11));
            assert_eq!(connected_peer_creation_bif("hidden_peer@host"), Some(12));
            assert_eq!(connected_peer_creation_bif("disconnected@host"), None);
            // Clean up.
            update_node_pool(vec![], vec![]);
        });
    }
}
