//! Lifecycle BIFs: `erlang:halt/{0,1,2}`, `erlang:disconnect_node/1`,
//! `erlang:set_cookie/{1,2}`, `erlang:get_cookie/{0,1}`.
//!
//! Also hosts the cookie capability for unmanaged native runtimes. Managed
//! cookie calls use the actual registered OTP auth process.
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
//! `init:stop` uses, but without the application-shutdown walk). The selected
//! interpreter intercept owns `halt/2`: it uses that drain or calls the
//! immediate exit helper for `flush=false`, `abort`, and the slogan form.
//!
//! ## disconnect_node
//!
//! OTP's `erlang:disconnect_node/1` delegates to `net_kernel:disconnect/1`.
//! The BIF reads the VM's canonical node-entry directory for the `false`
//! (not-connected) case and queues the disconnect for
//! the event loop. Self-disconnect and non-distributed returns `ignored`.
//!
//! ## set_cookie / get_cookie
//!
//! OTP's `erlang:set_cookie/{1,2}` and `erlang:get_cookie/{0,1}` delegate to
//! the actual registered `auth` process through the original caller's apply
//! engine. Its accepted requests retain actor ordering and survive waiting
//! caller death. Native-only hosts without a supervised auth generation use
//! their original unmanaged cookie capability directly.
//!
//! Loaded auth owns raw values and arbitrary peer keys in its actual table.
//! Only distribution projects a selected cookie
//! to atom text; a present non-atom is an error, never an absent seed. An
//! explicitly empty atom and literal `nocookie` remain distinct.
//!
//! ## Node-entry reads
//!
//! Connected-peer and text-identity lookups read the VM's canonical node-entry
//! directory. Its live controller leases publish visibility, creation, and
//! connection identifier as part of peer installation. Native enumeration and
//! diagnostics borrow that same directory under one lock; no daemon snapshot
//! or connected-name mirror is maintained here.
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

use std::sync::Mutex;

use dreamvm_bif_macro::bif;

use dreamvm_bif_traits::{BifArgs, ExceptionSpec, NativeCall, RegionSetIntegerSignMagnitude};

use dreamvm_error::{Class, ResumeContext, ResumeDisposition, ResumeFailure, ResumeRecipe};

pub use dreamvm_resources::net_ticktime::{
    NetTicktimeReply, NetTicktimeReq, NetTicktimeSnapshot, NetTicktimeState,
};
use dreamvm_term::Pid;

use dreamvm_term::{RegionSetListItem, RegionSetListVisit, RegionSetNumber, RegionSetTermRef};

use crate::vm_registries::{current_or_fallback, with_current_or_fallback};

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
/// The explicit VM capability keeps independent embedded runtimes isolated.
///
/// # Errors
/// Returns an error when the input cannot form an atom or the original store
/// is unavailable. A rejected input leaves the prior seed unchanged.
pub fn seed_default_cookie(
    vm: &std::sync::Arc<crate::vm_registries::VmRegistries>,
    cookie: &str,
) -> Result<(), crate::vm_registries::CookieProjectionError> {
    use crate::vm_registries::CookieProjectionError as Error;
    let atom =
        erly_symbols::Atom::from_utf8(cookie.as_bytes()).map_err(|_| Error::InvalidCookie)?;
    let old = vm
        .cookies
        .write()
        .map_err(|_| Error::Unavailable)?
        .default_cookie
        .replace(dreamvm_term::OwnedTerm::portable_atom(atom));
    drop(old);
    Ok(())
}

/// Read the current default cookie through its distribution atom boundary.
///
/// # Errors
/// Returns an error for a present non-atom cookie or unavailable store.
pub fn get_default_cookie() -> Result<Option<String>, crate::vm_registries::CookieProjectionError> {
    get_default_cookie_for(&current_or_fallback())
}

/// Read the default cookie from the supplied VM without substituting a seed.
///
/// # Errors
/// Returns an error for a present non-atom cookie or unavailable store.
pub fn get_default_cookie_for(
    vm: &std::sync::Arc<crate::vm_registries::VmRegistries>,
) -> Result<Option<String>, crate::vm_registries::CookieProjectionError> {
    let store = vm
        .cookies
        .read()
        .map_err(|_| crate::vm_registries::CookieProjectionError::Unavailable)?;
    if matches!(store.owner, crate::vm_registries::CookieOwner::Absent) {
        return Ok(Some("nocookie".to_owned()));
    }
    crate::vm_registries::CookieStore::project(store.default_cookie.as_ref())
}

// ---------------------------------------------------------------------------
// Canonical node-entry reads
// ---------------------------------------------------------------------------

/// Connected peer names for native node observation.
///
/// The directory visitor allocates no intermediate snapshot. These native Vec
/// APIs retain their ordinary infallible output-allocation contract.
pub fn connected_node_names() -> Vec<String> {
    let vm = current_or_fallback();
    let mut names = Vec::new();
    vm.visit_connected_node_entries(|_| {}, |node, _| names.push(node.as_str().to_owned()));
    names
}

/// Whether this VM currently retains a connected controller for the name.
pub(crate) fn is_node_connected_bif(node_name: &str) -> bool {
    let Ok(node) = erly_symbols::Atom::from_utf8(node_name.as_bytes()) else {
        return false;
    };
    current_or_fallback().connected_node_entry(&node).is_some()
}

/// Current connected peer metadata for native distribution diagnostics.
#[derive(Debug, Default, Clone)]
pub struct ConnectedPeers {
    /// Peers that negotiated `DFLAG_PUBLISHED`, with their exact connection ID.
    pub visible: Vec<(String, u64)>,
    /// Peers without `DFLAG_PUBLISHED`, with their exact connection ID.
    pub hidden: Vec<(String, u64)>,
}

/// Visit the current VM's canonical directory and copy connected metadata.
pub fn connected_peers_snapshot() -> ConnectedPeers {
    connected_peers_snapshot_on(&current_or_fallback())
}

/// Copy connected metadata from the explicitly selected VM.
///
/// Off-slot diagnostics pass their actual registries. The borrow-only visitor
/// avoids a fallible temporary snapshot; output retains the existing native
/// infallible Vec allocation contract.
pub fn connected_peers_snapshot_on(vm: &crate::vm_registries::VmRegistries) -> ConnectedPeers {
    let mut peers = ConnectedPeers::default();
    vm.visit_connected_node_entries(
        |_| {},
        |node, entry| {
            let target = match entry.visibility {
                dreamvm_term::VmNodeVisibility::Visible => &mut peers.visible,
                dreamvm_term::VmNodeVisibility::Hidden => &mut peers.hidden,
            };
            target.push((node.as_str().to_owned(), u64::from(entry.connection_id)));
        },
    );
    peers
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

/// Per-VM variant for the daemon's off-slot drain. See
/// The canonical node-entry readers for why off-slot code passes an explicit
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
// erlang:halt/{0,1,2} -- supporting types and helpers
// ---------------------------------------------------------------------------

/// The action to take when a halt BIF call is validated.
///
/// Separates *validation* from *execution* so unit tests can exercise the
/// argument-parsing logic without terminating the process.
///
/// Produced by the halt status parsers and consumed by the interpreter's
/// `erlang:halt` intercept. The selected interpreter chooses scheduler drain
/// for a flushing integer status and immediate exit for the other forms.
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectedHaltParseError {
    /// The option list or one option violates OTP's accepted grammar.
    BadOptions,
    /// The status is neither an accepted exit code, abort atom, nor slogan.
    BadStatus,
    /// The retained argument cannot be projected from its current owner.
    Projection,
}

/// Parse the C BIF's option list before reading the status argument.
///
/// `bif.c::halt_2` accepts `flush_timeout` through `term_to_Uint32`. On
/// 64-bit OTP that accepts every nonnegative small, truncating to 32 bits,
/// and rejects bignums and `infinity`.
///
/// # Errors
///
/// Returns `BadOptions` for invalid options or `Projection` for an invalid owner view.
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
                            Ok::<_, dreamvm_term::RegionSetTermProjectionRejection>(0_u8)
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
                                    Ok::<_, dreamvm_term::RegionSetTermProjectionRejection>(Some(true))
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
                                    Ok::<_, dreamvm_term::RegionSetTermProjectionRejection>(
                                        value.as_small().is_some_and(|number| number >= 0),
                                    )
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
///
/// # Errors
///
/// Returns `BadStatus` for an invalid status or `Projection` for an invalid owner view.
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
// erlang:setnode/2 -- older distribution-setup form (local node activation)
// ---------------------------------------------------------------------------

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
/// Both user-reachable states raise `badarg`, so DREAM mirrors OTP observably.
/// The `net_kernel` handoff success path is unreachable from DREAM bytecode.
///
/// OTP source: `erts/emulator/beam/dist.c:4977` (`setnode_2`),
/// `dist.c:815` (`is_node_name`); `lib/kernel/src/net_kernel.erl`,
/// `lib/kernel/src/dist_util.erl` (callers).
/// DREAM's daemon owns node activation, so this BEAM handoff always raises
/// `badarg` for an application caller on the selected runtime as well.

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
    with_current_or_fallback(|vm| vm.is_alive.load(std::sync::atomic::Ordering::Relaxed))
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
    with_current_or_fallback(|vm| vm.live_node.read().ok().and_then(|g| g.clone()))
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
    match with_current_or_fallback(|vm| {
        vm.node_name_domain
            .load(std::sync::atomic::Ordering::Relaxed)
    }) {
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
    with_current_or_fallback(|vm| vm.node_creation.load(std::sync::atomic::Ordering::Relaxed))
}

// ---------------------------------------------------------------------------
// erlang:disconnect_node/1
// ---------------------------------------------------------------------------

// Pending disconnect requests queued by selected erlang:disconnect_node/1.
//
// The BIF layer (layer 6) cannot reach the connection pool at layer 9
// synchronously. The selected BIF pushes the target node name
// into the per-VM [`VmRegistries::disconnect_queue`]; the daemon's event loop
// drains it each iteration and calls `DreamNode::disconnect` for each entry.
//
// Pushes accumulate but have no effect until the daemon starts draining (the
// daemon is the only drainer, and it is not running until distribution starts).
// The `is_alive_override` gate in [`push_disconnect_request`] mirrors OTP's
// `net_kernel`-registered precondition.

/// Push a disconnect request from the BIF layer.
///
/// Used by the selected disconnect BIF to queue a request to be processed
/// by the daemon on its next event-loop iteration. Returns `true` if the
/// push succeeded (i.e. distribution is running and the queue is live),
/// `false` otherwise. Routes through [`current_or_fallback`].
fn push_disconnect_request(node_name: &str) -> bool {
    // Distribution ingress is running after the daemon sets its host gate.
    // OTP's BEAM is_alive/0 reads node identity and dynamic naming separately.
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

/// Per-VM variant for the daemon's off-slot drain. See
/// The canonical node-entry readers for why off-slot code passes an explicit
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
    current_or_fallback().connect_state.push(ConnectReq::new(
        node_name,
        Some(Box::new(move |connected| {
            let _ = tx.send(connected);
        })),
    ));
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
    let vm = current_or_fallback();
    let Ok(node_name) = erly_symbols::NodeName::parse(node_name) else {
        return;
    };
    if let Ok(admission) = vm.connect_state.prepare_auto_connect(node_name) {
        admission.commit();
    }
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

/// Read the per-VM ticktime snapshot into the selected destination.
///
/// The internal result remains in milliseconds; OTP's `net_kernel.beam`
/// converts its public result to seconds.
///
/// stability: internal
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
        let value = builder.unsigned_integer(milliseconds)?;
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

/// Queue a validated ticktime mutation only after the selected trap is armed.
///
/// stability: internal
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

fn selected_net_ticktime_u64(args: BifArgs<'_>, index: usize) -> Result<u64, ExceptionSpec> {
    match args
        .with_term_ref(index, |value| value.integer_sign_magnitude())
        .map_err(crate::arith::selected_access_exception)?
        .map_err(crate::arith::selected_projection_exception)?
    {
        RegionSetIntegerSignMagnitude::Nonnegative(value) => Ok(value),
        _ => Err(ExceptionSpec::Badarg),
    }
}

struct NetTicktimeResumeRecipe {
    reply: NetTicktimeReply,
}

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
/// stability: internal, VM plumbing behind the `net_kernel:connect_node/1`
/// surrogate, not an author-facing verb. Call `net_kernel:connect_node/1`.
/// Queue a selected connection request after trap admission and retain its
/// boolean answer until the caller's result can be published.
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

struct ConnectNodeResumeRecipe {
    connected: bool,
}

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
/// happen in the loaded OTP wrapper before its supervised child is admitted.
/// This transport request never reinterprets a frozen application environment.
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
    /// The OTP wrapper has already applied the implication that
    /// `dist_listen => false` forces `hidden => true`.
    pub hidden: Option<bool>,
}

impl NetKernelStartOpts {
    /// OTP's default net tick time, in milliseconds.
    ///
    /// `make_init_opts/1` reads `application:get_env(kernel, net_ticktime)`
    /// when the option is absent and falls back to 60 000 ms when that is unset
    /// or not an integer. Actual supervised starts use that wrapper's live
    /// application environment value before submitting transport admission.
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

/// Context for executing application operations inside the admitting caller
/// process (e.g. `net_kernel`).
pub trait NetKernelCallerApply: Send + Sync {
    /// Execute one MFA application within the admitting caller's process context.
    fn apply_in_caller(
        &self,
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        args: Vec<erly_etf::Term>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<erly_etf::Term, String>> + Send>>;
}

/// Transport acquisition requested by an already-admitted `net_kernel` child.
///
/// The actual OTP wrappers and supervisors own validation and the public
/// startup reply. This queue joins their native child's readiness to the CLI's
/// original listener/worker owner without creating a second process.
pub struct NetKernelStartReq {
    /// Registrar selected by the original loaded distribution supervisor.
    pub registrar: erly_symbols::Atom,
    /// The requested node name (bare, e.g. `n1`, or already `name@host`). The
    /// drive loop qualifies a bare name with the local hostname.
    pub name: String,
    /// The caller's validated, OTP-normalised options.
    pub opts: NetKernelStartOpts,
    /// The already-admitted original child. Transport startup never allocates
    /// another native process or substitutes the public supervisor PID.
    pub child: Pid,
    /// Directory generation captured by the child's original effect lane.
    pub generation: dreamvm_process::DirectoryGeneration,
    /// The original child producer fence, shared with the transport owner.
    pub lifecycle: dreamvm_resources::net_kernel_lifecycle::NetKernelHostLifecycle,
    /// The drive loop returns the exact admitted child on transport readiness,
    /// or refusal. The loaded supervisor owns the separate public start reply
    /// and its structured failure graph.
    pub reply: tokio::sync::oneshot::Sender<Result<Pid, NetKernelStartError>>,
    /// Optional context for executing callbacks inside the admitting child process.
    pub caller_apply: Option<std::sync::Arc<dyn NetKernelCallerApply>>,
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

/// Original on-demand distribution start refusal.
///
/// A duplicate retains the PID of the existing native distribution child;
/// other failures retain their original reason text.
#[derive(Debug)]
pub enum NetKernelStartError {
    /// Distribution is already owned by this exact native child.
    AlreadyStarted(Pid),
    /// The original startup failed with this reason.
    Failure(String),
}

/// Pending on-demand distribution starts owned by one VM.
pub struct NetKernelStartQueue {
    requests: Mutex<Option<Vec<NetKernelStartReq>>>,
}

impl NetKernelStartQueue {
    /// Create an empty queue for one VM.
    #[must_use]
    pub fn new() -> Self {
        Self {
            requests: Mutex::new(Some(Vec::new())),
        }
    }

    /// Number of requests awaiting this VM's drive loop.
    #[must_use]
    pub fn len(&self) -> usize {
        self.requests
            .lock()
            .map(|q| q.as_ref().map_or(0, Vec::len))
            .unwrap_or_default()
    }

    /// Close startup admission when the original transport driver finishes.
    /// Unstarted child waits receive refusal; already withdrawn acquisition is
    /// settled synchronously by that same owner before final teardown begins.
    pub fn close(&self) {
        let pending = self
            .requests
            .lock()
            .ok()
            .and_then(|mut requests| requests.take());
        for request in pending.into_iter().flatten() {
            let _ = request.reply.send(Err(NetKernelStartError::Failure(
                "nodistribution".to_owned(),
            )));
        }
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

/// Submit transport initialization for the original supervised native child.
/// The lifecycle and generation remain attached through readiness or refusal.
#[allow(clippy::too_many_arguments)]
pub fn request_net_kernel_child_start(
    queue: &NetKernelStartQueue,
    name: &str,
    opts: NetKernelStartOpts,
    registrar: erly_symbols::Atom,
    child: Pid,
    generation: dreamvm_process::DirectoryGeneration,
    lifecycle: dreamvm_resources::net_kernel_lifecycle::NetKernelHostLifecycle,
    caller_apply: Option<std::sync::Arc<dyn NetKernelCallerApply>>,
) -> Option<tokio::sync::oneshot::Receiver<Result<Pid, NetKernelStartError>>> {
    let (reply, receiver) = tokio::sync::oneshot::channel();
    let request = NetKernelStartReq {
        registrar,
        name: name.to_owned(),
        opts,
        child,
        generation,
        lifecycle,
        reply,
        caller_apply,
    };
    let mut pending = queue.requests.lock().ok()?;
    let pending = pending.as_mut()?;
    pending.try_reserve(1).ok()?;
    pending.push(request);
    Some(receiver)
}

/// Drain all pending `net_kernel:start` requests from the queue.
///
/// Called by the non-distributed drive loop each outer iteration. Returns an
/// empty `Vec` for any code that never called `net_kernel:start` (the common
/// case -- a single `Mutex::lock` + `mem::take` of an empty queue).
pub fn drain_net_kernel_start_requests(queue: &NetKernelStartQueue) -> Vec<NetKernelStartReq> {
    if let Ok(mut q) = queue.requests.lock() {
        q.as_mut().map(std::mem::take).unwrap_or_default()
    } else {
        Vec::new()
    }
}

// ---------------------------------------------------------------------------
// net_kernel:stop/0 -- on-demand distribution teardown
// ---------------------------------------------------------------------------

/// The original supervised child's transport-stop request.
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

/// Why the original child's transport-stop request was not admitted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NetKernelStopAdmissionError {
    /// Final transport teardown has closed this request endpoint.
    Closed,
    /// Queue storage could not be allocated; no request was published.
    Allocation,
}

/// Pending on-demand distribution stops owned by one VM.
pub struct NetKernelStopQueue {
    requests: Mutex<Option<Vec<NetKernelStopReq>>>,
}

impl NetKernelStopQueue {
    /// Create an empty queue for one VM.
    #[must_use]
    pub fn new() -> Self {
        Self {
            requests: Mutex::new(Some(Vec::new())),
        }
    }

    /// Number of requests awaiting this VM's runtime owner.
    #[must_use]
    pub fn len(&self) -> usize {
        self.requests
            .lock()
            .map(|q| q.as_ref().map_or(0, Vec::len))
            .unwrap_or_default()
    }

    /// Close admission after final transport teardown and retire pending waits.
    /// Ordinary supervisor stop leaves this queue open for a new incarnation.
    pub fn close(&self) {
        let pending = self
            .requests
            .lock()
            .ok()
            .and_then(|mut requests| requests.take());
        for request in pending.into_iter().flatten() {
            let _ = request.reply.send(Err(NetKernelStopError::NotFound));
        }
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

/// Queue the original child's transport stop and return its completion.
///
/// Allocation refusal leaves the request unpublished and may be retried.
/// A closed endpoint means the final transport owner has already retired.
///
/// # Errors
/// Returns the distinct final closure or unaccepted allocation refusal.
pub fn request_net_kernel_stop(
    queue: &NetKernelStopQueue,
) -> Result<
    tokio::sync::oneshot::Receiver<Result<(), NetKernelStopError>>,
    NetKernelStopAdmissionError,
> {
    let (reply, receiver) = tokio::sync::oneshot::channel();
    let mut requests = queue
        .requests
        .lock()
        .map_err(|_| NetKernelStopAdmissionError::Closed)?;
    let pending = requests
        .as_mut()
        .ok_or(NetKernelStopAdmissionError::Closed)?;
    pending
        .try_reserve(1)
        .map_err(|_| NetKernelStopAdmissionError::Allocation)?;
    pending.push(NetKernelStopReq { reply });
    Ok(receiver)
}

/// Drain every stop request currently owned by this VM.
pub fn drain_net_kernel_stop_requests(queue: &NetKernelStopQueue) -> Vec<NetKernelStopReq> {
    if let Ok(mut requests) = queue.requests.lock() {
        requests.as_mut().map(std::mem::take).unwrap_or_default()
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
    // OTP's `net_kernel:stop/0` terminates the process holding `put(longnames,
    // ...)`, so `net_kernel:longnames/0` falls back to `ignored`. Clearing the
    // domain here keeps a stopped node from claiming a name domain it no
    // longer has.
    seed_node_name_domain(vm, None);
    if let Ok(mut live_node) = vm.live_node.write() {
        *live_node = None;
    }
    seed_node_creation(vm, 0);
    if let Ok(mut flags) = vm.node_flags.write() {
        *flags = NodeFlags::default();
    }
    let _ = drain_node_flag_changes_on(vm);
    let _ = drain_disconnect_requests_on(vm);
    let _ = vm.connect_state.reset_distribution_incarnation();
}

/// Check whether the VM retains a current connected controller for the node.
fn is_node_in_pool(node_name: &str) -> bool {
    is_node_connected_bif(node_name)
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
/// Return the selected disconnect result after the accepted trap queues any
/// live peer request. The loaded BEAM caller observes the same atom replies.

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

/// `erlang:set_node_flag(Flag, Value)` sets a distribution node flag.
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

#[derive(Clone, Copy)]
enum SelectedNodeFlag {
    Hidden,
    Listen,
}

struct SetNodeFlagResumeRecipe {
    vm: std::sync::Arc<crate::vm_registries::VmRegistries>,
    flag: SelectedNodeFlag,
    value: bool,
}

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

/// `erlang:get_node_flag(Flag)` reads a distribution node flag.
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
/// Read one DREAM distribution flag through the selected lexical argument.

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

fn selected_cookie_string(atom: &erly_symbols::Atom) -> Result<String, ExceptionSpec> {
    let mut value = String::new();
    value
        .try_reserve_exact(atom.as_str().len())
        .map_err(|_| ExceptionSpec::SystemLimit)?;
    value.push_str(atom.as_str());
    Ok(value)
}

// The actual registered auth process owns requests, including while its
// original initialization is pending. The caller's existing apply continuation
// carries its exact result or caught exception back to this BIF.
fn selected_auth_cookie_call<'call>(
    process: &mut dreamvm_process::ProcessBifContext<'_>,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    function: &'static str,
    arguments: Vec<dreamvm_term::OwnedTerm>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    process
        .apply(
            call,
            args,
            erly_symbols::Atom::known("auth"),
            erly_symbols::Atom::known(function),
            arguments,
            |result| {
                use dreamvm_messaging::ProcessApplyError;
                match result {
                    Ok(value) => dreamvm_error::resume::return_owned(value),
                    Err(ProcessApplyError::Exception {
                        class,
                        reason,
                        stacktrace,
                    }) => {
                        let class = match class.as_str() {
                            "exit" => Class::Exit,
                            "throw" => Class::Throw,
                            _ => Class::Error,
                        };
                        let exception = dreamvm_term::OwnedTermCohort::new(vec![reason, stacktrace])
                        .ok().and_then(|terms| dreamvm_error::ResidentExceptionInstallMetadata::reraised_with_provided_stacktrace(class).finish_owned(terms).ok());
                    match exception {
                            Some(exception) => dreamvm_error::resume::raise_owned(exception),
                            None => dreamvm_error::resume::raise_build(Class::Error, |builder| {
                                let reason =
                                    builder.atom(erly_symbols::Atom::known("system_limit"))?;
                                builder.select_result(reason)
                            }),
                        }
                    }
                    Err(failure) => {
                        let reason = match failure {
                            ProcessApplyError::Closed => "noproc",
                            ProcessApplyError::Unavailable => "undef",
                            _ => "system_limit",
                        };
                        dreamvm_error::resume::raise_build(Class::Error, move |builder| {
                            let reason = builder.atom(erly_symbols::Atom::known(reason))?;
                            builder.select_result(reason)
                        })
                    }
                }
            },
        )
        .unwrap_or_else(|_| {
            call.raise(ExceptionSpec::SystemLimit)
                .expect("cookie apply refusal terminal")
        })
}

/// Install the default cookie from one selected, source-free atom argument.

#[bif(
    module = "erlang",
    name = "set_cookie",
    arity = 1,
    cost = 1,
    wants_process = true
)]
pub fn bif_set_cookie_1_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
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
    if process
        .whereis_name(&erly_symbols::Atom::known("auth"))
        .is_some()
    {
        return selected_auth_cookie_call(
            process,
            call,
            args,
            "set_cookie",
            vec![dreamvm_term::OwnedTerm::portable_atom(cookie.clone())],
        );
    }
    if !is_alive_override() {
        return call
            .raise(ExceptionSpec::CookieDistributionNotStarted)
            .expect("cookie distribution terminal");
    }
    let vm = current_or_fallback();
    let Ok(mut store) = vm.cookies.write() else {
        return call
            .raise(ExceptionSpec::RustPanic)
            .expect("poisoned cookie store terminal");
    };
    if !matches!(store.owner, crate::vm_registries::CookieOwner::Native) {
        drop(store);
        return call
            .raise(ExceptionSpec::CookieDistributionNotStarted)
            .expect("retired auth cookie terminal");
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
    let old = store
        .default_cookie
        .replace(dreamvm_term::OwnedTerm::portable_atom(cookie.clone()));
    drop(store);
    drop(old);
    outcome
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
/// Set a selected node's override, or its default when it names this VM.

#[bif(
    module = "erlang",
    name = "set_cookie",
    arity = 2,
    cost = 1,
    wants_process = true
)]
pub fn bif_set_cookie_2_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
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
    if process
        .whereis_name(&erly_symbols::Atom::known("auth"))
        .is_some()
    {
        return selected_auth_cookie_call(
            process,
            call,
            args,
            "set_cookie",
            vec![
                dreamvm_term::OwnedTerm::portable_atom(node.clone()),
                dreamvm_term::OwnedTerm::portable_atom(cookie.clone()),
            ],
        );
    }
    if !is_alive_override() {
        return call
            .raise(ExceptionSpec::CookieDistributionNotStarted)
            .expect("cookie distribution terminal");
    }
    let local = is_local_node(node.as_str());
    let vm = current_or_fallback();
    let Ok(mut store) = vm.cookies.write() else {
        return call
            .raise(ExceptionSpec::RustPanic)
            .expect("cookie store terminal");
    };
    if !matches!(store.owner, crate::vm_registries::CookieOwner::Native) {
        drop(store);
        return call
            .raise(ExceptionSpec::CookieDistributionNotStarted)
            .expect("retired auth terminal");
    }
    let next = if local {
        None
    } else {
        match store.per_node.prepare_independent_put(
            dreamvm_term::PersistentRoot::inline(dreamvm_term::PortableImmediate::atom(node)),
            dreamvm_term::PersistentRoot::inline(dreamvm_term::PortableImmediate::atom(
                cookie.clone(),
            )),
        ) {
            Ok(update) => Some(update),
            Err(failure) => {
                drop(store);
                drop(failure);
                return call
                    .raise(ExceptionSpec::SystemLimit)
                    .expect("cookie store capacity terminal");
            }
        }
    };
    let outcome = match call.return_prepared_atom(args, erly_symbols::Atom::known("true")) {
        Ok(outcome) => outcome,
        Err(_) => {
            drop(store);
            drop(next);
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("cookie return terminal");
        }
    };
    let (old, unused_pair, unused_key) = if let Some(next) = next {
        let (next, unused_pair, unused_key) = next.into_point_parts();
        (
            Some(std::mem::replace(&mut store.per_node, next)),
            unused_pair,
            unused_key,
        )
    } else {
        (None, None, None)
    };
    let old_default = if local {
        store
            .default_cookie
            .replace(dreamvm_term::OwnedTerm::portable_atom(cookie))
    } else {
        None
    };
    drop(store);
    drop((old, old_default, unused_pair, unused_key));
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
/// Read the VM's default distribution cookie into the selected destination.

#[bif(
    module = "erlang",
    name = "get_cookie",
    arity = 0,
    cost = 1,
    wants_process = true
)]
pub fn bif_get_cookie_0_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    if process
        .whereis_name(&erly_symbols::Atom::known("auth"))
        .is_some()
    {
        return selected_auth_cookie_call(process, call, args, "get_cookie", vec![]);
    }
    // OTP's auth process is absent before distribution starts, even when the
    // daemon has already seeded a cookie for a future distributed node.
    let cookie = if is_alive_override() {
        let vm = current_or_fallback();
        let result = vm
            .cookies
            .read()
            .map_err(|_| ExceptionSpec::RustPanic)
            .and_then(|store| {
                if !matches!(store.owner, crate::vm_registries::CookieOwner::Native) {
                    return Ok(None);
                }
                crate::vm_registries::CookieStore::project(store.default_cookie.as_ref())
                    .map_err(|_| ExceptionSpec::Badarg)
            });
        match result {
            Ok(cookie) => cookie,
            Err(spec) => return call.raise(spec).expect("native cookie projection terminal"),
        }
    } else {
        None
    };
    let atom = if let Some(cookie) = cookie {
        match erly_symbols::Atom::from_utf8(cookie.as_bytes()) {
            Ok(atom) => atom,
            Err(_) => {
                return call
                    .raise(ExceptionSpec::Badarg)
                    .expect("an invalid cookie leaves the exception terminal available");
            }
        }
    } else {
        erly_symbols::Atom::known("nocookie")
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
/// Read one node's cookie through the selected destination owner.

#[bif(
    module = "erlang",
    name = "get_cookie",
    arity = 1,
    cost = 1,
    wants_process = true
)]
pub fn bif_get_cookie_1_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut dreamvm_process::ProcessBifContext<'_>,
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
    if process
        .whereis_name(&erly_symbols::Atom::known("auth"))
        .is_some()
    {
        return selected_auth_cookie_call(
            process,
            call,
            args,
            "get_cookie",
            vec![dreamvm_term::OwnedTerm::portable_atom(node.clone())],
        );
    }
    let cookie = if is_alive_override() {
        let vm = current_or_fallback();
        let result = vm
            .cookies
            .read()
            .map_err(|_| ExceptionSpec::RustPanic)
            .and_then(|store| {
                if !matches!(store.owner, crate::vm_registries::CookieOwner::Native) {
                    return Ok(None);
                }
                let value = if is_local_node(node.as_str()) {
                    store.default_cookie.clone()
                } else {
                    store
                        .cookie_for(node.clone())
                        .map_err(|_| ExceptionSpec::SystemLimit)?
                };
                crate::vm_registries::CookieStore::project(value.as_ref())
                    .map_err(|_| ExceptionSpec::Badarg)
            });
        match result {
            Ok(cookie) => cookie,
            Err(spec) => {
                return call
                    .raise(spec)
                    .expect("native peer cookie projection terminal");
            }
        }
    } else {
        None
    };
    let atom = if let Some(cookie) = cookie {
        match erly_symbols::Atom::from_utf8(cookie.as_bytes()) {
            Ok(atom) => atom,
            Err(_) => {
                return call
                    .raise(ExceptionSpec::Badarg)
                    .expect("an invalid cookie leaves the exception terminal available");
            }
        }
    } else {
        erly_symbols::Atom::known("nocookie")
    };
    call.return_atom(args, atom).unwrap_or_else(|_| {
        call.raise(ExceptionSpec::SystemLimit)
            .expect("a rejected cookie result leaves the exception terminal available")
    })
}

// ---------------------------------------------------------------------------
// Charlist helper
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod net_kernel_queue_tests {
    use super::*;

    #[test]
    fn final_stop_close_settles_original_wait_and_refuses_late_admission() {
        let queue = NetKernelStopQueue::new();
        let mut original = request_net_kernel_stop(&queue).expect("accept original request");
        assert_eq!(queue.len(), 1);
        queue.close();
        assert_eq!(original.try_recv(), Ok(Err(NetKernelStopError::NotFound)));
        assert!(matches!(
            request_net_kernel_stop(&queue),
            Err(NetKernelStopAdmissionError::Closed)
        ));
        assert!(drain_net_kernel_stop_requests(&queue).is_empty());
    }
}
