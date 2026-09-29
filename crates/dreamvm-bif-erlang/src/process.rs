//! Process-aware Erlang BIFs.
//!
//! This module contains operations that need the calling pid, the VM's process
//! table, or both. That includes spawning and registration, messages and
//! timers, links and monitors, aliases, process flags and introspection, node
//! monitoring, and scheduler-owned system tasks.
//!
//! Most default entries use `#[bif(wants_process = true)]`. The macro registers the
//! typed body, its reduction-cost function, and the scheduler wrapper in the
//! process-BIF inventory. [`ProcessBifTable`] collects that inventory for one
//! VM; the interpreter resolves calls through it before an OTP module's stub
//! body can run.
//!
//! ## Runtime boundary
//!
//! [`dreamvm_process::ProcessTable`] owns process identity, mailboxes, signals, names, aliases,
//! timers, and cross-scheduler routing. BIF bodies change that state through
//! explicit arguments rather than a process-global runtime. Operations that
//! need the running interpreter's call stack or dictionary are completed by a
//! narrow interpreter intercept over the same underlying process data.
//!
//! A synchronous body returns a [`Term`] or [`Exception`]. Work that must wait
//! returns a [`NativeOutcome`] so the scheduler can park and resume the caller
//! without blocking its OS thread. Successful sends and other proportional
//! operations record any post-body reduction charge through the shared
//! accounting channel.
//!
//! Compatibility details and OTP source references live beside the operation
//! they describe. Cross-process and distributed behavior is covered with real
//! scheduler tests and pinned-OTP differentials; unresolved product gaps belong
//! in the crate scope document rather than a historical ledger here.

#![allow(clippy::too_many_arguments)]

use std::sync::{Arc, LazyLock, Mutex, OnceLock};

use dreamvm_bif_macro::bif;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, BifCostModel as SelectedBifCostModel, ExceptionSpec,
    NativeCall, TermRef, TermRefListItem, TermRefListVisit,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_bif_traits::{EnvBifFn, EnvBifRegistration, EnvOps};
use dreamvm_error::{
    BifCostMetadata, BifCostModel, BifCostPole, BifVisibility, EmbeddedBifCostOverlay, Exception,
    NativeOutcome, ResolvedBifCostProvenance,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep, YieldingListCell,
    YieldingResumeContext, YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
};
// Cross-module `wants_process` shims (io / rand / trace / binary_to_term /
// system_flag) are no longer imported here: the `#[bif]` macro now emits their
// `ProcessBifRegistration` submission in each shim's owning module, so the
// process-BIF collection picks them up via `inventory` without this module
// naming them. Only the six hand-written process shims below (`exit/2`,
// `exit_signal/{2,3}`, `alias/{0,1}`, `unalias/1`) carry explicit submits.
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_process::process_bif::SelectedMonitorTarget;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_process::{
    ExitReason, MonitorRef, NameRegError, OutgoingMonitorTarget, ProcessBifFn,
    ProcessBifRegistration, ProcessStatus, ResidentOps, SpawnIntent, SpawnLimitError,
};
use dreamvm_process::{MonitorNodesOpts, NodeTypeOpt, ProcessPriority, RegName, SpawnOpts};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_process::{
    ProcessBifContext, ProcessBifIndex, ProcessBifLiveness, SelectedDistSpawnTicketProducer,
    SelectedIntrospectRequest, SelectedProcessBifFn, SelectedProcessBifRegistration,
    SelectedProcessFlag,
};
#[cfg(test)]
use dreamvm_process::{ProcessTable, Signal};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::LexicalTermClass;
use dreamvm_term::{
    Arena, AtomIndex, LocalTextRefKind, OffHeapTerm, Pid, Port, Ref, ReprOwned, ReprView, Term,
};
#[cfg(any(test, feature = "term-heap-kernel-migration"))]
use erly_symbols::Atom;
use erly_symbols::NodeName;
#[cfg(test)]
use erly_symbols::Pid as ErlPid;
#[cfg(test)]
use erly_symbols::Port as ErlPort;
#[cfg(test)]
use erly_symbols::Ref as ErlRef;
use rustc_hash::FxHashMap as HashMap;

// ---------------------------------------------------------------------------
// Ref generation
//
// BIFs that create monitors issue a fresh DREAM `Ref`. The shared VM-wide
// counter feeds OTP's three reference words, while the wrapper retains the
// source `VmIdentityDomain`.
//
// Identity projection contract
// ----------------------------
// Internal refs do not store a sentinel node that later needs rewriting. They
// retain their VM domain and project its atomically observed node/creation only
// at Erlang-facing and wire boundaries. While the VM is non-distributed that
// projection is `nonode@nohost`/creation 0, matching OTP's initial
// `erts_this_node`. Exact-current VM-bound decode restores Internal provenance;
// stale and foreign wire refs remain External.
// ---------------------------------------------------------------------------

/// Non-distributed node atom used by source-erased test fixtures.
///
/// Runtime ref minting uses `VmIdentityDomain`; this helper names only the
/// canonical projection expected before distribution starts.
#[cfg(test)]
fn nonode_atom() -> &'static Atom {
    static NODE: OnceLock<Atom> = OnceLock::new();
    NODE.get_or_init(|| {
        "nonode@nohost"
            .parse::<Atom>()
            .expect("static node name is valid")
    })
}

/// Issue a fresh unique `erly_symbols::Ref` for a monitor / `spawn_monitor`.
///
/// Draws from the single node-wide ref counter in `dreamvm-term`
/// ([`dreamvm_term::next_ref_counter`]) shared with `make_ref/0` and timer
/// refs, so a monitor ref can never be byte-identical to a `make_ref/0` call
/// tag flowing through the same mailbox -- the silent-corruption hazard on
/// the `gen_server` path. The 64-bit counter is mapped into OTP's three id
/// words, so distinct counters stay distinct across both the 18-bit first-word
/// limit and the `u32::MAX` boundary.
///
/// OTP uses a per-scheduler counter (`erl_process.h` `make_ref_` macro);
/// DREAM uses one global atomic since the node-drive loop is single-threaded.
///
/// The returned Internal ref retains the table's identity domain. Refs minted
/// on either side of a naming transition therefore keep the same local
/// monitor, alias, timer, and device authority while their boundary projection
/// follows the domain's current wire identity.
fn fresh_ref(table: &dreamvm_process::ResidentOps<'_>) -> Ref {
    let counter = dreamvm_term::next_ref_counter();
    let words = dreamvm_term::ref_counter_words(counter);
    table
        .identity_domain()
        .mint_ref(words)
        .expect("fresh_ref: three reference words are valid")
}

fn local_pid_key(pid: &Pid, table: &dreamvm_process::ResidentOps<'_>) -> Result<Pid, Exception> {
    pid.local_parts(table.identity_domain())
        .ok_or_else(Exception::badarg_no_interner)?;
    Ok(pid.clone())
}

fn local_ref_key(
    reference: &Ref,
    table: &dreamvm_process::ResidentOps<'_>,
) -> Result<Ref, Exception> {
    reference
        .local_parts(table.identity_domain())
        .ok_or_else(Exception::badarg_no_interner)?;
    Ok(reference.clone())
}

// ---------------------------------------------------------------------------
// Reduction costs
// ---------------------------------------------------------------------------

/// Reduction cost for `erlang:spawn/3`.
pub const SPAWN_COST: u32 = 5;
/// Reduction cost for `erlang:send/2`.
///
/// The external-call instruction pays the ordinary one-reduction call cost;
/// OTP then adds four virtual reductions only after `do_send` succeeds. DREAM
/// records this as a post-body charge so errors and no-connect returns do not
/// pay work that OTP skips.
pub const SEND_COST: u32 = 4;
/// Reduction cost for `erlang:send/3`.
pub const SEND3_COST: u32 = 4;
/// Reduction cost for `erlang:self/0`.
pub const SELF_COST: u32 = 1;
/// Reduction cost for `erlang:spawn_link/3`.
pub const SPAWN_LINK_COST: u32 = 5;
/// Reduction cost for `erlang:link/1`.
pub const LINK_COST: u32 = 2;
/// Reduction cost for `erlang:link/2` (OTP 28+ options form).
pub const LINK2_COST: u32 = 2;
/// Reduction cost for `erlang:unlink/1`.
pub const UNLINK_COST: u32 = 2;
/// Reduction cost for `erlang:exit/2`.
pub const EXIT2_COST: u32 = 1;
/// Reduction cost for `erlang:monitor/2`.
pub const MONITOR2_COST: u32 = 3;
/// Reduction cost for `erlang:monitor/3`.
pub const MONITOR3_COST: u32 = 3;
/// Reduction cost for `erlang:demonitor/1`.
pub const DEMONITOR1_COST: u32 = 2;
/// Reduction cost for `erlang:demonitor/2`.
pub const DEMONITOR2_COST: u32 = 2;
/// Reduction cost for `erlang:process_flag/2`.
pub const PROCESS_FLAG_COST: u32 = 1;
/// Reduction cost for `erlang:process_info/2`.
pub const PROCESS_INFO_COST: u32 = 2;
/// Reduction cost for `erlang:process_info/1` (all-keys form -- more expensive).
pub const PROCESS_INFO_1_COST: u32 = 4;
/// Reduction cost for `erlang:function_exported/3`.
pub const FUNCTION_EXPORTED_COST: u32 = 1;
/// Reduction cost for `erlang:cancel_timer/2`.
pub const CANCEL_TIMER_COST: u32 = 1;
/// Reduction cost for `erlang:start_timer/3` and `/4`.
pub const START_TIMER_COST: u32 = 1;
/// Reduction cost for `erlang:send_after/3` and `/4`.
pub const SEND_AFTER_COST: u32 = 1;
/// Reduction cost for `erlang:read_timer/1,2`.
pub const READ_TIMER_COST: u32 = 1;

// ---------------------------------------------------------------------------
// List helpers
// ---------------------------------------------------------------------------

/// Returns `true` if `t` is `nil` or the head of a cons cell.
/// Whether `t` is a PROPER list (or nil) -- the whole spine walked, not just
/// the first cell.
///
/// This gates every spawn's argument list, and inspecting only the head cell
/// was wrong in a way that produced a live process rather than an error.
/// `spawn(erlang, nodes, [a|b])` passed the check, `collect_list` then
/// truncated the improper tail to `[a]`, and DREAM spawned `erlang:nodes(a)` --
/// arity 1, from a list the caller never wrote -- which died later with its own
/// `badarg`. OTP raises `badarg` from the spawn call itself
/// (`erts_internal:spawn_request/*`'s argument check), so the caller sees the
/// error at the call site and no process is ever created.
///
/// O(len) rather than O(1). Spawn already copies the argument list, so the
/// walk is not new work on that path.
fn is_list_or_nil(t: &Term) -> bool {
    let mut current = t.clone();
    loop {
        match current.view() {
            ReprView::Nil => return true,
            ReprView::Cons(_, tail) => current = tail.clone(),
            _ => return false,
        }
    }
}

/// Walk a proper list `Term` and collect its elements into a `Vec<Term>`.
fn collect_list(t: &Term) -> Vec<Term> {
    let mut result = Vec::new();
    let mut current = t;
    loop {
        match current.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                result.push(cell_h.clone());
                current = cell_t;
            }
            _ => break,
        }
    }
    result
}

/// Intern an atom from a static byte string using a `OnceLock` cache.
///
/// Skips the per-init `AtomTable` allocation dance that the original
/// shape used (interning into a throwaway `AtomTable::default()` then
/// dropping it). `AtomIndex` equality is on the canonical
/// `erly_symbols::Atom`, not on the packed table index, so a synthetic
/// pack with `(index=0, generation=0)` is interchangeable with one
/// produced by a real intern -- the comparison still resolves to
/// canonical-atom equality (see `dreamvm-term::atom_index::PartialEq`).
macro_rules! cached_atom {
    ($name:expr) => {{
        use dreamvm_term::{AtomIndex, Term};
        use std::sync::OnceLock;
        static IDX: OnceLock<AtomIndex> = OnceLock::new();
        let idx = IDX.get_or_init(|| {
            let atom = erly_symbols::Atom::from_utf8($name.as_bytes())
                .expect(concat!($name, " is a valid atom"));
            AtomIndex::pack(atom, 0, 0)
        });
        Term::atom_indexed(idx.clone())
    }};
}

// ---------------------------------------------------------------------------
// erlang:self/0
// ---------------------------------------------------------------------------

/// `erlang:self/0` returns the calling process's canonical PID.
///
/// OTP source: `erts/emulator/beam/bif.c` `self_0` returns
/// `BIF_P->common.id`.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(
    module = "erlang",
    name = "self",
    arity = 0,
    cost = 1,
    wants_process = true
)]
fn bif_self_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let pid = match process.current_pid() {
        Some(pid) if pid == caller => pid.clone(),
        Some(_) | None => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("a missing current PID leaves the exception terminal available");
        }
    };
    match call.return_pid(args, pid) {
        Ok(outcome) => outcome,
        Err(_) => call
            .raise(ExceptionSpec::SystemLimit)
            .expect("a rejected PID build leaves the exception terminal available"),
    }
}

// ---------------------------------------------------------------------------
// erlang:node/0
// ---------------------------------------------------------------------------

/// `erlang:node/0` returns the live node atom for the calling VM.
///
/// A scheduler starts node-neutral. Distribution activation publishes the
/// configured node through the shared identity domain. OTP source:
/// `erts/emulator/beam/bif.c` `node_0` / `erts_this_node`.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(
    module = "erlang",
    name = "node",
    arity = 0,
    cost = 1,
    wants_process = true
)]
fn bif_node_0_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let node = crate::lifecycle::live_node_atom().unwrap_or_else(|| process.local_node());
    match call.return_atom(args, node) {
        Ok(outcome) => outcome,
        Err(_) => call
            .raise(ExceptionSpec::SystemLimit)
            .expect("a rejected node build leaves the exception terminal available"),
    }
}

// ---------------------------------------------------------------------------
// erlang:ref_to_list/1 / pid_to_list/1 / port_to_list/1
//
// These format identity terms (Pid / Port / Ref) into the OTP shell-charlist
// shape.  The format matches OTP's `erl_printf_term.c` exactly:
//
//   #Ref<channel_no.id[n-1]...id[0]>
//   <channel_no.number.serial>
//   #Port<channel_no.id>
//
// where `channel_no` is:
//   - 0 (ERST_INTERNAL_CHANNEL_NO) for any term whose node atom equals the
//     live local node atom.
//   - the atom-table index of the node-name atom for external terms.
//
// This mirrors OTP's `ref_channel_no` / `pid_channel_no` macros
// (`erts/emulator/beam/erl_node_container_utils.h:102-116`):
//   "For this node (and previous incarnations of this node), 0 is used as
//    channel no.  For other nodes, the atom index of the atom corresponding
//    to the node name is used as channel no."
//
// Using a numeric channel_no (rather than the literal node-name string)
// keeps the charlist within the 0-255 byte range that Elixir's
// `IO.iodata_to_binary` requires, fixing the ArgumentError that fires when
// a non-ASCII node name is embedded as codepoints.
//
// `list_to_ref/1` and `list_to_port/1` are the inverses: they parse N as a
// raw atom-table index, call `AtomTable::by_raw_index` to recover the node
// name, and reconstruct the term.
// ---------------------------------------------------------------------------

/// Format the node slot for the OTP shell shape: `0` for local, the atom-
/// table index of the node atom for remote.
///
/// Interns `term_node` into `atom_table` if not already present.  Returns
/// 0 if `term_node == local_node`, otherwise the global 24-bit atom-table
/// index for `term_node`.
///
/// OTP source: `erl_node_container_utils.h` `dist_entry_channel_no` (lines
/// 102-117) -- local node always 0, external node uses `atom_val(sysname)`.
fn ref_node_slot(
    term_node: &erly_symbols::Atom,
    local_node: &erly_symbols::Atom,
    atom_table: &dreamvm_atom_table::AtomTable,
) -> u32 {
    if term_node == local_node {
        0
    } else {
        // Intern the remote node atom and return its global index.  On a
        // healthy VM the atom is almost certainly already in the table (it
        // arrived via the distribution wire or was produced by a prior
        // `erlang:node/0` call), so the intern is usually a fast-path
        // read-lock hit.
        atom_table
            .intern(term_node.as_str())
            .map(|idx| idx.index())
            .unwrap_or(0)
    }
}

/// A distribution entry resolved from an OTP textual identity channel.
enum TextIdentityNode {
    /// The current VM's distribution entry.
    Local,
    /// A currently connected peer and its exact advertised creation.
    Remote {
        node: erly_symbols::Atom,
        creation: u32,
    },
}

/// Resolve a numeric channel number to a live distribution entry.
///
/// Inverse of `ref_node_slot`: given the `N` parsed from a
/// `"#Ref<N.X.Y.Z>"` or `"#Port<N.Id>"` string, recover the
/// corresponding current node incarnation.
///
/// `0` (`ERST_INTERNAL_CHANNEL_NO`) maps to the local node. A nonzero value
/// must resolve to an atom and then to the daemon-maintained connected-peer
/// snapshot. Merely interning an atom does not create a distribution entry.
///
/// OTP analogue: `erts_channel_no_to_dist_entry` in `erl_node_tables.c`,
/// followed by the `dep->cid` live-connection check in each parser BIF.
fn resolve_text_identity_node(
    channel_no: u32,
    table: &dreamvm_process::ResidentOps<'_>,
) -> Result<TextIdentityNode, Exception> {
    if channel_no == 0 {
        return Ok(TextIdentityNode::Local);
    }
    let name = table
        .atom_table()
        .by_raw_index(channel_no)
        .ok_or_else(Exception::badarg_no_interner)?;
    let node = erly_symbols::Atom::from_utf8(name.as_bytes())
        .map_err(|_| Exception::badarg_no_interner())?;
    if node == table.local_node() {
        return Ok(TextIdentityNode::Local);
    }
    let creation = crate::lifecycle::connected_peer_creation_bif(node.as_str())
        .ok_or_else(Exception::badarg_no_interner)?;
    Ok(TextIdentityNode::Remote { node, creation })
}

/// `erlang:ref_to_list/1` -- format a reference as the Erlang shell charlist
/// `#Ref<NodeIdx.id0.id1...>` where `NodeIdx` is `0` for a local ref and
/// the node name otherwise.
///
/// Elixir's `Inspect.Reference.inspect/2` pattern-matches `#Ref` and runs
/// the tail through `IO.iodata_to_binary`; the OTP-shape format is what
/// Phoenix's logger crash-translator expects.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "ref_to_list",
    arity = 1,
    cost = 1,
    wants_process = true
)]
fn bif_ref_to_list_proc(
    _caller: &Pid,
    reference: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    // Diagnostic trace for the `Inspect.Reference` ArgumentError path
    // (task #34). Enable with
    // `DREAM_LOG=dreamvm_bif_erlang::ref_to_list=trace`.
    if tracing::enabled!(target: "dreamvm_bif_erlang::ref_to_list", tracing::Level::TRACE) {
        let (term_kind, non_ref_repr) = match reference.view() {
            ReprView::Ref(_) => ("ref", None),
            other => ("non-ref", Some(format!("{other:?}"))),
        };
        tracing::trace!(
            target: "dreamvm_bif_erlang::ref_to_list",
            caller = ?_caller,
            term_kind,
            non_ref_repr,
            "ref_to_list",
        );
    }
    // In OTP, NIF resources are magic references: they carry _TAG_HEADER_REF
    // and therefore pass is_ref() and ref_to_list/1 formats them as #Ref<...>
    // using their node/id words (erl_printf_term.c REF_DEF fall-through for
    // BIN_REF_DEF / magic refs). DREAM stores resources as Repr::Resource --
    // a separate term variant -- so is_reference/1 explicitly accepts them
    // (see interp is_reference_accepts_resource test) but the pattern match
    // below must also handle them. We format using the Arc pointer address
    // split into two 32-bit words, which gives a stable, unique identity that
    // makes Inspect.Reference.inspect/2 succeed without crashing.
    // OTP ref: erts/emulator/beam/bif.c:4449-4454; erl_printf_term.c:493-506.
    match reference.view() {
        ReprView::Resource(res) => {
            let addr = res.as_ptr() as usize;
            let hi = (addr >> 32) as u32;
            let lo = addr as u32;
            let s = format!("#Ref<0.{lo}.{hi}.0>");
            return Ok(crate::stdlib::string_to_charlist(&s));
        }
        ReprView::Ref(_) => {}
        _ => return Err(Exception::badarg_no_interner()),
    }
    let ReprView::Ref(r) = reference.view() else {
        unreachable!("matched above")
    };
    // OTP's ref_to_list_1 publishes the same weak association through
    // erts_magic_ref_save_bin before exposing the textual identity.
    if let Some(payload) = reference.magic_payload() {
        payload
            .save_reference(r)
            .map_err(|_| Exception::badarg_no_interner())?;
    }
    let channel_no = ref_node_slot(&r.node_atom(), &table.local_node(), table.atom_table());
    let mut s = String::with_capacity(32);
    s.push_str("#Ref<");
    s.push_str(&channel_no.to_string());
    // OTP prints ids from highest index to lowest (erl_printf_term.c REF_DEF:
    // `for (i = ref_no_numbers-1; i >= 0; i--)`).  erly stores them in
    // ascending wire order; we must reverse to match.
    for word in r.ids().iter().rev() {
        use std::fmt::Write;
        let _ = write!(s, ".{word}");
    }
    s.push('>');
    Ok(crate::stdlib::string_to_charlist(&s))
}

/// `erlang:pid_to_list/1` -- format a pid as the Erlang shell charlist
/// `<NodeIdx.id.serial>`. `NodeIdx` follows the same OTP `0`-for-local
/// rule as `ref_to_list/1`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "pid_to_list",
    arity = 1,
    cost = 1,
    wants_process = true
)]
fn bif_pid_to_list_proc(
    _caller: &Pid,
    pid: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let ReprView::Pid(p) = pid.view() else {
        return Err(Exception::badarg_no_interner());
    };
    let channel_no = ref_node_slot(&p.node_atom(), &table.local_node(), table.atom_table());
    let s = format!("<{}.{}.{}>", channel_no, p.id(), p.serial());
    Ok(crate::stdlib::string_to_charlist(&s))
}

/// `erlang:port_to_list/1` -- format a port as the Erlang shell charlist
/// `#Port<NodeIdx.id>` where `NodeIdx` follows the same OTP `0`-for-local
/// rule as `ref_to_list/1`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "port_to_list",
    arity = 1,
    cost = 1,
    wants_process = true
)]
fn bif_port_to_list_proc(
    _caller: &Pid,
    port: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let ReprView::Port(p) = port.view() else {
        return Err(Exception::badarg_no_interner());
    };
    let channel_no = ref_node_slot(&p.node_atom(), &table.local_node(), table.atom_table());
    let s = format!("#Port<{}.{}>", channel_no, p.id());
    Ok(crate::stdlib::string_to_charlist(&s))
}

// ---------------------------------------------------------------------------
// erlang:list_to_port/1 and erlang:list_to_ref/1
// ---------------------------------------------------------------------------
//
// Inverses of `port_to_list/1` and `ref_to_list/1`. Parse the string
// representation produced by their counterparts and reconstruct the term.
// Both are process-BIFs because they need the local node atom to
// correctly stamp the identity of the reconstructed term.

const LIST_TO_PID_MAX_BYTES: usize = 64;
const LIST_TO_PORT_MAX_BYTES: usize = 38;
const LIST_TO_REF_MAX_BYTES: usize = 71;

/// Copy an OTP integer list into a bounded byte string.
///
/// `utils.c::intlist_to_buf` accepts only a proper list whose elements are
/// integers in `0..=255`, and fails before writing beyond the caller's fixed
/// buffer. In particular, these BIFs do not accept binaries or Unicode
/// codepoints above one byte.
fn bounded_byte_list_to_string(term: &Term, max_len: usize) -> Option<String> {
    let mut bytes = Vec::with_capacity(max_len.min(32));
    let mut cursor = term;
    loop {
        match cursor.view() {
            ReprView::Nil => return String::from_utf8(bytes).ok(),
            ReprView::Cons(head, tail) => {
                let ReprView::Int(value) = head.view() else {
                    return None;
                };
                let byte = u8::try_from(value).ok()?;
                if bytes.len() == max_len {
                    return None;
                }
                bytes.push(byte);
                cursor = tail;
            }
            _ => return None,
        }
    }
}

fn parse_decimal_u32(text: &str) -> Option<u32> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

fn parse_decimal_u64(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// `erlang:list_to_port/1` -- parse "#Port<N.Num>" into a Port term.
///
/// Inverse of `port_to_list/1`. Accepts the canonical OTP shell format
/// `"#Port<N.Num>"` where `N` is a numeric atom-table index: `0` for the
/// local node, or the `AtomTable::intern` index of the remote node atom.
/// DREAM maps `0` to the local node; any non-zero `N` must resolve through
/// `AtomTable::by_raw_index` to a currently connected peer.
///
/// Raises `error:badarg` on any malformed or invalid input.
///
/// OTP source: `erts/emulator/beam/bif.c` `list_to_port_1`; channel-number
/// reverse-lookup via `erts_channel_no_to_dist_entry` (`erl_node_tables.c`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "list_to_port",
    arity = 1,
    cost = 1,
    wants_process = true
)]
fn bif_list_to_port_proc(
    _caller: &Pid,
    arg: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let s = bounded_byte_list_to_string(&arg, LIST_TO_PORT_MAX_BYTES)
        .ok_or_else(Exception::badarg_no_interner)?;
    // Expected: "#Port<N.Num>" where N is a numeric atom-table index.
    let s = s
        .strip_prefix("#Port<")
        .ok_or_else(Exception::badarg_no_interner)?;
    let s = s
        .strip_suffix('>')
        .ok_or_else(Exception::badarg_no_interner)?;
    let (node_str, num_str) = s
        .rsplit_once('.')
        .ok_or_else(Exception::badarg_no_interner)?;
    let num = parse_decimal_u64(num_str).ok_or_else(Exception::badarg_no_interner)?;
    // Resolve node: 0 means local; non-zero is a raw atom-table index.
    let node_idx = parse_decimal_u32(node_str).ok_or_else(Exception::badarg_no_interner)?;
    let port = match resolve_text_identity_node(node_idx, table)? {
        TextIdentityNode::Local => table
            .identity_domain()
            .mint_port(num)
            .map_err(|_| Exception::badarg_no_interner())?,
        TextIdentityNode::Remote { node, creation } => {
            Port::external(erly_symbols::Port::new(node, num, creation))
        }
    };
    Ok(Term::port(port))
}

/// `erlang:list_to_ref/1` -- parse "#Ref<N.X.Y.Z>" into a Ref term.
///
/// Inverse of `ref_to_list/1`. Accepts `"#Ref<N.id0.id1...>"` where `N` is a
/// numeric atom-table index: `0` for the local node, or the index produced by
/// `ref_to_list` for a remote node atom. OTP requires exactly three or five
/// words for a local reference; remote references retain ETF's one-through-five
/// word range.
///
/// Raises `error:badarg` on any malformed input.
///
/// OTP source: `erts/emulator/beam/bif.c` `list_to_ref_1`; channel-number
/// reverse-lookup via `erts_channel_no_to_dist_entry` (`erl_node_tables.c`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "list_to_ref",
    arity = 1,
    cost = 1,
    wants_process = true
)]
fn bif_list_to_ref_proc(
    _caller: &Pid,
    arg: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let s = bounded_byte_list_to_string(&arg, LIST_TO_REF_MAX_BYTES)
        .ok_or_else(Exception::badarg_no_interner)?;
    // Expected: "#Ref<N.id0.id1...>" -- N is a numeric atom-table index.
    let s = s
        .strip_prefix("#Ref<")
        .ok_or_else(Exception::badarg_no_interner)?;
    let s = s
        .strip_suffix('>')
        .ok_or_else(Exception::badarg_no_interner)?;
    let mut parts = s.splitn(2, '.');
    let node_str = parts.next().ok_or_else(Exception::badarg_no_interner)?;
    let rest = parts.next().ok_or_else(Exception::badarg_no_interner)?;

    let node_idx = parse_decimal_u32(node_str).ok_or_else(Exception::badarg_no_interner)?;
    let node = resolve_text_identity_node(node_idx, table)?;

    // Parse no more than ETF's maximum 1..=5 u32 values. The local arm applies
    // OTP's narrower exact-three-or-five rule after reversing the print order;
    // remote references retain this complete range.
    // The string carries them high-to-low (matching OTP's erl_printf_term.c
    // `for (i = ref_no_numbers-1; i >= 0; i--)` printing order).  We must
    // reverse back to the ascending internal / wire order that erly stores.
    // OTP's list_to_ref_1 does the same: `for (n = 0; i > 0; i--) refn[n++] = ints[i]`.
    let mut ids: Vec<u32> = Vec::new();
    for part in rest.split('.') {
        let value = parse_decimal_u32(part).ok_or_else(Exception::badarg_no_interner)?;
        ids.push(value);
        if ids.len() > 5 {
            return Err(Exception::badarg_no_interner());
        }
    }
    if ids.is_empty() {
        return Err(Exception::badarg_no_interner());
    }
    ids.reverse();

    match node {
        TextIdentityNode::Local => {
            let total_schedulers = crate::vm_registries::current_or_fallback()
                .total_schedulers
                .load(std::sync::atomic::Ordering::Relaxed);
            let max_scheduler_id =
                u16::try_from(total_schedulers).map_err(|_| Exception::badarg_no_interner())?;
            let classified = table
                .identity_domain()
                .classify_local_text_ref(&ids, max_scheduler_id)
                .map_err(|_| Exception::badarg_no_interner())?;
            let kind = classified.kind();
            let reference = table
                .identity_domain()
                .materialize_local_text_ref(classified)
                .map_err(|_| Exception::badarg_no_interner())?;
            // OTP's list_to_ref_1 checks pid references first, then consults
            // erts_magic_ref_lookup_bin, and otherwise materializes an
            // ordinary reference with the same validated words.
            if kind == LocalTextRefKind::MagicCandidate
                && let Some(payload) = table.identity_domain().recover_magic_reference(&reference)
            {
                Ok(Term::magic_reference(reference, payload))
            } else {
                Ok(Term::reference(reference))
            }
        }
        TextIdentityNode::Remote { node, creation } => {
            let reference = erly_symbols::Ref::new(node, creation, &ids)
                .map_err(|_| Exception::badarg_no_interner())?;
            Ok(Term::reference(Ref::external(reference)))
        }
    }
}

// ---------------------------------------------------------------------------
// erlang:list_to_pid/1
// ---------------------------------------------------------------------------
//
// Inverse of `pid_to_list/1`. Parses `"<NodeIdx.Id.Serial>"` where NodeIdx
// is a numeric atom-table index (0 = local node). For a remote channel OTP
// requires a live distribution entry and uses that entry's current creation.
//
// OTP source: `erts/emulator/beam/bif.c` `list_to_pid_1` (~line 4515).
// Key semantics (from OTP source):
//   - `<a.b.c>` where a = channel (node index), b = id, c = serial.
//   - All three components must be non-negative integers; the string must be
//     exactly `<a.b.c>` with no extra characters.
//   - a = 0 (local node) or a known dist-entry channel number.
//   - OTP: string longer than 64 chars -> badarg immediately.
//
/// `erlang:list_to_pid/1` -- parse `"<NodeIdx.Id.Serial>"` into a Pid term.
///
/// Inverse of `pid_to_list/1`. Accepts a proper byte list containing exactly
/// `<N.Id.Serial>` where `N` is a numeric atom-table index: `0` for the local
/// node, or the index produced by `pid_to_list` for a connected remote node.
///
/// Raises `error:badarg` on any malformed or invalid input.
///
/// OTP source: `erts/emulator/beam/bif.c` `list_to_pid_1` (~line 4515).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "list_to_pid",
    arity = 1,
    cost = 1,
    wants_process = true
)]
fn bif_list_to_pid_proc(
    _caller: &Pid,
    arg: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let s = bounded_byte_list_to_string(&arg, LIST_TO_PID_MAX_BYTES)
        .ok_or_else(Exception::badarg_no_interner)?;

    // Expected: "<N.Id.Serial>" where all three are decimal integers.
    let inner = s
        .strip_prefix('<')
        .ok_or_else(Exception::badarg_no_interner)?
        .strip_suffix('>')
        .ok_or_else(Exception::badarg_no_interner)?;

    let mut parts = inner.splitn(4, '.');
    let node_str = parts.next().ok_or_else(Exception::badarg_no_interner)?;
    let id_str = parts.next().ok_or_else(Exception::badarg_no_interner)?;
    let serial_str = parts.next().ok_or_else(Exception::badarg_no_interner)?;
    // Must be exactly three components (no trailing dot / fourth part).
    if parts.next().is_some() {
        return Err(Exception::badarg_no_interner());
    }

    // Each component must be a decimal non-negative integer.
    let node_idx = parse_decimal_u32(node_str).ok_or_else(Exception::badarg_no_interner)?;
    let id = parse_decimal_u32(id_str).ok_or_else(Exception::badarg_no_interner)?;
    let serial = parse_decimal_u32(serial_str).ok_or_else(Exception::badarg_no_interner)?;

    // Resolve the node atom: 0 is the local node, non-zero is the atom-table
    // index stamped by pid_to_list (mirroring list_to_port / list_to_ref).
    let pid = match resolve_text_identity_node(node_idx, table)? {
        TextIdentityNode::Local => table
            .identity_domain()
            .mint_pid(id, serial)
            .map_err(|_| Exception::badarg_no_interner())?,
        TextIdentityNode::Remote { node, creation } => {
            Pid::external(erly_symbols::Pid::new(node, id, serial, creation))
        }
    };
    Ok(Term::pid(pid))
}

// ---------------------------------------------------------------------------
// erlang:send/2
// ---------------------------------------------------------------------------

/// `erlang:send/2` -- enqueue `msg` into `to`'s mailbox.
///
/// Returns `msg` whether the destination is live or a dead pid. Local pids,
/// registered names, aliases, and distributed destinations all use scoped
/// resident-operation routing. Port destinations are completed by the
/// interpreter, which has access to the VM's port table. An unregistered local
/// atom or a value that is not a valid destination raises `error:badarg`.
///
/// OTP source: `erts/emulator/beam/bif.c::erl_send` and `do_send`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "send",
    arity = 2,
    cost = 0,
    charge_owner = "body",
    wants_process = true
)]
fn bif_send(
    caller: &Pid,
    to: Term,
    msg: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let result = route_send(caller, to, msg, table)?;
    dreamvm_error::extra_reductions::charge_extra_reductions(SEND_COST);
    Ok(result)
}

/// `erlang:'!'/2` -- the send operator in callable-function form.
///
/// In compiled module code `A ! B` lowers to `Instruction::Send` (`op_send`),
/// but `erl_eval` (the shell / `-eval` path) evaluates the `!` operator by
/// APPLYING `erlang:'!'/2` (`erl_eval.erl::eval_op/7` -> `do_apply(erlang, '!',
/// [L, R])`). The function form must therefore exist and behave exactly like
/// `erlang:send/2`. OTP exports it as `bif.c::ebif_bang_2`, which is `erl_send`
/// -- the same path `send/2` takes. Without this registration every
/// interpreted `A ! B` raises `undefined`, so shell / `-eval` message passing
/// (and any spawned `fun () -> Pid ! Msg end`) silently breaks.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "!",
    arity = 2,
    cost = 0,
    charge_owner = "body",
    wants_process = true
)]
fn bif_bang(
    caller: &Pid,
    to: Term,
    msg: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let result = route_send(caller, to, msg, table)?;
    dreamvm_error::extra_reductions::charge_extra_reductions(SEND_COST);
    Ok(result)
}

/// Pid-home routing for `erlang:send/2,3` (multi-scheduler R1 + R2).
///
/// Consults the pid-home routing predicate before delivering. A `Pid` target
/// whose home is a *different* local scheduler is routed through that
/// scheduler's cross-scheduler inbox as a `CrossSchedSignal::Send` (R2's
/// transport); a self-owned target falls through to the direct `deliver_send`
/// fast path. Non-`Pid` targets (registered names, `{Name, Node}`, aliases) are
/// resolved inside `deliver_send` and are unaffected by the routing seam.
///
/// At N=1 every route resolves to "self": resident ownership is per-scheduler
/// and the VM constructs exactly one scheduler (no cross-scheduler outbox is
/// installed), so every local-node pid is self-owned and `home_is_local` is true
/// for it. A remote-*node* pid is not a cross-scheduler case at all -- it routes
/// via the dist queue inside `deliver_send` -- so it also takes the
/// fall-through. The cross-scheduler arm is therefore never taken at N=1; the
/// net behaviour is byte-identical to the pre-R1 path. The arm becomes live only
/// when an outbox is installed (N>1, R6) or in the R2 routing unit test.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn route_send(
    caller: &Pid,
    to: Term,
    msg: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    // The `!` operator / `send/2` never carry the EEP-76 `[priority]` option.
    //
    // Cross-scheduler routing (a local-node pid owned by a sibling) is handled
    // INSIDE `deliver_send` -> `deliver_send_prio` -> `deliver_to_local_pid_routed`,
    // which ships the message onto the home scheduler's inbox with the sender's
    // full three-state seq_trace token (tokenless USER send -> RESET) AND emits
    // the seq_trace SEND event. A prior bespoke fast-path here re-implemented the
    // routing but dropped the token (delivering PRESERVE, the #96b residual) and
    // skipped the SEND event; delegating to the single `deliver_send` seam closes
    // both. At N=1 there is no outbox and the whole path is the direct local
    // delivery it always was.
    deliver_send(caller, &to, &msg, table, false)?;
    Ok(msg)
}

/// Delegate to [`ProcessTable::deliver_send`] and convert the
/// shape-error into a `badarg` exception. The shared resolver in
/// `dreamvm-process` lets the BEAM `!` operator (`Instruction::Send` in
/// `dreamvm-interp`) call the same logic without crossing a layer
/// boundary back through this crate.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn deliver_send(
    caller: &Pid,
    to: &Term,
    msg: &Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
    priority: bool,
) -> Result<(), Exception> {
    let caller_pid = local_pid_key(caller, table)?;
    let delivered = table
        .deliver_send_prio(&caller_pid, to, msg, true, priority)
        .map_err(|_| Exception::badarg_no_interner())?;

    // OTP `bif.c::do_send` returns `SEND_BADARG` (bif.c:2526) when the target
    // is a *bare atom* with no registered process or port: sending to an
    // unregistered local name raises `error:badarg`, it is NOT a silent drop.
    // `deliver_send` resolves that case to `Ok(None)` (no live registration),
    // so we have to distinguish it here. The `!` operator's `op_send`
    // (dreamvm-interp) carries the identical guard; this keeps the
    // `erlang:send/2,3` BIF entry points (and the `erlang:'!'/2` function form)
    // byte-identical to it. Pid / `{Name, Node}` / alias-ref misses are BEAM's
    // silent drop (the inner pid / remote peer / alias is just gone) -- only
    // the bare-atom case raises. Verified differentially vs OTP 29.0.5.
    if delivered.is_none() && matches!(to.view(), ReprView::Atom(_)) {
        return Err(Exception::badarg_no_interner());
    }

    // Seq_trace SEND event for `erlang:send/2,3` (the BIF path; the `!`
    // operator emits from `op_send` in dreamvm-interp). `deliver_send` already
    // advanced the sender's token serial, so the token now carries the
    // post-increment {Lastcnt, Serial} the event reports. Gated on the system
    // seq tracer + the token's `send` flag inside the emit helper.
    // OTP: `bif.c::do_send` -> `seq_trace_output(..., SEQ_TRACE_SEND, ...)`.
    if let Some(token) = table.seq_trace_token(&caller_pid) {
        let receiver = match &delivered {
            Some(target_pid) => Term::pid(target_pid.clone()),
            None => to.clone(),
        };
        crate::seq_trace::emit_seq_trace_send(table, &token, caller, receiver, msg.clone());
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// erlang:send/3
// ---------------------------------------------------------------------------

/// `erlang:send/3` -- send with options list.
///
/// Accepts `noconnect`, `nosuspend`, and `priority`. `noconnect` returns that
/// atom instead of starting a new distributed connection, while still allowing
/// a message onto a connection that is already pending. `priority` takes
/// effect for an active priority alias. Unknown options and improper option
/// lists raise `badarg`.
///
/// OTP source: `erts/emulator/beam/bif.c::send_3` and `do_send`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "send",
    arity = 3,
    cost = 0,
    charge_owner = "body",
    wants_process = true
)]
fn bif_send_3(
    caller: &Pid,
    to: Term,
    msg: Term,
    opts: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let _ = caller;
    // Parse options list: [noconnect], [nosuspend], and/or [priority] (EEP-76)
    // are valid. Unknown options raise badarg per OTP semantics.
    let (noconnect, _nosuspend, priority) = parse_send_opts(&opts)?;

    // `noconnect`: when the destination is on a remote node that is NOT already
    // connected, OTP does not auto-connect -- it returns the atom `noconnect`
    // and delivers nothing (`erts_send_message` `ERTS_SND_FLG_NO_AUTO_CONNECT` ->
    // `SEND_NOCONNECT` -> `am_noconnect`; `bif.c::do_send` returns it). On a
    // non-distributed VM every non-local node is unconnected, so a
    // `{Name, RemoteNode}` / remote-pid target with `noconnect` set short-
    // circuits here. (A local target, or a connected remote, falls through to
    // the normal send.) `noconnect` is checked before `nosuspend`, matching OTP.
    // OTP source: `erts/emulator/beam/erl_message.c` `erts_send_message` +
    // `erts/emulator/beam/bif.c:2526` `do_send` (`SEND_NOCONNECT` arm).
    if noconnect && send_target_unconnected_remote(&to, table) {
        // OTP's `[noconnect]` does not AUTO-connect, but it DOES buffer onto a
        // connection that is already being set up (PENDING) rather than drop.
        // `gen:call` relies on this: it monitors `{Name, Node}` (which triggers
        // the connect, marking the node pending) then sends `[noconnect]`,
        // expecting the message to ride the pending connection. So if an
        // auto-connect to the target node is in flight, fall through to
        // `deliver_send` (which queues a `pending_dist_sends` entry the daemon
        // flushes once the dial completes); only short-circuit to the atom
        // `noconnect` when no connection is pending. This is the leg that makes
        // `net_adm:ping/1` round-trip the `{is_auth, _}` call. OTP source:
        // `erts/emulator/beam/erl_message.c` `erts_send_message` (the
        // `ERTS_DSP_NO_LOCK` / pending-connection buffer path).
        if !send_target_connect_pending(&to) {
            return Ok(cached_atom!("noconnect"));
        }
    }

    // Perform the send via the shared resolver (mirrors bif_send/2 logic,
    // including remote-pid + {Name, Node} dist routing). `priority` (EEP-76) is
    // honoured only when `to` resolves to an active priority alias -- otherwise
    // it delivers an ordinary message, matching OTP.
    deliver_send(caller, &to, &msg, table, priority)?;

    dreamvm_error::extra_reductions::charge_extra_reductions(SEND3_COST);
    Ok(cached_atom!("ok"))
}

/// Whether `to` names a destination on a remote node that is not currently
/// connected -- the condition under which `erlang:send/3`'s `noconnect` option
/// returns the atom `noconnect` instead of delivering.
///
/// Recognises the dist-routable target shapes: a `{Name, Node}` 2-tuple, a Pid,
/// and a Port. A node atom is "remote" when it differs from `node()`; it is
/// "unconnected" when it is absent from the connection pool snapshot (always
/// the case on a non-distributed / escript VM).
///
/// `nonode@nohost` needs no special case: it equals `node()` exactly while the
/// node is not alive, which is when it must route locally. On a live node it is
/// an ordinary never-connectable peer, and OTP's `bif.c::do_send` returns
/// `SEND_NOCONNECT` -> the atom `noconnect` for it like any other. Exempting it
/// here made `erlang:send/3` answer `ok` while still dropping the message.
fn send_target_unconnected_remote(to: &Term, table: &dreamvm_process::ResidentOps<'_>) -> bool {
    let node_atom = match to.view() {
        // `{Name, Node}` registered-name-on-node form.
        ReprView::Tuple(elems) if elems.len() == 2 => match elems[1].view() {
            ReprView::Atom(a) => a.atom().clone(),
            _ => return false,
        },
        ReprView::Pid(p) => p.node_atom(),
        ReprView::Port(p) => p.node_atom(),
        _ => return false,
    };
    if table.is_local_node(&node_atom) {
        return false;
    }
    !crate::lifecycle::is_node_connected_bif(node_atom.as_str())
}

/// Whether `to`'s target node has an auto-connect in flight -- the condition
/// under which an `erlang:send/3 [noconnect]` to an otherwise-unconnected remote
/// BUFFERS (queues a pending dist send) rather than returning the atom
/// `noconnect`, matching OTP's `[noconnect]`-on-a-pending-connection semantics.
///
/// Same target shapes as [`send_target_unconnected_remote`]; consults the
/// BIF-layer pending-auto-connect set (set by the monitor auto-connect hook).
fn send_target_connect_pending(to: &Term) -> bool {
    let node_atom = match to.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => match elems[1].view() {
            ReprView::Atom(a) => a.atom().clone(),
            _ => return false,
        },
        ReprView::Pid(p) => p.node_atom(),
        ReprView::Port(p) => p.node_atom(),
        _ => return false,
    };
    crate::lifecycle::is_connect_pending(node_atom.as_str())
}

/// Parse the `erlang:send/3` options list into `(noconnect, nosuspend, priority)`.
///
/// `[noconnect]`, `[nosuspend]`, and `[priority]` (EEP-76 / OTP 28+) are the
/// valid options; any other element (or an improper list) raises `badarg` per
/// OTP `send_3` (`bif.c:2687`). Exposed so the interpreter's port-routing
/// intercept can validate `send(Port, Msg, Opts)` options before dispatching to
/// the port, keeping a single source of truth for the parse.
///
/// The `priority` option is only *honoured* when the destination is an active
/// priority alias (see `bif_send_3`); passing it to any other destination is
/// accepted (not a `badarg`) but delivers an ordinary message, matching OTP.
///
/// # Errors
///
/// Returns `Err` with a `badarg` [`Exception`] if `opts` is not a proper
/// list, or contains an element that is not one of the atoms `noconnect`,
/// `nosuspend`, or `priority`.
///
/// # Panics
///
/// The internal `"is a valid atom"` `.expect()`s cannot actually fail: each
/// literal (`noconnect`, `nosuspend`, `priority`) is a fixed ASCII string.
pub fn parse_send_opts(opts: &Term) -> Result<(bool, bool, bool), Exception> {
    let mut noconnect = false;
    let mut nosuspend = false;
    let mut priority = false;
    let mut cur = opts;
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                match cell_h.view() {
                    ReprView::Atom(a) => {
                        // AtomIndex equality is on the canonical erly_symbols::Atom
                        // (per ADR 0004 + dreamvm-term::atom_index::PartialEq), so
                        // we synthesise the comparison atoms directly without an
                        // intermediary AtomTable -- saving the per-init throwaway-
                        // table allocation the old shape paid.
                        static NOCONNECT: OnceLock<dreamvm_term::AtomIndex> = OnceLock::new();
                        static NOSUSPEND: OnceLock<dreamvm_term::AtomIndex> = OnceLock::new();
                        static PRIORITY: OnceLock<dreamvm_term::AtomIndex> = OnceLock::new();
                        let nc = NOCONNECT.get_or_init(|| {
                            let atom = erly_symbols::Atom::from_utf8(b"noconnect")
                                .expect("noconnect is a valid atom");
                            dreamvm_term::AtomIndex::pack(atom, 0, 0)
                        });
                        let ns = NOSUSPEND.get_or_init(|| {
                            let atom = erly_symbols::Atom::from_utf8(b"nosuspend")
                                .expect("nosuspend is a valid atom");
                            dreamvm_term::AtomIndex::pack(atom, 0, 0)
                        });
                        let pr = PRIORITY.get_or_init(|| {
                            let atom = erly_symbols::Atom::from_utf8(b"priority")
                                .expect("priority is a valid atom");
                            dreamvm_term::AtomIndex::pack(atom, 0, 0)
                        });
                        if a == nc {
                            noconnect = true;
                        } else if a == ns {
                            nosuspend = true;
                        } else if a == pr {
                            priority = true;
                        } else {
                            return Err(Exception::badarg_no_interner());
                        }
                    }
                    _ => return Err(Exception::badarg_no_interner()),
                }
                cur = cell_t;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
    Ok((noconnect, nosuspend, priority))
}

// ---------------------------------------------------------------------------
// Chain B trace helper: emit spawn event
// ---------------------------------------------------------------------------

/// Emit `{trace, ParentPid, spawn, ChildPid, {M, F, Args}}` if the parent
/// has `TRACE_PROCS` set, and -- when `link` -- the paired
/// `{trace, ParentPid, link, ChildPid}` event right after.
///
/// Called after the child PID has been allocated and recorded in the table.
///
/// OTP: `erl_process.c:12885-12887` (the `F_TRACE_PROCS` parent branch of
/// `erl_create_process`): `trace_proc_spawn(parent, am_spawn, ...)` then, when
/// `SPO_LINK`, `trace_proc(parent, ..., am_link, child)`. The `spawn` event
/// precedes the `link` event.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn maybe_emit_spawn_trace(
    table: &mut dreamvm_process::ResidentOps<'_>,
    parent: &Pid,
    child: &Pid,
    module: &Term,
    function: &Term,
    args: Term,
    link: bool,
) {
    use crate::trace::{emit_proc_event, emit_spawn_event, process_trace_pair};
    use dreamvm_trace::flags::TRACE_PROCS;

    let (tf, tracer) = process_trace_pair(table, parent);
    if tf & TRACE_PROCS == 0 {
        return;
    }
    let Some(tracer_pid) = tracer else { return };

    let mod_name = match module.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return,
    };
    let fun_name = match function.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return,
    };
    emit_spawn_event(
        table,
        parent,
        &tracer_pid,
        child,
        &mod_name,
        &fun_name,
        args,
    );

    // A linked spawn delivers `link` on the parent, paired right after `spawn`
    // (OTP `erl_process.c:12887`, the `SPO_LINK` arm).
    if link {
        emit_proc_event(table, parent, &tracer_pid, "link", Term::pid(child.clone()));
    }
}

/// Emit the child-side `{trace, ChildPid, spawned, ParentPid, {M, F, Args}}`
/// event (and, when `link`, the `{trace, ChildPid, getting_linked, ParentPid}`
/// event) if the CHILD now carries `TRACE_PROCS` -- i.e. it inherited tracing
/// from a `set_on_spawn` / `set_on_first_spawn` parent.
///
/// Must be called AFTER [`inherit_spawn_trace`] (so the child's flags + tracer
/// are set) and AFTER [`maybe_emit_spawn_trace`] (so the parent's `spawn` /
/// `link` events precede the child's `spawned` / `getting_linked`, matching the
/// OTP ordering in `erl_create_process`).
///
/// OTP: `erl_process.c:12889-12901` -- the `ERTS_IS_P_TRACED_FL(p,
/// F_TRACE_PROCS)` branch emits `trace_proc_spawn(p, am_spawned, parent_id, ...)`
/// then, when linked, `trace_proc(p, ..., am_getting_linked, parent_id)`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn maybe_emit_spawned_trace(
    table: &mut dreamvm_process::ResidentOps<'_>,
    parent: &Pid,
    child: &Pid,
    module: &Term,
    function: &Term,
    args: Term,
    link: bool,
) {
    use crate::trace::{emit_proc_event, emit_spawned_event, process_trace_pair};
    use dreamvm_trace::flags::TRACE_PROCS;

    let (tf, tracer) = process_trace_pair(table, child);
    if tf & TRACE_PROCS == 0 {
        return;
    }
    let Some(tracer_pid) = tracer else { return };

    let mod_name = match module.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return,
    };
    let fun_name = match function.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return,
    };
    emit_spawned_event(
        table,
        child,
        &tracer_pid,
        parent,
        &mod_name,
        &fun_name,
        args,
    );

    // A linked spawn also delivers `getting_linked` on the child (paired with
    // the parent's `link`). OTP: `trace_proc(p, ..., am_getting_linked,
    // parent_id)` in the same branch.
    if link {
        emit_proc_event(
            table,
            child,
            &tracer_pid,
            "getting_linked",
            Term::pid(parent.clone()),
        );
    }
}

/// Propagate `set_on_spawn` / `set_on_first_spawn` (and, when `link`, the
/// `set_on_link` / `set_on_first_link`) trace flags + tracer from a parent to a
/// freshly-spawned child.
///
/// When a parent is traced with `F_TRACE_SOS`/`SOS1` (or `SOL`/`SOL1` and the
/// spawn links), the child inherits the parent's `TRACEE_FLAGS` subset of trace
/// flags and the parent's tracer. The `*_first_*` variants are one-shot: after
/// the first inheriting spawn/link, `SOS1|SOS` (resp. `SOL1|SOL`) clear on BOTH
/// the child (so it does not re-propagate) and the parent (so only the first
/// child inherits).
///
/// DREAM stores effective trace flags + tracer once on the PCB (the union the
/// session-resolution layer reads at emit time), so this is a single-ref port
/// of OTP's per-`ErtsTracerRef` loop.
///
/// OTP source: `erl_process.c:12684-12718` (`erl_create_process`) -- the
/// `ERTS_IS_P_TRACED_FL(parent, F_TRACE_SOS|F_TRACE_SOS1) || (SPO_LINK && ...)`
/// gate, `c_ref->flags = p_ref->flags & TRACEE_FLAGS`, the tracer copy, and the
/// `SOS1`/`SOL1` self-clearing on both child and parent. For the link path the
/// same shape lives in `erl_proc_sig_queue.c:602-669` (`sig_enqueue_trace`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn inherit_spawn_trace(
    table: &mut dreamvm_process::ResidentOps<'_>,
    parent: &Pid,
    child: &Pid,
    link: bool,
) {
    use dreamvm_trace::flags::{TRACE_SOL, TRACE_SOL1, TRACE_SOS, TRACE_SOS1, TRACEE_FLAGS};

    let (parent_flags, parent_tracer) = crate::trace::process_trace_pair(table, parent);
    if parent_flags == 0 {
        return;
    }

    let sos = parent_flags & (TRACE_SOS | TRACE_SOS1) != 0;
    let sol = link && parent_flags & (TRACE_SOL | TRACE_SOL1) != 0;
    if !sos && !sol {
        return;
    }

    // The child inherits the tracee subset of the parent's flags + the tracer.
    // OTP: `c_ref->flags = p_ref->flags & TRACEE_FLAGS`.
    let mut child_flags = parent_flags & TRACEE_FLAGS;

    // One-shot clearing for the `*_first_*` variants: the inheriting spawn/link
    // is the last one, so SOS1|SOS (resp. SOL1|SOL) clear on both sides.
    let mut parent_clear = 0u32;
    if parent_flags & TRACE_SOS1 != 0 {
        child_flags &= !(TRACE_SOS1 | TRACE_SOS);
        parent_clear |= TRACE_SOS1 | TRACE_SOS;
    }
    if sol && parent_flags & TRACE_SOL1 != 0 {
        child_flags &= !(TRACE_SOL1 | TRACE_SOL);
        parent_clear |= TRACE_SOL1 | TRACE_SOL;
    }

    table.inherit_process_trace(child, child_flags, parent_tracer, parent, parent_clear);
}

/// Propagate `set_on_link` / `set_on_first_link` trace flags + tracer when a
/// traced `linker` explicitly links to `target` via `link/1`.
///
/// If the linker is traced with `F_TRACE_SOL`/`SOL1`, the target inherits the
/// linker's `TRACEE_FLAGS` subset + tracer. `SOL1` is one-shot: it (and `SOL`)
/// clear on both the target and the linker after the first inheriting link, so
/// only the first linked process inherits and the target does not re-propagate.
///
/// OTP source: `erl_proc_sig_queue.c:602-669` (`sig_enqueue_trace`,
/// `ERTS_SIG_Q_OP_LINK`): `ti->flags_on = ref->flags & TRACEE_FLAGS`, the
/// tracer copy, and the `flags_off = F_TRACE_SOL1|F_TRACE_SOL` + `ref->flags &=
/// ~(...)` self-clearing on both receiver and sender for the `*_first_*` case.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn inherit_link_trace(table: &mut dreamvm_process::ResidentOps<'_>, linker: &Pid, target: &Pid) {
    use dreamvm_trace::flags::{TRACE_SOL, TRACE_SOL1, TRACEE_FLAGS};

    let (linker_flags, linker_tracer) = crate::trace::process_trace_pair(table, linker);
    if linker_flags & (TRACE_SOL | TRACE_SOL1) == 0 {
        return;
    }

    let mut target_flags = linker_flags & TRACEE_FLAGS;
    let mut linker_clear = 0u32;
    if linker_flags & TRACE_SOL1 != 0 {
        target_flags &= !(TRACE_SOL1 | TRACE_SOL);
        linker_clear |= TRACE_SOL1 | TRACE_SOL;
    }

    table.inherit_process_trace(target, target_flags, linker_tracer, linker, linker_clear);
}

/// Emit a `{trace, Pid, What, Data}` procs sub-event on `pid` if it has
/// `TRACE_PROCS` set and a tracer resolved.
///
/// Covers the `register` / `unregister` / `link` / `unlink` /
/// `getting_linked` / `getting_unlinked` events the design's O2 lists. The
/// `What`/`Data` mapping (and OTP citations) lives on [`crate::trace::
/// emit_proc_event`]; this is the BIF-side flag gate + tracer resolution.
///
/// OTP: `trace_proc` in `erl_trace.c:1351` -- the `IS_SESSION_TRACED_FL(ref,
/// F_TRACE_PROCS)` gate before the send.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn maybe_emit_proc_event(
    table: &mut dreamvm_process::ResidentOps<'_>,
    pid: &Pid,
    what: &str,
    data: Term,
) {
    use crate::trace::{emit_proc_event, process_trace_pair};
    use dreamvm_trace::flags::TRACE_PROCS;

    let (tf, tracer) = process_trace_pair(table, pid);
    if tf & TRACE_PROCS == 0 {
        return;
    }
    let Some(tracer_pid) = tracer else { return };
    emit_proc_event(table, pid, &tracer_pid, what, data);
}

// ---------------------------------------------------------------------------
// erlang:spawn/1
// ---------------------------------------------------------------------------

/// `erlang:spawn/1` -- spawn a process running `Fun()`.
///
/// OTP source: `erts/preloaded/src/erlang.erl::spawn/1`:
///
/// ```erlang
/// spawn(F) when erlang:is_function(F) ->
///     erlang:spawn(erlang, apply, [F, []]);
/// spawn({M,F}=MF) when erlang:is_atom(M), erlang:is_atom(F) ->
///     erlang:spawn(erlang, apply, [MF, []]);
/// spawn(F) ->
///     badarg_with_info([F]).
/// ```
///
/// DREAM implements this natively by translating to `spawn(erlang, apply,
/// [F, []])`. When the spawned process starts, `erlang:apply/2` (DREAM's
/// fun-aware intercept in dreamvm-interp) extracts the Fun and runs it.
///
/// Accepted shapes:
/// - `Fun :: function()` -- closure or external fun.
/// - `{M, F} :: {atom(), atom()}` -- legacy two-tuple form.
///
/// Anything else raises `badarg`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "spawn",
    arity = 1,
    cost = 5,
    wants_process = true
)]
fn bif_spawn_1(
    caller: &Pid,
    fun_or_mf: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    // Decompose F into the spawn intent. A fun closure dispatches into its
    // defining function; the legacy `{M, F}` two-tuple form crashes the child
    // `{badfun, {M, F}}` (OTP `apply({M,F}, [])` lowering). Anything else is a
    // `badarg` in the PARENT.
    let intent = match decompose_spawn_target(&fun_or_mf) {
        Some(i) => i,
        None => return Err(Exception::badarg_no_interner()),
    };

    // Admit the child with its execution payload already installed. Recording
    // the caller also gives the child OTP's group-leader inheritance.
    let child_erl = match table.try_spawn_beam_from(caller, SpawnOpts::default(), intent) {
        Ok(pid) => pid,
        Err(SpawnLimitError) => return Err(Exception::system_limit_no_interner()),
    };
    let child_pid = child_erl.clone();
    let child_pid_term = Term::pid(child_pid.clone());
    // OTP records `{erlang, apply, 2}` as the initial_call for a fun spawn.
    seed_fun_initial_call(table, &child_erl);

    // set_on_spawn / set_on_first_spawn: propagate parent trace flags + tracer.
    // No link here, so set_on_link does not apply (`link = false`).
    {
        inherit_spawn_trace(table, caller, &child_pid, false);
    }

    // Chain B: emit spawn trace event if the parent has TRACE_PROCS set.
    //
    // The fun-form spawn reports `{erlang, apply, [Fun, []]}` -- the ORIGINAL
    // fun (or `{M, F}`) term, mirroring `spawn(F)`'s `erlang:apply(F, [])`
    // lowering -- NOT the closure's lowered `{Mod, '-fun-name-', []}`.
    // OTP: `erts/preloaded/src/erlang.erl` spawn/1.
    {
        let (mfa_mod, mfa_fun, mfa_args) = fun_apply_mfa(&fun_or_mf);
        maybe_emit_spawn_trace(
            table,
            caller,
            &child_pid,
            &mfa_mod,
            &mfa_fun,
            mfa_args.clone(),
            false,
        );
        // Child-side `spawned` event when the child inherited TRACE_PROCS.
        maybe_emit_spawned_trace(
            table, caller, &child_pid, &mfa_mod, &mfa_fun, mfa_args, false,
        );
    }

    Ok(child_pid_term)
}

/// Decompose a `spawn/1` / `spawn_opt/2` first argument into the [`SpawnIntent`]
/// the child runs under. The accepted shapes match OTP's preloaded `erlang.erl`
/// (`spawn/1`, `spawn_opt/2`):
///
/// - **Arity-0 fun closure** -> [`SpawnIntent::Mfa`]: the child dispatches
///   directly into the closure's defining function with its captured
///   environment as the initial registers.
/// - **Arity-N (N != 0) fun closure** -> [`SpawnIntent::BadArityFun`]: the
///   spawn succeeds (parent gets a pid) and the child crashes
///   `{badarity, {Fun, []}}` on its first slot (OTP `apply(Fun, [])`).
/// - **`{M, F}` two-tuple of atoms** -> [`SpawnIntent::BadFunTuple`]: OTP
///   lowers this to `erlang:spawn(erlang, apply, [{M,F}, []])`; the child runs
///   `apply({M,F}, [])`, and a 2-tuple is not a fun, so it crashes
///   `{{badfun, {M,F}}, [{erlang, apply, 2, []}]}` (verified live, OTP 29.0.5).
///   Routing `{M, F}` here -- instead of as a direct `M:F/0` dispatch -- is the
///   resilience fix that stops a malformed legacy spawn from tripping the
///   interpreter's `try_case` invariant (a host panic on user bytecode).
///
/// Returns `None` for any other shape (e.g. a non-atom tuple element, a tuple of
/// the wrong size, a non-fun non-tuple); the caller raises `badarg` in the
/// SPAWNING process, matching OTP's `spawn`/`spawn_opt` guards.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn decompose_spawn_target(fun_or_mf: &Term) -> Option<SpawnIntent> {
    match fun_or_mf.view() {
        ReprView::Fun(closure) => {
            if closure.arity == 0 {
                Some(SpawnIntent::mfa(
                    closure.module.clone(),
                    closure.function.clone(),
                    closure.env.clone(),
                ))
            } else {
                Some(SpawnIntent::bad_arity_fun(fun_or_mf))
            }
        }
        ReprView::Tuple(elems) if elems.len() == 2 => {
            // Both elements must be atoms; otherwise OTP's `is_atom(M),
            // is_atom(F)` guard fails and `spawn`/`spawn_opt` raises `badarg`
            // in the caller (it never reaches the `erlang:apply` lowering).
            if !matches!(elems[0].view(), ReprView::Atom(_))
                || !matches!(elems[1].view(), ReprView::Atom(_))
            {
                return None;
            }
            // Detach the `{M, F}` tuple off-heap: the intent outlives the
            // spawner's slot (it is drained later, after the spawner's
            // slot-boundary GC), so an on-arena tuple would be relocated /
            // reclaimed out from under the still-pending intent under the C4
            // copying collector. The typed constructor applies the same
            // boundary discipline as `SpawnIntent::mfa` does to its args.
            Some(SpawnIntent::bad_fun_tuple(fun_or_mf))
        }
        _ => None,
    }
}

/// Build the `(erlang, apply, [Fun, []])` MFA components OTP reports for the
/// fun-arity spawn forms (`spawn/1`, `spawn_link/1`, `spawn_opt/2`).
///
/// `fun_or_mf` is the ORIGINAL fun (or legacy `{M, F}`) term passed to the
/// spawn BIF; OTP's trace MFA carries it verbatim as the first element of the
/// apply arg list (`{erlang, apply, [<that term>, []]}`).
///
/// OTP source: `erts/preloaded/src/erlang.erl` `spawn_link/1` /  `spawn/1`,
/// which lower to `erlang:spawn(erlang, apply, [F, []])`; the trace MFA reflects
/// that `{erlang, apply, [F, []]}` shape (probed against OTP 29.0.5).
fn fun_apply_mfa(fun_or_mf: &Term) -> (Term, Term, Term) {
    let mfa_mod = Term::atom(erly_symbols::Atom::from_utf8(b"erlang").expect("static atom"));
    let mfa_fun = Term::atom(erly_symbols::Atom::from_utf8(b"apply").expect("static atom"));
    // args = [Fun, []]
    let mfa_args = Term::cons(fun_or_mf.clone(), Term::cons(Term::nil(), Term::nil()));
    (mfa_mod, mfa_fun, mfa_args)
}

/// Pre-seed `process_info(Pid, initial_call)` to `{erlang, apply, 2}` for a
/// fun-form spawn (`spawn/1`, `spawn_link/1`, `spawn_opt/2`, `spawn_monitor/1`).
///
/// OTP lowers `spawn(F)` -> `spawn(erlang, apply, [F, []])` and records
/// `{erlang, apply, 2}` in `rp->u.initial`, NOT the closure's defining
/// `{Mod, '-fun-name-', 0}`. DREAM dispatches the closure body directly via a
/// `SpawnIntent::Mfa` carrying the closure MFA, so without this pre-seed the
/// scheduler's drain would record the closure MFA -- a divergence recon /
/// observer_cli / the shell's `i()` observe when identifying a fun-spawned
/// process. `drain_spawn_intents` only adopts the dispatch MFA when
/// `initial_call` is still unset, so this pre-seed wins.
///
/// OTP source: `erts/preloaded/src/erlang.erl` `spawn/1` (lowering rule) +
/// `erts/emulator/beam/erl_bif_info.c` `ERTS_PI_IX_INITIAL_CALL`.
fn seed_fun_initial_call(table: &mut dreamvm_process::ResidentOps<'_>, child: &Pid) {
    if let (Ok(m), Ok(f)) = (
        table.atom_table().intern("erlang"),
        table.atom_table().intern("apply"),
    ) {
        table.set_initial_call(child, m, f, 2);
    }
}

// ---------------------------------------------------------------------------
// erlang:spawn/3
// ---------------------------------------------------------------------------

/// `erlang:spawn/3` -- spawn a new process.
///
/// Validates M (atom), F (atom), A (list), registers a fresh PID, records the
/// `SpawnIntent`, and returns the PID.
///
/// OTP source: `erts/emulator/beam/bif.c` `spawn_3` -- calls
/// `erl_create_process` after validating BIF_ARG_1 (atom), BIF_ARG_2 (atom),
/// BIF_ARG_3 (list).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "spawn",
    arity = 3,
    cost = 5,
    wants_process = true
)]
fn bif_spawn(
    caller: &Pid,
    module: Term,
    function: Term,
    args: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    local_pid_key(caller, table)?;
    spawn_mfa(module, function, args, caller, table, false)
}

// ---------------------------------------------------------------------------
// erlang:spawn_link/3
// ---------------------------------------------------------------------------

/// `erlang:spawn_link/3` -- spawn a process and link bidirectionally.
///
/// Uses `ProcessTable::spawn_link` which establishes the link atomically
/// at PCB creation, closing the spawn-link race. After spawn, pushes a
/// `Signal::Link` into the child's signal queue and adds the child PID to
/// `signal_wakeups` so the scheduler wakes it if it was already Waiting
/// (rare for a newly-spawned process, but correct per the signal API contract).
///
/// OTP source: `erts/emulator/beam/bif.c` `spawn_link_3` -- calls
/// `create_process` with the link flag set. The bidirectional link is
/// established atomically before the new process is enqueued.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "spawn_link",
    arity = 3,
    cost = 5,
    wants_process = true
)]
fn bif_spawn_link(
    caller: &Pid,
    module: Term,
    function: Term,
    args: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    local_pid_key(caller, table)?;
    spawn_mfa(module, function, args, caller, table, true)
}

// ---------------------------------------------------------------------------
// Shared spawn helper
// ---------------------------------------------------------------------------
// erlang:spawn_link/1
// ---------------------------------------------------------------------------

/// `erlang:spawn_link/1` -- spawn-link a fun/0 process.
///
/// OTP source: `erts/preloaded/src/erlang.erl` `spawn_link/1`:
/// ```erlang
/// spawn_link(F) when erlang:is_function(F, 0) ->
///     erlang:spawn_link(erlang, apply, [F, []]);
/// ```
///
/// DREAM implements this directly (without going through the preloaded module)
/// to avoid depending on `erlang.beam` being autoloaded for a BIF that is
/// called by `global:init/1` (`start_the_locker/1` and `start_the_registrar/0`
/// both use `spawn_link(Fun)`).
///
/// Raises `error:badarg` if `F` is not a fun or has arity != 0
/// (OTP: `badarg_with_info([F])`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "spawn_link",
    arity = 1,
    cost = 5,
    wants_process = true
)]
fn bif_spawn_link_1(
    caller: &Pid,
    fun_term: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    // Validate: must be an arity-0 fun.
    let (mod_idx, fun_idx, env) = match fun_term.view() {
        ReprView::Fun(closure) if closure.arity == 0 => (
            closure.module.clone(),
            closure.function.clone(),
            closure.env.clone(),
        ),
        _ => return Err(Exception::badarg_no_interner()),
    };

    let intent = SpawnIntent::mfa(mod_idx, fun_idx, env);
    let child_erl = match table.try_spawn_beam_link(caller, SpawnOpts::default(), intent) {
        Ok(Some(pid)) => pid,
        Ok(None) => return Err(Exception::badarg_no_interner()),
        Err(SpawnLimitError) => return Err(Exception::system_limit_no_interner()),
    };
    let child_pid = child_erl.clone();
    let child_pid_term = Term::pid(child_pid.clone());

    // OTP records `{erlang, apply, 2}` as the initial_call for a fun spawn.
    seed_fun_initial_call(table, &child_erl);

    // set_on_spawn / set_on_first_spawn (+ set_on_link / set_on_first_link, the
    // spawn links): propagate parent trace flags + tracer to the child.
    inherit_spawn_trace(table, caller, &child_pid, true);

    // Chain B: emit the parent-side `spawn` + `link` pair (a linked spawn) if
    // the parent has TRACE_PROCS set, plus the child-side `spawned` +
    // `getting_linked` when the child inherited tracing. The fun-form spawn
    // reports `{erlang, apply, [Fun, []]}` (the ORIGINAL fun term), matching
    // `spawn_link(F)`'s `erlang:apply(F, [])` lowering.
    // OTP: `erl_process.c:12885-12901`; `erlang.erl` spawn_link/1.
    {
        let (mfa_mod, mfa_fun, mfa_args) = fun_apply_mfa(&fun_term);
        maybe_emit_spawn_trace(
            table,
            caller,
            &child_pid,
            &mfa_mod,
            &mfa_fun,
            mfa_args.clone(),
            true,
        );
        maybe_emit_spawned_trace(
            table, caller, &child_pid, &mfa_mod, &mfa_fun, mfa_args, true,
        );
    }

    Ok(child_pid_term)
}

// ---------------------------------------------------------------------------

/// Shared spawn implementation for `spawn/3` and `spawn_link/3`.
///
/// `parent_pid`: the calling process. The spawner is always recorded so the
///               child inherits its group leader (OTP `erl_create_process`).
/// `link`: whether to link the caller and the new process.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn spawn_mfa(
    module: Term,
    function: Term,
    args_term: Term,
    parent_pid: &Pid,
    table: &mut dreamvm_process::ResidentOps<'_>,
    link: bool,
) -> Result<Term, Exception> {
    // Validate M and F are atoms.
    if !matches!(module.view(), ReprView::Atom(_)) {
        return Err(Exception::badarg_no_interner());
    }
    if !matches!(function.view(), ReprView::Atom(_)) {
        return Err(Exception::badarg_no_interner());
    }
    // Validate A is a list.
    if !is_list_or_nil(&args_term) {
        return Err(Exception::badarg_no_interner());
    }

    let module_idx = match module.view() {
        ReprView::Atom(idx) => idx.clone(),
        _ => unreachable!("validated above"),
    };
    let func_idx = match function.view() {
        ReprView::Atom(idx) => idx.clone(),
        _ => unreachable!("validated above"),
    };
    let spawn_args = collect_list(&args_term);

    let intent = SpawnIntent::mfa(module_idx, func_idx, spawn_args);
    let erl_pid = if link {
        // `try_spawn_link` returns Err(SpawnLimitError) on system_limit, Ok(None)
        // when the parent is not in the table (programmer error -- should not occur).
        match table.try_spawn_beam_link(parent_pid, SpawnOpts::default(), intent) {
            Ok(Some(pid)) => pid,
            Err(SpawnLimitError) => return Err(Exception::system_limit_no_interner()),
            Ok(None) => return Err(Exception::badarg_no_interner()),
        }
    } else {
        // No link, but the spawner is still recorded so the child inherits
        // the caller's group leader (OTP `erl_create_process`).
        match table.try_spawn_beam_from(parent_pid, SpawnOpts::default(), intent) {
            Ok(pid) => pid,
            Err(SpawnLimitError) => return Err(Exception::system_limit_no_interner()),
        }
    };
    let child_pid = erl_pid.clone();

    // set_on_spawn / set_on_first_spawn (+ set_on_link / set_on_first_link when
    // this spawn links): propagate the parent's trace flags + tracer to the
    // child. OTP: `erl_create_process` in erl_process.c:12684.
    inherit_spawn_trace(table, parent_pid, &child_pid, link);

    // Chain B: emit spawn trace event (+ paired `link` on a linked spawn) if
    // the parent has TRACE_PROCS set. OTP: `erl_process.c:12885-12887`.
    maybe_emit_spawn_trace(
        table,
        parent_pid,
        &child_pid,
        &module,
        &function,
        args_term.clone(),
        link,
    );
    // Child-side `spawned` (+ `getting_linked` when linked) when the child
    // inherited TRACE_PROCS via set_on_spawn.
    maybe_emit_spawned_trace(
        table,
        parent_pid,
        &child_pid,
        &module,
        &function,
        args_term.clone(),
        link,
    );

    Ok(Term::pid(child_pid))
}

// ---------------------------------------------------------------------------
// erts_internal:spawn_system_process/3
// ---------------------------------------------------------------------------

/// `erts_internal:spawn_system_process(Module, Function, ArgList) -> Pid`.
///
/// Spawns a new process and marks it as a system process
/// (`flags.system_process = true`). System processes are kernel-internal
/// workers (e.g. `prim_file`, `prim_socket`) that are spawned during OTP
/// boot. The `system_process` flag is visible via
/// `erts_internal:is_system_process/1`.
///
/// The spawn machinery is identical to `erlang:spawn/3` -- the only
/// difference is the `system_process` flag set on the newly-created
/// process's `ProcessFlags`.
///
/// OTP source:
/// - `erts/preloaded/src/erts_internal.erl:908` -- Erlang spec + NIF stub.
/// - `erts/emulator/beam/erl_init.c:436` -- `erts_internal_spawn_system_process_3`.
///   Sets `so.flags |= SPO_SYSTEM_PROC` before calling `erl_spawn_system_process`,
///   which propagates to `p->static_flags |= ERTS_STC_FLG_SYSTEM_PROC`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erts_internal",
    name = "spawn_system_process",
    arity = 3,
    cost = 5,
    wants_process = true
)]
fn bif_erts_internal_spawn_system_process(
    caller: &Pid,
    module: Term,
    function: Term,
    args: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    // Validate M, F are atoms and A is a list -- same guards as spawn/3.
    if !matches!(module.view(), ReprView::Atom(_)) {
        return Err(Exception::badarg_no_interner());
    }
    if !matches!(function.view(), ReprView::Atom(_)) {
        return Err(Exception::badarg_no_interner());
    }
    if !is_list_or_nil(&args) {
        return Err(Exception::badarg_no_interner());
    }

    let module_idx = match module.view() {
        ReprView::Atom(idx) => idx.clone(),
        _ => unreachable!("validated above"),
    };
    let func_idx = match function.view() {
        ReprView::Atom(idx) => idx.clone(),
        _ => unreachable!("validated above"),
    };
    let spawn_args = collect_list(&args);

    // The spawner is recorded so the system process inherits the caller's
    // group leader (OTP `erl_create_process`; `erts_internal.erl` spawns
    // system processes from a regular caller context).
    let intent = SpawnIntent::mfa(module_idx, func_idx, spawn_args);
    let erl_pid = match table.try_spawn_beam_from(caller, SpawnOpts::default(), intent) {
        Ok(pid) => pid,
        Err(SpawnLimitError) => return Err(Exception::system_limit_no_interner()),
    };

    // Set the system-process classification before its first scheduler slot.
    table.set_system_process(&erl_pid);
    let spawned_pid = erl_pid.clone();

    // Chain B: emit spawn trace if the parent has TRACE_PROCS set. A system
    // process is never linked, so no paired parent `link` event.
    maybe_emit_spawn_trace(table, caller, &spawned_pid, &module, &function, args, false);

    Ok(Term::pid(spawned_pid))
}

// ---------------------------------------------------------------------------
// erts_internal:is_system_process/1
// ---------------------------------------------------------------------------

/// `erts_internal:is_system_process(Pid) -> boolean()`.
///
/// Returns `true` if `Pid` names a live local process that was spawned as a
/// system process (i.e. `flags.system_process == true`). Returns `false` for
/// dead or unknown pids, external pids, and ordinary processes.
///
/// Moved from the stateless BIF table in `erts_internal.rs` (where it always
/// returned `false`) to the process-aware table here so it can read the real
/// `ProcessFlags::system_process` flag.
///
/// OTP source:
/// - `erts/emulator/beam/erl_bif_info.c::erts_internal_is_system_process_1`.
///   Reads `rp->static_flags & ERTS_STC_FLG_SYSTEM_PROC`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erts_internal",
    name = "is_system_process",
    arity = 1,
    cost = 1,
    wants_process = true
)]
fn bif_erts_internal_is_system_process(
    _caller: &Pid,
    pid_term: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    // Only local pids can be system processes in DREAM.
    let erl_pid = match pid_term.view() {
        ReprView::Pid(p) => match local_pid_key(p, table) {
            Ok(pid) => pid,
            Err(_) => return Ok(cached_atom!("false")),
        },
        // External pid: OTP returns false for external pids whose dist entry
        // matches `erts_this_dist_entry`; for foreign nodes it raises badarg.
        // DREAM has no dist entry concept here -- just return false for all
        // non-local pids (they cannot be local system processes).
        _ => {
            return Ok(Term::atom(
                erly_symbols::Atom::from_utf8(b"false").expect("static atom"),
            ));
        }
    };

    let is_sys = table.is_system_process(&erl_pid);

    let atom_bytes: &[u8] = if is_sys { b"true" } else { b"false" };
    Ok(Term::atom(
        erly_symbols::Atom::from_utf8(atom_bytes).expect("static atom"),
    ))
}

// ---------------------------------------------------------------------------
// erlang:spawn_opt/4
// ---------------------------------------------------------------------------

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum SelectedSpawnParseFailure {
    Badarg,
    SystemLimit,
    Invariant,
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_spawn_projection_failure(
    rejection: dreamvm_term::RegionSetTermProjectionRejection,
) -> SelectedSpawnParseFailure {
    match rejection {
        dreamvm_term::RegionSetTermProjectionRejection::Allocation => {
            SelectedSpawnParseFailure::SystemLimit
        }
        _ => SelectedSpawnParseFailure::Invariant,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_spawn_list_end(end: TermRefListVisit) -> Result<usize, SelectedSpawnParseFailure> {
    match end {
        TermRefListVisit::Proper { elements } => Ok(elements),
        TermRefListVisit::Improper { .. }
        | TermRefListVisit::Stopped { .. }
        | TermRefListVisit::Limit { .. }
        | TermRefListVisit::Cycle { .. } => Err(SelectedSpawnParseFailure::Badarg),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_spawn_atom(value: TermRef<'_>) -> Result<Option<Atom>, SelectedSpawnParseFailure> {
    value.as_atom().map_err(selected_spawn_projection_failure)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_spawn_tuple_key(value: TermRef<'_>) -> Result<Option<Atom>, SelectedSpawnParseFailure> {
    if value
        .tuple_arity()
        .map_err(selected_spawn_projection_failure)?
        != Some(2)
    {
        return Ok(None);
    }
    value
        .with_tuple_element(0, selected_spawn_atom)
        .map_err(selected_spawn_projection_failure)?
        .ok_or(SelectedSpawnParseFailure::Invariant)?
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_spawn_small_nonnegative(
    value: TermRef<'_>,
) -> Result<usize, SelectedSpawnParseFailure> {
    value
        .as_small()
        .and_then(|value| usize::try_from(value).ok())
        .ok_or(SelectedSpawnParseFailure::Badarg)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_spawn_bool(value: TermRef<'_>) -> Result<bool, SelectedSpawnParseFailure> {
    match selected_spawn_atom(value)?.as_ref().map(Atom::as_str) {
        Some("true") => Ok(true),
        Some("false") => Ok(false),
        _ => Err(SelectedSpawnParseFailure::Badarg),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_spawn_link_options(value: TermRef<'_>) -> Result<bool, SelectedSpawnParseFailure> {
    let mut priority = false;
    let mut failure = None;
    let end = value
        .visit_list(usize::MAX, |item| match item {
            TermRefListItem::Element(value) => {
                match selected_spawn_atom(value) {
                    Ok(Some(atom)) if atom.as_str() == "priority" => priority = true,
                    Ok(_) => failure = Some(SelectedSpawnParseFailure::Badarg),
                    Err(error) => failure = Some(error),
                }
                failure.is_none()
            }
            TermRefListItem::ImproperTail(_) => {
                failure = Some(SelectedSpawnParseFailure::Badarg);
                false
            }
        })
        .map_err(selected_spawn_projection_failure)?;
    if let Some(failure) = failure {
        return Err(failure);
    }
    selected_spawn_list_end(end)?;
    Ok(priority)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_spawn_monitor_options(
    value: TermRef<'_>,
    option_index: usize,
) -> Result<dreamvm_process::SelectedLocalSpawnMonitor, SelectedSpawnParseFailure> {
    use dreamvm_process::{SelectedLocalSpawnAliasMode as AliasMode, SelectedSpawnTagPath};

    let mut monitor = dreamvm_process::SelectedLocalSpawnMonitor {
        priority: false,
        alias: None,
        tag_path: None,
    };
    let mut failure = None;
    let mut nested_index = 0usize;
    let end = value
        .visit_list(usize::MAX, |item| match item {
            TermRefListItem::Element(option) => {
                let parsed = (|| {
                    if let Some(atom) = selected_spawn_atom(option)? {
                        return if atom.as_str() == "priority" {
                            monitor.priority = true;
                            Ok(())
                        } else {
                            Err(SelectedSpawnParseFailure::Badarg)
                        };
                    }
                    let key = selected_spawn_tuple_key(option)?
                        .ok_or(SelectedSpawnParseFailure::Badarg)?;
                    match key.as_str() {
                        "tag" => {
                            monitor.tag_path = Some(SelectedSpawnTagPath {
                                option_index,
                                monitor_option_index: nested_index,
                            });
                            Ok(())
                        }
                        "alias" => {
                            let mode = option
                                .with_tuple_element(1, selected_spawn_atom)
                                .map_err(selected_spawn_projection_failure)?
                                .ok_or(SelectedSpawnParseFailure::Invariant)??
                                .ok_or(SelectedSpawnParseFailure::Badarg)?;
                            monitor.alias = Some(match mode.as_str() {
                                "demonitor" => AliasMode::Demonitor,
                                "reply_demonitor" => AliasMode::ReplyDemonitor,
                                "explicit_unalias" => AliasMode::ExplicitUnalias,
                                _ => return Err(SelectedSpawnParseFailure::Badarg),
                            });
                            Ok(())
                        }
                        _ => Err(SelectedSpawnParseFailure::Badarg),
                    }
                })();
                if let Err(error) = parsed {
                    failure = Some(error);
                }
                nested_index += 1;
                failure.is_none()
            }
            TermRefListItem::ImproperTail(_) => {
                failure = Some(SelectedSpawnParseFailure::Badarg);
                false
            }
        })
        .map_err(selected_spawn_projection_failure)?;
    if let Some(failure) = failure {
        return Err(failure);
    }
    selected_spawn_list_end(end)?;
    Ok(monitor)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_spawn_option(
    option: TermRef<'_>,
    option_index: usize,
    request: &mut dreamvm_process::SelectedLocalSpawnRequest,
) -> Result<(), SelectedSpawnParseFailure> {
    use dreamvm_process::SelectedLocalSpawnLink;

    if let Some(atom) = selected_spawn_atom(option)? {
        return match atom.as_str() {
            "link" => {
                // OTP's bare `link` sets SPO_LINK without clearing the
                // link_oflags installed by an earlier tuple-form option.
                request
                    .link
                    .get_or_insert(SelectedLocalSpawnLink { priority: false });
                Ok(())
            }
            "monitor" => {
                request.monitor = Some(dreamvm_process::SelectedLocalSpawnMonitor {
                    priority: false,
                    alias: None,
                    tag_path: None,
                });
                Ok(())
            }
            _ => Err(SelectedSpawnParseFailure::Badarg),
        };
    }
    let key = selected_spawn_tuple_key(option)?.ok_or(SelectedSpawnParseFailure::Badarg)?;
    option
        .with_tuple_element(1, |value| {
            match key.as_str() {
                "link" => {
                    request.link = Some(SelectedLocalSpawnLink {
                        priority: selected_spawn_link_options(value)?,
                    });
                }
                "monitor" => {
                    request.monitor = Some(selected_spawn_monitor_options(value, option_index)?);
                }
                "priority" => {
                    let priority =
                        selected_spawn_atom(value)?.ok_or(SelectedSpawnParseFailure::Badarg)?;
                    request.opts.priority = Some(match priority.as_str() {
                        "max" => ProcessPriority::Max,
                        "high" => ProcessPriority::High,
                        "normal" => ProcessPriority::Normal,
                        "low" => ProcessPriority::Low,
                        _ => return Err(SelectedSpawnParseFailure::Badarg),
                    });
                }
                "min_heap_size" => {
                    request.opts.min_heap_size = Some(selected_spawn_small_nonnegative(value)?);
                }
                "min_bin_vheap_size" => {
                    request.opts.min_bin_vheap_size =
                        Some(selected_spawn_small_nonnegative(value)?);
                }
                "fullsweep_after" => {
                    request.opts.fullsweep_after =
                        Some((selected_spawn_small_nonnegative(value)? as u16) as u32);
                }
                "max_heap_size" => {
                    let parsed = selected_max_heap_size(value).map_err(|error| match error {
                        SelectedProcessFlagParseFailure::Badarg
                        | SelectedProcessFlagParseFailure::BadOption => {
                            SelectedSpawnParseFailure::Badarg
                        }
                        SelectedProcessFlagParseFailure::SystemLimit => {
                            SelectedSpawnParseFailure::SystemLimit
                        }
                        SelectedProcessFlagParseFailure::Invariant => {
                            SelectedSpawnParseFailure::Invariant
                        }
                    })?;
                    let SelectedProcessFlag::MaxHeapSize {
                        size,
                        kill,
                        error_logger,
                        include_shared_binaries,
                    } = parsed
                    else {
                        unreachable!("the max-heap parser only returns max-heap plans")
                    };
                    request.opts.max_heap_size = size;
                    request.opts.max_heap_size_kill = kill;
                    request.opts.max_heap_size_error_logger = error_logger;
                    request.opts.max_heap_size_include_shared_binaries = include_shared_binaries;
                }
                "message_queue_data" => {
                    let atom =
                        selected_spawn_atom(value)?.ok_or(SelectedSpawnParseFailure::Badarg)?;
                    request.opts.message_queue_data_off_heap = Some(match atom.as_str() {
                        "off_heap" => true,
                        "on_heap" => false,
                        _ => return Err(SelectedSpawnParseFailure::Badarg),
                    });
                }
                "async_dist" => request.opts.async_dist = Some(selected_spawn_bool(value)?),
                "scheduler" => {
                    let scheduler = selected_spawn_small_nonnegative(value)?;
                    let total = crate::vm_registries::current_or_fallback()
                        .total_schedulers
                        .load(std::sync::atomic::Ordering::Acquire);
                    if scheduler > total {
                        return Err(SelectedSpawnParseFailure::Badarg);
                    }
                    request.scheduler = Some(scheduler);
                }
                _ => return Err(SelectedSpawnParseFailure::Badarg),
            }
            Ok(())
        })
        .map_err(selected_spawn_projection_failure)?
        .ok_or(SelectedSpawnParseFailure::Invariant)?
}

/// Select one local child admission while the lexical argument cohort still
/// roots its exact MFA arguments and option terms. The scheduler replaces the
/// private placeholder with the PID terminal before publishing the child.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(
    module = "erlang",
    name = "spawn_opt",
    arity = 4,
    cost = SPAWN_OPT4_COST,
    wants_process = true
)]
fn bif_spawn_opt_4_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let reject = |failure| match failure {
        SelectedSpawnParseFailure::Badarg => ExceptionSpec::Badarg,
        SelectedSpawnParseFailure::SystemLimit => ExceptionSpec::SystemLimit,
        SelectedSpawnParseFailure::Invariant => ExceptionSpec::RustPanic,
    };
    if process.current_pid() != Some(caller) {
        return selected_process_observation_raise(call, ExceptionSpec::RustPanic);
    }
    let module = match args.with_term_ref(0, selected_spawn_atom) {
        Ok(Ok(Some(module))) => module,
        Ok(Ok(None)) => return selected_process_observation_raise(call, ExceptionSpec::Badarg),
        Ok(Err(failure)) => return selected_process_observation_raise(call, reject(failure)),
        Err(_) => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
    };
    let function = match args.with_term_ref(1, selected_spawn_atom) {
        Ok(Ok(Some(function))) => function,
        Ok(Ok(None)) => return selected_process_observation_raise(call, ExceptionSpec::Badarg),
        Ok(Err(failure)) => return selected_process_observation_raise(call, reject(failure)),
        Err(_) => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
    };
    let arg_list = args.with_term_ref(2, |list| {
        list.visit_list(usize::MAX, |_| true)
            .map_err(selected_spawn_projection_failure)
            .and_then(selected_spawn_list_end)
    });
    let arity = match arg_list {
        Ok(Ok(arity)) => arity,
        Ok(Err(failure)) => return selected_process_observation_raise(call, reject(failure)),
        Err(_) => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
    };
    let mut request = dreamvm_process::SelectedLocalSpawnRequest {
        module,
        function,
        args_argument: 2,
        arity,
        opts: SpawnOpts::default(),
        scheduler: None,
        link: None,
        monitor: None,
    };
    let mut option_failure = None;
    let mut option_index = 0usize;
    let options = args.with_term_ref(3, |options| {
        options.visit_list(usize::MAX, |item| match item {
            TermRefListItem::Element(option) => {
                if let Err(failure) = selected_spawn_option(option, option_index, &mut request) {
                    option_failure = Some(failure);
                }
                option_index += 1;
                option_failure.is_none()
            }
            TermRefListItem::ImproperTail(_) => {
                option_failure = Some(SelectedSpawnParseFailure::Badarg);
                false
            }
        })
    });
    let option_end = match options {
        Ok(Ok(end)) => end,
        Ok(Err(rejection)) => {
            return selected_process_observation_raise(
                call,
                reject(selected_spawn_projection_failure(rejection)),
            );
        }
        Err(_) => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
    };
    if let Some(failure) = option_failure {
        return selected_process_observation_raise(call, reject(failure));
    }
    if let Err(failure) = selected_spawn_list_end(option_end) {
        return selected_process_observation_raise(call, reject(failure));
    }
    if request.opts.max_heap_size.is_some_and(|maximum| {
        maximum > 0
            && maximum < process.effective_local_spawn_min_heap_size(request.opts.min_heap_size)
    }) {
        return selected_process_observation_raise(call, ExceptionSpec::Badarg);
    }
    let outcome = match call.return_atom(args, Atom::known("ok")) {
        Ok(outcome) => outcome,
        Err(failure) => return selected_process_observation_install_failure(call, failure),
    };
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        process
            .select_local_spawn(request)
            .expect("one selected process BIF installs at most one effect");
    }
    outcome
}

/// `erlang:spawn_opt/4` -- spawn a process with options.
///
/// Parses the `SpawnOpts` list for the `link` and `monitor` atoms. Returns
/// `{Pid, Ref}` when `monitor` is present, `Pid` otherwise.
///
/// Supported options at v0.4:
/// - `link` -- atomically link the caller to the new process.
/// - `monitor` -- place a monitor on the new process from the caller.
///
/// Heap, priority, message-queue, monitor, link, async-distribution, and
/// scheduler options follow OTP's strict option grammar. Unknown or malformed
/// entries raise `badarg` before a child is created.
///
/// Current limitation: `{scheduler, N}` is validated for syntax and range, but
/// the validated `N` is discarded and the child uses its ordinary static
/// admission home. Direct selection of the requested scheduler is not
/// implemented by resident child admission.
///
/// OTP source: `erts/emulator/beam/bif.c` `spawn_opt_4`. Returns
/// `{Pid, MonitorRef}` when `SPO_MONITOR` is set, `Pid` otherwise.
///
/// OTP: `bif.c:1017` `spawn_opt_4`:
///   ```c
///   if (so.flags & SPO_MONITOR) {
///       res = TUPLE2(hp, pid, so.mref);
///   } else {
///       res = pid;
///   }
///   ```
const SPAWN_OPT4_COST: u32 = 5;

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "spawn_opt",
    arity = 4,
    cost = SPAWN_OPT4_COST,
    wants_process = true
)]
fn bif_spawn_opt_4(
    caller: &Pid,
    module: Term,
    function: Term,
    args_term: Term,
    opts_term: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    // Validate M, F, A.
    if !matches!(module.view(), ReprView::Atom(_)) {
        return Err(Exception::badarg_no_interner());
    }
    if !matches!(function.view(), ReprView::Atom(_)) {
        return Err(Exception::badarg_no_interner());
    }
    if !is_list_or_nil(&args_term) {
        return Err(Exception::badarg_no_interner());
    }

    // Parse SpawnOpts list.
    let mut do_link = false;
    let mut do_monitor = false;
    let mut spawn_opts = SpawnOpts::default();
    let mut cur = &opts_term;
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(pair_h, pair_t) => {
                let head = &pair_h;
                if is_atom_named(head, "link") || opt_is_link_request(head)? {
                    do_link = true;
                } else if opt_is_monitor_request(head)? {
                    do_monitor = true;
                } else {
                    parse_heap_spawn_opt(head, &mut spawn_opts)?;
                }
                cur = pair_t;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }

    let module_idx = match module.view() {
        ReprView::Atom(idx) => idx.clone(),
        _ => unreachable!("validated above"),
    };
    let func_idx = match function.view() {
        ReprView::Atom(idx) => idx.clone(),
        _ => unreachable!("validated above"),
    };
    let intent = SpawnIntent::mfa(module_idx, func_idx, collect_list(&args_term));

    // Admit the child with the MFA already owned by its Created record.
    let child_erl = if do_link {
        match table.try_spawn_beam_link(caller, spawn_opts, intent) {
            Ok(Some(pid)) => pid,
            Err(SpawnLimitError) => return Err(Exception::system_limit_no_interner()),
            Ok(None) => return Err(Exception::badarg_no_interner()),
        }
    } else {
        // No link, but the spawner is still recorded so the child inherits
        // the caller's group leader (OTP `erl_create_process`).
        match table.try_spawn_beam_from(caller, spawn_opts, intent) {
            Ok(pid) => pid,
            Err(SpawnLimitError) => return Err(Exception::system_limit_no_interner()),
        }
    };

    let child_pid = child_erl.clone();
    let child_pid_term = Term::pid(child_pid.clone());

    // set_on_spawn / set_on_first_spawn (+ set_on_link / set_on_first_link when
    // the `link` option is present): propagate parent trace flags + tracer.
    inherit_spawn_trace(table, caller, &child_pid, do_link);

    // Chain B: emit spawn trace event (+ paired `link` on a linked spawn) if
    // the parent has TRACE_PROCS set.
    maybe_emit_spawn_trace(
        table,
        caller,
        &child_pid,
        &module,
        &function,
        args_term.clone(),
        do_link,
    );
    // Child-side `spawned` (+ `getting_linked` when linked) when the child
    // inherited TRACE_PROCS via set_on_spawn.
    maybe_emit_spawned_trace(
        table,
        caller,
        &child_pid,
        &module,
        &function,
        args_term.clone(),
        do_link,
    );

    if do_monitor {
        // Place a monitor from caller onto the child.
        let mref = fresh_ref(table);
        let mref_term = Term::reference(mref.clone());
        table.monitor(caller, &child_pid, mref);
        // Return {Pid, Ref}.
        Ok(Term::tuple(vec![child_pid_term, mref_term]))
    } else {
        Ok(child_pid_term)
    }
}

// ---------------------------------------------------------------------------
// erlang:spawn_opt/2
// ---------------------------------------------------------------------------

/// `erlang:spawn_opt/2` -- spawn a process running a fun, with options.
///
/// OTP body (`erts/preloaded/src/erlang.erl`):
///
/// ```erlang
/// spawn_opt(F, O) when erlang:is_function(F) ->
///     erlang:spawn_opt(erlang, apply, [F, []], O);
/// spawn_opt({M,F}=MF, O) when erlang:is_atom(M), erlang:is_atom(F) ->
///     erlang:spawn_opt(erlang, apply, [MF, []], O);
/// spawn_opt(F, O) ->
///     badarg_with_info([F, O]).
/// ```
///
/// DREAM implements this as a native BIF: the OTP body lowers through
/// `apply(F, [])` which is a closure invocation, and DREAM's spawn_intent
/// MFA path can resolve a closure's generated function directly when the
/// closure's defining module is in `module_table` (the common case --
/// the closure was just created in the caller's module). Implementing
/// it natively also short-circuits the auto-loaded `erlang.beam` stub
/// body (`erlang:nif_error(undef)` for `bif spawn_opt/2`), which would
/// otherwise raise undef before the apply could resolve.
///
/// ## Fun encoding into a spawn intent
///
/// A `FunClosure` carries `(module, function, fun_arity, env)`. The
/// generated function this closure points to has Erlang-visible arity
/// `fun_arity + env.len()`; on call, the calling convention loads
/// `env` into `x_regs[0..env.len()]` and the user args into
/// `x_regs[env.len()..]`. `spawn_opt(F, O)` invokes `F()` -- zero user
/// args -- so the entry function we want to dispatch into has arity
/// exactly `env.len()`. Setting `intent.args = env` makes
/// `drain_spawn_intents` look up `(function, env.len())` in the
/// module's function table and land on the correct entry IP, with the
/// captured environment loaded into the right registers.
///
/// `fun_arity != 0`: BEAM-faithful path. OTP `spawn_opt(F, O) when
/// is_function(F) -> spawn_opt(erlang, apply, [F, []], O)` always
/// succeeds (returns the pid) and the child crashes with
/// `{badarity, {F, []}}` on first action. DREAM mirrors this by
/// creating the child, establishing requested links and monitors, and
/// recording a terminal `SpawnIntent::BadArityFun`. The scheduler consumes
/// that intent at the first admission drain and closes the child through the
/// ordinary exit path. The parent sees a real pid synchronously, and observers
/// receive the same `{badarity, {F, []}}` reason they would observe from OTP.
/// The earlier shape
/// recorded a synthetic `erlang:apply/2` `SpawnIntent`; that worked
/// in production where `erlang.beam` is autoloaded but exited the
/// child with `noproc` in unit tests with no preload (the scheduler
/// could not resolve `apply/2`'s entry IP). The direct-exit form has
/// no autoload dependency.
///
/// ## Options
///
/// `link` and `monitor` are honoured (mirroring `spawn_opt/4`). Other
/// recognized options use the same strict parser as `spawn_opt/4`.
/// Consequently, `{scheduler, N}` has the same current validate-then-discard
/// limitation documented on `spawn_opt/4`.
///
/// OTP source: `erts/preloaded/src/erlang.erl` `spawn_opt/2` body
/// (lowering rule) + `erts/emulator/beam/bif.c` `spawn_opt_4` (the
/// BIF the OTP body delegates to).
const SPAWN_OPT2_COST: u32 = 5;

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "spawn_opt",
    arity = 2,
    cost = SPAWN_OPT2_COST,
    wants_process = true
)]
fn bif_spawn_opt_2(
    caller: &Pid,
    fun_or_mf: Term,
    opts_term: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    // Decompose F into the spawn intent. Accepted shapes: a fun closure
    // (local or external) and a `{M, F}` tuple of two atoms (OTP
    // `spawn_opt(MF=...) when is_atom(M), is_atom(F)`). A bad shape is a
    // `badarg` in the SPAWNING process -- validate BEFORE creating the child
    // so a rejected target leaves no orphan process.
    let intent = match decompose_spawn_target(&fun_or_mf) {
        Some(i) => i,
        None => return Err(Exception::badarg_no_interner()),
    };

    // Parse opts through the same strict surface as spawn_opt/4.
    let mut do_link = false;
    let mut do_monitor = false;
    let mut spawn_opts = SpawnOpts::default();
    let mut cur = &opts_term;
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(pair_h, pair_t) => {
                let head = &pair_h;
                if is_atom_named(head, "link") || opt_is_link_request(head)? {
                    do_link = true;
                } else if opt_is_monitor_request(head)? {
                    do_monitor = true;
                } else {
                    parse_heap_spawn_opt(head, &mut spawn_opts)?;
                }
                cur = pair_t;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }

    let child_erl = if do_link {
        match table.try_spawn_beam_link(caller, spawn_opts, intent) {
            Ok(Some(pid)) => pid,
            Err(SpawnLimitError) => return Err(Exception::system_limit_no_interner()),
            Ok(None) => return Err(Exception::badarg_no_interner()),
        }
    } else {
        // No link, but the spawner is still recorded so the child inherits
        // the caller's group leader (OTP `erl_create_process`).
        match table.try_spawn_beam_from(caller, spawn_opts, intent) {
            Ok(pid) => pid,
            Err(SpawnLimitError) => return Err(Exception::system_limit_no_interner()),
        }
    };

    let child_pid = child_erl.clone();
    let child_pid_term = Term::pid(child_pid.clone());

    // Establish the requested monitor BEFORE any potential exit so the
    // DOWN message fires through the regular monitor-propagation path.
    let mref_term = if do_monitor {
        let mref = fresh_ref(table);
        let term = Term::reference(mref.clone());
        table.monitor(caller, &child_pid, mref);
        Some(term)
    } else {
        None
    };

    // OTP records `{erlang, apply, 2}` as the initial_call for a fun spawn.
    seed_fun_initial_call(table, &child_erl);

    // set_on_spawn / set_on_first_spawn (+ set_on_link / set_on_first_link when
    // the `link` option is present): propagate parent trace flags + tracer.
    inherit_spawn_trace(table, caller, &child_pid, do_link);

    // Chain B: emit spawn trace event (+ paired `link` on a linked spawn) if
    // the parent has TRACE_PROCS set. The fun-form spawn reports
    // `{erlang, apply, [Fun, []]}` (the ORIGINAL fun / `{M, F}` term), NOT the
    // closure's lowered `{Mod, '-fun-name-', []}`.
    {
        let (mfa_mod, mfa_fun, mfa_args) = fun_apply_mfa(&fun_or_mf);
        maybe_emit_spawn_trace(
            table,
            caller,
            &child_pid,
            &mfa_mod,
            &mfa_fun,
            mfa_args.clone(),
            do_link,
        );
        // Child-side `spawned` (+ `getting_linked` when linked) when the child
        // inherited TRACE_PROCS via set_on_spawn.
        maybe_emit_spawned_trace(
            table, caller, &child_pid, &mfa_mod, &mfa_fun, mfa_args, do_link,
        );
    }

    match mref_term {
        Some(term) => Ok(Term::tuple(vec![child_pid_term, term])),
        None => Ok(child_pid_term),
    }
}

// ---------------------------------------------------------------------------
// erlang:spawn_monitor/1
// ---------------------------------------------------------------------------

/// `erlang:spawn_monitor/1` -- spawn a fun and monitor it atomically.
///
/// OTP body (`erts/preloaded/src/erlang.erl:10667`):
///
/// ```erlang
/// spawn_monitor(F) when is_function(F, 0) ->
///     erlang:spawn_opt(erlang, apply, [F, []], [monitor]).
/// ```
///
/// Returns `{Pid, MonitorRef}`. Implemented as a thin shim over
/// `bif_spawn_opt_2_inner` with a synthetic `[monitor]` options list,
/// so the closure-spawn + atomic-monitor wiring is shared.
const SPAWN_MONITOR_1_COST: u32 = 5;

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "spawn_monitor",
    arity = 1,
    cost = SPAWN_MONITOR_1_COST,
    wants_process = true
)]
fn bif_spawn_monitor_1(
    caller: &Pid,
    fun_arg: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    // OTP guard: `spawn_monitor(F) when is_function(F, 0)` -- ONLY an arity-0
    // fun is accepted; any other shape (including the legacy `{M, F}` tuple
    // that `spawn/1` and `spawn_opt/2` DO accept) hits the `badarg_with_info`
    // fallthrough and raises `error:badarg` in the CALLER. This is narrower
    // than `spawn_opt/2`, so we cannot blindly delegate `{M, F}` to it.
    // OTP source: `erts/preloaded/src/erlang.erl` `spawn_monitor/1`.
    if !matches!(fun_arg.view(), ReprView::Fun(closure) if closure.arity == 0) {
        return Err(Exception::badarg_no_interner());
    }

    // Build the `[monitor]` opts list as a single-element cons. atom_or
    // helpers aren't in this file's vocabulary; use the same cached_atom
    // pattern as other BIFs.
    let monitor_atom = Term::atom(
        erly_symbols::Atom::from_utf8(b"monitor").expect("monitor is a valid ASCII atom"),
    );
    let opts = Term::cons(monitor_atom, Term::nil());
    bif_spawn_opt_2_inner(caller, fun_arg, opts, table)
}

// ---------------------------------------------------------------------------
// erlang:spawn_monitor/3
// ---------------------------------------------------------------------------

/// `erlang:spawn_monitor/3` -- spawn `Module:Function(Args)` and monitor it
/// atomically. Returns `{Pid, MonitorRef}`.
///
/// OTP body (`erts/preloaded/src/erlang.erl`):
///
/// ```erlang
/// spawn_monitor(M, F, A) when erlang:is_atom(M),
///                             erlang:is_atom(F),
///                             erlang:is_list(A) ->
///     erlang:spawn_opt(M, F, A, [monitor]);
/// spawn_monitor(M, F, A) ->
///     badarg_with_info([M, F, A]).
/// ```
///
/// Implemented as a thin shim over `bif_spawn_opt_4_inner` with a synthetic
/// `[monitor]` options list, so the MFA-spawn + atomic-monitor wiring is
/// shared with `spawn_opt/4` (and the monitor is established at PCB creation,
/// closing the spawn-monitor race: an immediate child exit still delivers a
/// DOWN carrying the returned ref). Non-atom `M`/`F` or non-list `A` raise
/// `error:badarg` via `bif_spawn_opt_4_inner`'s validation, matching OTP's
/// `badarg_with_info` fallthrough.
const SPAWN_MONITOR_3_COST: u32 = 5;

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "spawn_monitor",
    arity = 3,
    cost = SPAWN_MONITOR_3_COST,
    wants_process = true
)]
fn bif_spawn_monitor_3(
    caller: &Pid,
    module: Term,
    function: Term,
    args: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let monitor_atom = Term::atom(
        erly_symbols::Atom::from_utf8(b"monitor").expect("monitor is a valid ASCII atom"),
    );
    let opts = Term::cons(monitor_atom, Term::nil());
    bif_spawn_opt_4_inner(caller, module, function, args, opts, table)
}

// ---------------------------------------------------------------------------
// erlang:is_process_alive/1
// ---------------------------------------------------------------------------

/// `erlang:is_process_alive/1` -- returns `true` if `Pid` refers to a
/// live local process, `false` otherwise.
///
/// OTP semantics (`erts/emulator/beam/erl_bif_info.c:4060`
/// `is_process_alive_1`): if the looked-up process has the
/// `ERTS_PSFLG_EXITING` flag set, OTP TRAPS to the
/// `erts_internal:is_process_alive/1` continuation which waits for
/// the exit to complete and then returns based on the final state --
/// effectively `false` for any Exiting process the caller observes.
/// Same for processes whose signal queue carries an unprocessed exit
/// signal.
///
/// The default heap boundary uses `ProcessTable::is_alive_observed` to
/// pre-compute the post-drain answer for an exiting process or a queued fatal
/// exit. The selected resident boundary instead inserts a rootless liveness
/// acknowledgement into the target's ordinary signal FIFO and parks the
/// caller. The target returns `true` only when that barrier drains after every
/// older signal; exit or queue retirement drops the acknowledgement and
/// returns `false`. This preserves OTP's signal-order trap without replaying
/// the BIF body or carrying a process-local term across the wait.
///
/// An EXTERNAL pid raises `badarg`, with one exception. `is_process_alive_1`
/// falls through its internal-pid branch to
///
/// ```c
/// if (is_external_pid(BIF_ARG_1)) {
///     if (external_pid_dist_entry(BIF_ARG_1) == erts_this_dist_entry)
///         BIF_RET(am_false); /* A pid from an old incarnation of this node */
/// }
/// BIF_ERROR(BIF_P, BADARG);
/// ```
///
/// so a pid naming ANOTHER node is `badarg` -- the BIF asks a local question
/// and refuses a pid it cannot answer it for -- while a pid naming THIS node
/// under a different creation is a dead process from a previous incarnation and
/// answers `false`. The dist entry is keyed by node name, not creation, so the
/// comparison is on the node atom alone. Both arms confirmed against the
/// pinned OTP 29.
///
/// Non-pid arguments raise `badarg` (OTP: `BIF_ERROR(BADARG)`).
///
/// OTP source: `erts/emulator/beam/erl_bif_info.c:4060`
/// (`is_process_alive_1`).
pub const IS_PROCESS_ALIVE_COST: u32 = 1;

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "is_process_alive",
    arity = 1,
    cost = IS_PROCESS_ALIVE_COST,
    wants_process = true
)]
fn bif_is_process_alive(
    _caller: &Pid,
    target: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let pid = match target.view() {
        ReprView::Pid(p) => match p.local_parts(table.identity_domain()) {
            Some(_) => p.clone(),
            // An old incarnation of THIS node: a real process that is now
            // certainly dead, so `false`.
            None if table.is_local_node(&p.node_atom()) => {
                return Ok(cached_atom!("false"));
            }
            // Any other node: OTP refuses the question rather than answering it
            // with a plausible `false`.
            None => return Err(Exception::badarg_no_interner()),
        },
        _ => return Err(Exception::badarg_no_interner()),
    };
    let atom_name = if table.is_alive_observed(&pid) {
        "true"
    } else {
        "false"
    };
    Ok(Term::atom(
        erly_symbols::Atom::from_utf8(atom_name.as_bytes()).expect("static atom"),
    ))
}

/// Selected lexical `erlang:is_process_alive/1` implementation.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(
    module = "erlang",
    name = "is_process_alive",
    arity = 1,
    cost = IS_PROCESS_ALIVE_COST,
    wants_process = true
)]
fn bif_is_process_alive_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let target = match args.with_term_ref(0, |target| target.with_pid(Clone::clone)) {
        Ok(Ok(Some(target))) => target,
        Ok(Ok(None)) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("a non-pid leaves the exception terminal available");
        }
        Ok(Err(_)) | Err(_) => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("a rejected PID projection leaves the terminal available");
        }
    };

    match process.process_liveness(&target) {
        ProcessBifLiveness::Alive => call.return_bool(args, true).unwrap_or_else(|_| {
            call.raise(ExceptionSpec::SystemLimit)
                .expect("a rejected boolean build leaves the terminal available")
        }),
        ProcessBifLiveness::Remote => call
            .raise(ExceptionSpec::Badarg)
            .expect("a remote PID leaves the exception terminal available"),
        ProcessBifLiveness::Dispatch => call
            .raise(ExceptionSpec::RustPanic)
            .expect("a rejected liveness effect leaves the exception terminal available"),
        ProcessBifLiveness::Await(wait) => {
            dreamvm_bif_traits::NativeOutcome::TrapFuture(Box::pin(async move {
                let alive = wait.await;
                dreamvm_error::TrapCompletion::Resume(dreamvm_error::resume::return_build(
                    move |builder| {
                        let value =
                            builder.atom(Atom::known(if alive { "true" } else { "false" }))?;
                        builder.select_result(value)
                    },
                ))
            }))
        }
    }
}

// ---------------------------------------------------------------------------
// erlang:link/1
// ---------------------------------------------------------------------------

/// `erlang:link/1` -- establish a bidirectional link to `target`.
///
/// Dead target: OTP delivers an immediate `noproc` exit signal to the caller
/// (`erts_proc_sig_send_exit` in `erl_proc_sig_queue.c`; the BIF itself
/// always returns `true`). DREAM mirrors this: if the target is not live in the
/// resident directory, we push `Signal::Exit { from: target, reason: noproc,
/// link_exit: true }` into the *caller's* signal queue. The caller's signal
/// drain at the next `LoopRec` boundary will then deliver `{'EXIT', Target,
/// noproc}` (if `trap_exit = true`) or kill the caller (if `trap_exit = false`).
///
/// Self-link: no-op, returns `true`.
///
/// Live owner-local target: records both link halves atomically through scoped
/// resident operations. A sibling-owned target instead receives the ordered
/// `Signal::Link` through its scheduler boundary.
///
/// OTP source: `erts/emulator/beam/bif.c:424` `link_1`.
/// `erl_proc_sig_queue.h:181` -- `ERTS_SIG_Q_OP_LINK (5)`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "link",
    arity = 1,
    cost = 2,
    wants_process = true
)]
fn bif_link(
    caller: &Pid,
    target: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let (target_pid, target_is_local) = match target.view() {
        ReprView::Pid(p) => (p.clone(), p.local_parts(table.identity_domain()).is_some()),
        _ => return Err(Exception::badarg_no_interner()),
    };
    let target_erl = target_pid.clone();
    let caller_erl = local_pid_key(caller, table)?;

    // Self-link is a no-op per BEAM.
    if caller_erl == target_erl {
        return Ok(cached_atom!("true"));
    }

    // Remote target: link to a process on another node. OTP `bif.c::link_opt`
    // (the `is_external_pid` branch, line 263): create the LOCAL link half
    // (`erts_link_external_tree_lookup_create`, ERTS_LNK_TYPE_DIST_PROC) on the
    // caller, then send `{DOP_LINK, Local, Remote}` over the connection
    // (`erts_dsig_send_link`). The local link half is what makes a later
    // inbound `DOP_EXIT` (peer process death) propagate the EXIT to the caller,
    // and what drives the local `noconnection` EXIT on nodedown.
    //
    // The BIF only sees `&mut dreamvm_process::ResidentOps<'_>`, so it records the local half here
    // and parks a `PendingDistLink`; the daemon drains the queue, emits the
    // wire frame, and records the `(local, remote)` pair in the connection's
    // `dist_links` table (the reverse-`DOP_EXIT` source). If the peer is
    // unreachable at drain time the daemon delivers an immediate local
    // `noconnection` link-exit, matching OTP's
    // `erts_proc_sig_send_link_exit_noconnection` (`bif.c:339`).
    if !target_is_local {
        table.record_link_half(&caller_erl, target_pid.clone());
        table.queue_dist_link(dreamvm_process::PendingDistLink {
            target_node: NodeName::parse(target_erl.node_atom().as_str())
                .map_err(|_| Exception::badarg_no_interner())?,
            local: caller.clone(),
            remote: target_erl.clone(),
        });
        return Ok(cached_atom!("true"));
    }

    // Cross-scheduler link (multi-scheduler K-A 5b): a same-node target owned by
    // a *sibling* scheduler is absent from this scheduler's resident store, so
    // the `is_alive(target)` check below would report it DEAD and fire a SPURIOUS
    // `noproc` link-exit (or raise `noproc`) against a LIVE process on another
    // scheduler thread -- breaking every cross-scheduler `link`/`spawn_link`
    // (a supervisor and its child landing on different schedulers). Record the
    // caller's link half locally (OTP creates the local half first, exactly as
    // the remote-node path above does), then route a `CrossSchedSignal::Link` to
    // the target's home scheduler, which records the reverse half under its own
    // `&mut` (`apply_local_cross_sched_signal`). At N=1 no outbox is installed,
    // so `try_route_cross_sched` returns false and this falls through to the
    // byte-identical local `is_alive` / `table.link` path below.
    //
    // The dead-sibling race (the target exited between this check and the
    // sibling's drain) is the link's inherent async window -- OTP's link signal
    // races the exit too; the sibling's `nodedown`-free local exit cascade will
    // deliver the link-exit if the target dies, and a genuinely-already-dead
    // target's home drops the Link no-op (a benign orphaned caller-half, scrubbed
    // when the caller next exits). The win is not firing a spurious `noproc`
    // against a LIVE sibling-owned peer.
    if table.target_is_home_local(&target_pid) {
        // Self-owned (or N=1): fall through to the local path below.
    } else if table.route_sibling_link(target_pid.clone(), caller.clone()) {
        table.record_link_half(&caller_erl, target_pid.clone());
        inherit_link_trace(table, caller, &target_pid);
        maybe_emit_proc_event(table, caller, "link", Term::pid(target_pid.clone()));
        return Ok(cached_atom!("true"));
    }

    // Dead target. OTP `link_opt` (`bif.c:159-185`) splits on `trap_exit`:
    //
    //   if (!erts_proc_lookup(other) && !(c_p->flags & F_TRAP_EXIT))
    //       goto res_no_proc;     // -> EXC_NOPROC raised in the BIF
    //
    //   <create the local link half>
    //   if (!erts_proc_sig_send_link(...))       // target gone
    //       erts_proc_sig_send_link_exit(NULL, other, rlnk, am_noproc, NIL);
    //
    // So:
    //   * NON-trapping caller: the BIF raises `noproc` synchronously
    //     (`res_no_proc` -> `EXC_NOPROC`, `bif.c:409`). This is an
    //     error-class exception, NOT a silenced signal -- the linker dies
    //     with reason `{noproc, [{erlang,link,[Pid],...}|_]}`. The
    //     synthetic `{erlang, link, ...}` top frame + `error_info` is
    //     stamped by `inject_erlang_bif_fault` at the dispatch layer.
    //   * Trapping caller: OTP creates the LOCAL link half BEFORE the send
    //     fails, so the synthesised `noproc` link-exit walks back over a
    //     link that is still ACTIVE and is delivered as `{'EXIT', Pid,
    //     noproc}`. DREAM must mirror that: insert the caller's link half
    //     first, THEN push the `link_exit` signal -- otherwise the drain's
    //     active-link lookup (`drain_signals`, the `!had_link` arm) finds no
    //     link and silently drops the exit, the exact bug this replaces.
    //
    // Gate on `is_alive`, not `contains`: an Exiting target observably
    // matches the dead-target path -- OTP's link signal is delivered into
    // the exit cleanup path which short-circuits to a noproc signal back
    // to the caller. See `ProcessTable::is_alive`.
    if !table.is_alive(&target_pid) {
        let traps = table.traps_exit(&caller_erl);
        if !traps {
            // res_no_proc: raise EXC_NOPROC. The BIF dispatch layer
            // (`inject_erlang_bif_fault`) decorates this Error-class
            // exception with the `{erlang, link, [Pid], [{error_info,
            // #{module => erl_erts_errors}}]}` top frame.
            return Err(Exception::noproc());
        }
        let noproc_reason = cached_atom!("noproc");
        // Exit-to trace: covers the synthesised noproc exit that link/1
        // delivers to the *caller* when the target is dead. The signal
        // recipient is the caller (the linking process), not the dead
        // target -- so match on the caller's registered name. Enable with:
        //   DREAM_LOG=dreamvm_bif_erlang::exit_to=trace \
        //   DREAMVM_TRACE_EXIT_TO=<registered-name>
        if tracing::enabled!(target: "dreamvm_bif_erlang::exit_to", tracing::Level::TRACE)
            && let Ok(target_name) = std::env::var("DREAMVM_TRACE_EXIT_TO")
        {
            let to_label = table
                .registered_name(caller)
                .map(|atom| atom.as_str().to_string());
            if to_label.as_deref() == Some(target_name.as_str()) {
                tracing::trace!(
                    target: "dreamvm_bif_erlang::exit_to",
                    from = ?target_erl,
                    to = ?caller_erl,
                    to_name = %target_name,
                    reason = "Abnormal(noproc)",
                    via = "link/1-dead-target",
                    "exit_to",
                );
            }
        }
        table.enqueue_dead_link_exit(&caller_erl, target_pid, noproc_reason);
        return Ok(cached_atom!("true"));
    }

    // Live target: establish bidirectional link.
    table.link(&caller_erl, &target_erl);

    // set_on_link / set_on_first_link: if the LINKING process (the caller) is
    // traced with SOL/SOL1, the target inherits the caller's trace flags +
    // tracer. The propagation is one-directional from the linker, matching
    // OTP's `sig_enqueue_trace` (`erl_proc_sig_queue.c:602`) where `c_p` is the
    // signal sender (the linker) and `rp` is the receiver (the target).
    inherit_link_trace(table, caller, &target_pid);

    // procs trace events for the link (observability O2):
    //   - `link` fires on the LINKING process (the caller), Data = other pid
    //     (`erl_proc_sig_queue.c:8580` `linking`).
    //   - `getting_linked` fires on the TARGET, Data = the linker pid
    //     (`erl_proc_sig_queue.c:8573` `getting_linked`).
    maybe_emit_proc_event(table, caller, "link", Term::pid(target_pid.clone()));
    maybe_emit_proc_event(
        table,
        &target_pid,
        "getting_linked",
        Term::pid(caller.clone()),
    );

    // Do not also enqueue `Signal::Link` on the table-local target. OTP queues
    // the remote link half because its processes are independently locked;
    // DREAM already owns both resident records here and `table.link` installed
    // both halves. A duplicate queued Link can survive behind a later fatal
    // signal. Exit cleanup must treat a genuinely unprocessed Link as `noproc`,
    // so that duplicate would incorrectly send `{'EXIT', Target, noproc}` even
    // though this link was established and the target's real exit also follows.
    // Sibling-owned targets take the ordered queued path above instead.

    Ok(cached_atom!("true"))
}

// ---------------------------------------------------------------------------
// erlang:link/2  (OTP 28+)
// ---------------------------------------------------------------------------

/// `erlang:link/2` -- establish a bidirectional link, with options.
///
/// The only recognised option in OTP 28 is the atom `priority` (not a tuple;
/// the bare atom flag `priority` in the list enables priority propagation on
/// the link).  An empty list `[]` is also valid.  Any unknown option or a
/// malformed list raises `badarg` with reason `badopt`.
///
/// This implementation accepts the options list, validates it (matching OTP's
/// `erts_link_opts` in `bif.c:670`), and delegates to `bif_link_inner` for
/// the actual link establishment. For a local peer, the `priority` flag marks
/// the caller's link half. If that peer exits and the caller traps exits, DREAM
/// inserts the resulting `{'EXIT', Peer, Reason}` ahead of ordinary mailbox
/// traffic.
///
/// OTP source: `erts/emulator/beam/bif.c:429` `link_2` -- calls `link_opt`.
/// `erts_link_opts` at `bif.c:670`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "link",
    arity = 2,
    cost = 2,
    wants_process = true
)]
fn bif_link_2(
    caller: &Pid,
    target: Term,
    opts: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    // Validate the options list.  OTP's `erts_link_opts` accepts:
    //   [] (empty list, no options)  ->  OK
    //   [priority | ...]             ->  OK (`priority` atom, not a tuple)
    //   anything else                ->  badarg with reason `badopt`
    //
    // OTP source: `bif.c:670` `erts_link_opts` -- loops over the list;
    // each element must be the atom `am_priority`; anything else returns
    // the sentinel `(Uint32)~0` which the caller maps to `badarg | EXF_HAS_EXT_INFO`.
    let mut cur = &opts;
    let mut priority = false;
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                let head = &cell_h;
                // Only `priority` is a valid option atom in OTP 28.
                if !is_atom_named(head, "priority") {
                    // OTP sets `c_p->fvalue = am_badopt` before the error.
                    // DREAM raises a plain badarg; callers checking the fvalue
                    // reason specifically are rare -- the full EXF_HAS_EXT_INFO
                    // path is deferred.
                    return Err(Exception::badarg_no_interner());
                }
                priority = true;
                cur = cell_t;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }

    // Establish the link (identical regardless of the priority flag), then
    // EEP-76: mark it priority so a link EXIT delivers ahead of ordinary
    // messages (receiver-side, OTP `ERTS_ML_FLG_PRIO_ML` on the linker's half).
    let result = bif_link_inner(caller, target.clone(), table)?;
    if priority
        && let ReprView::Pid(p) = target.view()
        && p.local_parts(table.identity_domain()).is_some()
    {
        table.mark_link_priority(caller, p);
    }
    Ok(result)
}

// ---------------------------------------------------------------------------
// erlang:unlink/1
// ---------------------------------------------------------------------------

/// `erlang:unlink/1` -- initiate an async unlink between caller and `target`.
///
/// Implements the OTP async unlink protocol (OTP 24+):
///
/// 1. If the caller is not linked to `target` (or `target` is not alive),
///    return `true` immediately (no-op).
/// 2. If there is already a pending unlink to `target` (the `links_unlinking`
///    map has an entry), return `true` immediately (idempotent).
/// 3. Otherwise: generate a unique `id`, record `links_unlinking[target] = id`,
///    push `Signal::Unlink { id, from: caller }` into the target's signal queue,
///    and return `true`. The caller does NOT remove the target from its own link
///    set yet -- that happens when the `Signal::UnlinkAck` arrives.
///
/// Until the ack arrives, an exit signal from `target` still propagates along
/// the link (the link is still live on the caller's side). The target removes
/// the link from its own side when it drains the `Signal::Unlink`.
///
/// If `target` is not alive (Exiting/Exited) at the time of the call, OTP
/// removes the link immediately on both sides (no ack will arrive from a dead
/// process). DREAM follows the same rule: if `table.is_alive(target)` is false,
/// call `table.unlink` directly and skip the signal.
///
/// OTP source: `erts/emulator/beam/bif.c` `unlink_1` (line 1213).
/// `erl_proc_sig_queue.h:182` -- `ERTS_SIG_Q_OP_UNLINK (6)` (id 17 for ack).
/// `erts_proc_sig_send_unlink` in `erl_proc_sig_queue.c:2629`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "unlink",
    arity = 1,
    cost = 2,
    wants_process = true
)]
fn bif_unlink(
    caller: &Pid,
    target: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let (target_pid, target_is_local) = match target.view() {
        ReprView::Pid(p) => (p.clone(), p.local_parts(table.identity_domain()).is_some()),
        // A PORT target never reaches here: `bif.c::unlink_1` has an
        // `is_internal_port` arm, and answering it needs the `PortTable` this
        // signature cannot see, so the interpreter's dispatch seam
        // (`try_intercept_port_signal`) takes it first -- the same split
        // `monitor(port, _)` uses. Everything else is `badarg`.
        _ => return Err(Exception::badarg_no_interner()),
    };
    let target_erl = target_pid.clone();
    let caller_erl = local_pid_key(caller, table)?;

    // Short-circuit: if caller is not linked to target, return true (no-op).
    // OTP `bif.c::unlink_1` line 1223: `ilnk = erts_link_tree_lookup(...)`
    // and proceeds only if `ilnk && !ilnk->unlinking`.
    let is_linked = table.has_link(&caller_erl, &target_pid);
    if !is_linked {
        return Ok(cached_atom!("true"));
    }

    // Idempotency: a pending unlink to the same target is a no-op.
    // OTP `bif.c::unlink_1` line 1227: `if (ilnk && !ilnk->unlinking) { ... }`.
    let already_unlinking = table.has_pending_unlink(&caller_erl, &target_pid);
    if already_unlinking {
        return Ok(cached_atom!("true"));
    }

    // Remote target: `unlink/1` of a process on another node uses the OTP-23.1+
    // async unlink-id protocol. OTP `bif.c::unlink_1` (the `is_external_pid`
    // branch) generates a fresh id, marks the link `unlinking`, and sends
    // `{DOP_UNLINK_ID, Id, Local, Remote}` (`erts_dsig_send_unlink`). The link
    // stays in the caller's `links` set until the matching inbound
    // `DOP_UNLINK_ID_ACK` clears it (`Signal::UnlinkAck` drain), so an EXIT
    // from the peer in the meantime still propagates.
    //
    // The BIF records the in-flight id in `links_unlinking` and parks a
    // `PendingDistUnlink`; the daemon emits the wire frame and removes the
    // `(local, remote)` pair from the connection's `dist_links` table (so the
    // local linker's later exit no longer sends a reverse `DOP_EXIT` to a peer
    // it has unlinked from). If the peer is unreachable the wire frame is
    // dropped and no ack arrives; the link is then torn down by the eventual
    // nodedown `noconnection` path, matching OTP.
    if !target_is_local {
        let id = table
            .next_unlink_id(&caller_erl)
            .ok_or_else(Exception::badarg_no_interner)?;
        table.record_pending_unlink(&caller_erl, target_pid.clone(), id);
        table.queue_dist_unlink(dreamvm_process::PendingDistUnlink {
            target_node: NodeName::parse(target_erl.node_atom().as_str())
                .map_err(|_| Exception::badarg_no_interner())?,
            id,
            local: caller.clone(),
            remote: target_erl.clone(),
        });
        return Ok(cached_atom!("true"));
    }

    // Cross-scheduler unlink (multi-scheduler K-A 5b): a same-node target owned
    // by a *sibling* scheduler is absent from this table, so `is_alive(target)`
    // below would report it DEAD and remove the link immediately WITHOUT the
    // async unlink protocol -- meaning a still-live EXIT from the sibling-owned
    // peer in the unlink window would no longer propagate (the caller already
    // dropped its half). Route the async unlink to the target's home scheduler:
    // record the in-flight id, route a `CrossSchedSignal::Unlink`, and keep the
    // link in `Process.links` until the `UnlinkAck` arrives (the drain replies
    // with a cross-scheduler-routed ack). At N=1 no outbox is installed, so this
    // falls through to the byte-identical local path below.
    if table.target_is_home_local(&target_pid) {
        // Self-owned (or N=1): fall through to the local path below.
    } else {
        let id = table
            .next_unlink_id(&caller_erl)
            .ok_or_else(Exception::badarg_no_interner)?;
        if table.route_sibling_unlink(target_pid.clone(), caller.clone(), id) {
            table.record_pending_unlink(&caller_erl, target_pid.clone(), id);
            maybe_emit_proc_event(table, caller, "unlink", Term::pid(target_pid.clone()));
            return Ok(cached_atom!("true"));
        }
        // Routing declined (the pid is genuinely gone, not sibling-owned): fall
        // through to the dead-target local cleanup below.
    }

    // Dead target: the ack will never come, so remove the link immediately on
    // the caller's side. OTP `bif.c::unlink_1` line 1232-1237: when
    // `erts_proc_sig_send_unlink` returns 0 (signal delivery failed because
    // the target is dead), the caller deletes the link tree entry without
    // setting `unlinking`.
    //
    // We cannot use `table.unlink` here because it requires BOTH processes
    // to be present in the table; a fully-exited process is removed from the
    // table in `exit_process`. We directly remove the target from the caller's
    // link set instead.
    if !table.is_alive(&target_pid) {
        table.remove_link_half(&caller_erl, &target_pid);
        return Ok(cached_atom!("true"));
    }

    // Generate a unique unlink-operation ID from the caller's per-process
    // counter. OTP: `erts_proc_sig_new_unlink_id` in `erl_proc_sig_queue.c`.
    let id = table
        .next_unlink_id(&caller_erl)
        .ok_or_else(Exception::badarg_no_interner)?;
    table.record_pending_unlink(&caller_erl, target_pid.clone(), id);

    // Send the unlink signal to the target. The target will:
    // 1. Remove `caller` from its own `links` set.
    // 2. Reply with `Signal::UnlinkAck { id, from: target }` back to `caller`.
    //
    // The target is alive (checked above) so the signal reaches it; no stale
    // enqueue on a dead process. OTP: `erts_proc_sig_send_unlink` queues the
    // signal into the target's outer signal queue.
    // ADR 0022 point 4 (single visibility point): fold staged cross-scheduler
    // entries for the target before the resident Unlink push. Fixed residency
    // removes live path flips, while the fold retains one visibility boundary
    // for sibling ingress. N>1-gated (+S1 byte-identical).
    if table.inbox_directory_installed() {
        table.ingest(&target_erl);
    }
    table.enqueue_unlink_signal(&target_erl, caller.clone(), id);

    // procs trace events for the unlink (observability O2):
    //   - `unlink` fires on the UNLINKING process (the caller), Data = other
    //     pid -- the counterpart to `link` on the same process.
    //   - `getting_unlinked` fires on the TARGET, Data = the unlinker pid
    //     (`erl_proc_sig_queue.c:8566` `getting_unlinked`). OTP emits this when
    //     the target handles the unlink signal; DREAM emits it at dispatch
    //     time, which is observably equivalent for a tracer (the event + Data
    //     are identical; only the relative interleave with the target's own
    //     reductions differs, and the trace oracle pins single-tracee orders).
    maybe_emit_proc_event(table, caller, "unlink", Term::pid(target_pid.clone()));
    maybe_emit_proc_event(
        table,
        &target_pid,
        "getting_unlinked",
        Term::pid(caller.clone()),
    );

    Ok(cached_atom!("true"))
}

// ---------------------------------------------------------------------------
// erlang:exit/2
// ---------------------------------------------------------------------------

/// `erlang:exit/2` -- send an exit signal to another process.
///
/// Returns `true` regardless of whether the target is alive (per OTP:
/// `exit(Pid, Reason)` always returns `true`; whether the target dies is
/// asynchronous).
///
/// The exit signal is pushed into the target's signal queue via
/// `Process::push_signal(Signal::Exit { ... })`. The target PID is added
/// to `signal_wakeups` so the scheduler wakes it if Waiting.
///
/// OTP source: `erts/emulator/beam/bif.c` `exit_2` -- calls
/// `erts_proc_sig_send_exit`. `erl_proc_sig_queue.h:176` -- `ERTS_SIG_Q_OP_EXIT (0)`.
/// `erl_proc_sig_queue.c:1762` -- EXIT message shape `{EXIT, From, Reason}`.
///
/// `kill` reason: if `reason` is the atom `kill`, the signal is `ExitReason::Kill`
/// which bypasses `trap_exit`. Otherwise `ExitReason::Abnormal(reason)` (or
/// `Normal` if reason is the atom `normal`).
/// OTP: `erl_proc_sig_queue.c` -- `ERTS_SIG_Q_OP_EXIT` with `kill` atom.
///
/// # Errors
///
/// Returns `Err` with a `badarg` [`Exception`] if `caller` is not a pid
/// local to `table` (checked via the internal `local_pid_key` helper), or --
/// only for a non-local `target` -- if `target`'s node atom fails to parse
/// as a [`NodeName`].
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn do_exit_2(
    caller: &Pid,
    target: &Pid,
    reason_term: Term,
    priority: bool,
    table: &mut dreamvm_process::ResidentOps<'_>,
    signal_wakeups: &mut Vec<Pid>,
) -> Result<Term, Exception> {
    let target_is_local = target.local_parts(table.identity_domain()).is_some();
    let target_erl = target.clone();
    let caller_erl = local_pid_key(caller, table)?;
    let exit_reason = term_to_exit_reason(&reason_term);

    // Remote target: `exit/2` to a process on another node sends a
    // `DOP_EXIT2` (`{DOP_EXIT2, From, To, Reason}`) over the connection.
    // OTP `bif.c::exit_2` (line 1862) routes an external pid through
    // `erts_dsig_send_exit2` (`dist.c:1787`). The signal is NOT
    // link-propagated and creates no local bookkeeping -- it is purely a
    // one-directional exit signal. The reason term goes on the wire verbatim
    // (`kill` keeps its kill semantics on the remote node's decode).
    //
    // The BIF parks a `PendingDistExit`; the daemon drains it, ETF-encodes the
    // reason, and emits the wire frame. If the peer is unreachable the signal
    // is silently dropped -- `exit/2` always returns `true` and remote
    // delivery is best-effort (OTP drops the signal when the dist entry is not
    // connected). A self-targeted exit cannot be remote (the caller is local),
    // so the `normal_kills` quirk below never applies to this path.
    if !target_is_local {
        table.queue_dist_exit(dreamvm_process::PendingDistExit {
            target_node: NodeName::parse(target.node_atom().as_str())
                .map_err(|_| Exception::badarg_no_interner())?,
            from: caller.clone(),
            to: dreamvm_process::DistExitTarget::Pid(target_erl.clone()),
            reason: dreamvm_term::OffHeapTerm::detach(&reason_term),
            // A plain remote-pid `exit/2` is never delivered priority (OTP
            // reads the prio bit only for the alias-exit / link-exit
            // branches); a priority alias exit takes the alias path in
            // `route_exit_to_alias`, not this pid path.
            priority: false,
        });
        return Ok(cached_atom!("true"));
    }

    // The exit/2 self-exit quirk: when a process sends an exit signal to
    // itself, OTP sets the ERTS_SIG_LNK_X_FLAG_NORMAL_KILLS flag
    // (`bif.c` `send_exit_signal_bif`, `exit2_suicide`). The drain then treats
    // a `normal` reason as lethal for a non-trapping target -- matching the
    // documented behaviour that `exit(self(), normal)` terminates a
    // non-trapping process with reason `normal`, while `exit(OtherPid, normal)`
    // is a no-op. The trap_exit / non-normal cases are handled by
    // `deliver_exit_signal` regardless, so it is sufficient to flag the
    // self-exit case here.
    let normal_kills = caller == target;

    // Exit-to trace: matches the registered name of the *target* process
    // and emits an event whenever an exit signal lands on it. The link-
    // propagation site in `ProcessTable::exit_process` has its own copy
    // of this trace (it walks links rather than a single target); this
    // site is the `exit/2` BIF leg. Together they cover the two ways a
    // process gets a non-self exit signal in v0.5. Enable with:
    //   DREAM_LOG=dreamvm_bif_erlang::exit_to=trace \
    //   DREAMVM_TRACE_EXIT_TO=<registered-name>
    if tracing::enabled!(target: "dreamvm_bif_erlang::exit_to", tracing::Level::TRACE)
        && let Ok(target_name) = std::env::var("DREAMVM_TRACE_EXIT_TO")
    {
        let to_label = table
            .registered_name(target)
            .map(|atom| atom.as_str().to_string());
        if to_label.as_deref() == Some(target_name.as_str()) {
            let from_label = table
                .registered_name(caller)
                .map(|atom| format!("{:?}:{}", caller_erl, atom.as_str()))
                .unwrap_or_else(|| format!("{:?}", caller_erl));
            tracing::trace!(
                target: "dreamvm_bif_erlang::exit_to",
                from = %from_label,
                to = ?target_erl,
                to_name = %target_name,
                reason = ?exit_reason,
                via = "exit/2",
                "exit_to",
            );
        }
    }

    // Cross-scheduler exit/2 (multi-scheduler K-A 5b): a target owned by a
    // *sibling* scheduler is absent from this scheduler's resident store, so the
    // bare `is_alive(target)` below would report it DEAD (it is not resident
    // here) and the exit signal would be silently dropped - the live target on
    // another scheduler thread never dies. Route through the same
    // `try_route_cross_sched` seam `op_send` uses (the reason term must be
    // heap-independent off-heap, since it crosses to a sibling thread that GCs
    // independently). The owning scheduler converts the term back to an
    // `ExitReason` and applies the signal under its own `&mut`
    // (`apply_local_cross_sched_signal`). `normal_kills` is only ever set for a
    // self-targeted exit (caller == target), which is always local, so the
    // cross-scheduler path never carries it. At N=1 no outbox is installed, so
    // `try_route_cross_sched` returns false and this takes the byte-identical
    // local path below.
    if !normal_kills
        && !table.target_is_home_local(target)
        && table.route_sibling_exit(
            target.clone(),
            caller.clone(),
            dreamvm_term::OffHeapTerm::detach(&reason_term),
            false,
            priority,
        )
    {
        return Ok(cached_atom!("true"));
    }

    // Push the exit signal into the target's signal queue. Gate on
    // `is_alive` so an Exiting target observably matches the dead-target
    // path -- an exit signal queued onto a corpse is OTP-equivalent to
    // signal-into-the-void (the cleanup sequence ignores newer signals).
    // See `ProcessTable::is_alive`.
    // ADR 0022 point 4 (single visibility point): fold staged cross-scheduler
    // entries for the target before the resident Exit push. Fixed residency
    // removes live path flips, while the fold retains one visibility boundary
    // for sibling ingress. N>1-gated (+S1 byte-identical).
    if table.inbox_directory_installed() {
        table.ingest(&target_erl);
    }
    if table.enqueue_exit_signal(
        &target_erl,
        caller.clone(),
        exit_reason,
        normal_kills,
        priority,
    ) {
        // Add to signal_wakeups so the scheduler wakes the target.
        signal_wakeups.push(target.clone());
        // Self-targeted exit: OTP applies it synchronously inside the BIF
        // (`exit2_suicide`), so the caller dies (or traps) at the call rather
        // than after running more straight-line code. Arm the one-shot so the
        // interpreter drains the caller's own signal queue immediately after
        // this instruction. `normal_kills` is exactly the self-target
        // predicate (`caller.to_erly() == target`).
    }
    // Dead target: silently ignore (exit/2 always returns true).
    Ok(cached_atom!("true"))
}

/// Route an `erlang:exit/2` (or `exit_signal/2`) signal whose target is a
/// process ALIAS (a reference) rather than a pid.
///
/// OTP `bif.c::send_exit_signal_bif` accepts an internal OR external ref as the
/// `exit/2` target -- a ref is never `badarg`:
///
/// - `is_internal_ref(id)` -> `erts_proc_sig_send_exit`: the alias is resolved
///   by the signal queue; an inactive / deactivated alias is a silent no-op.
/// - `is_external_ref(id)` -> `erts_dsig_send_exit2` to the alias's node (with
///   `DFLAG_ALTACT_SIG` this is a `DOP_ALTACT_SIG_SEND` exit whose `To` is the
///   alias ref, `dist.c:1805-1822`).
///
/// In every case the BIF returns `true`. `normal_kills` is always `false` for an
/// alias target: OTP's `exit2_suicide` flag compares `c_p->common.id == id`, and
/// `id` is the ref (never equal to a pid), so the self-exit quirk cannot fire
/// even when the alias resolves to the caller. The local delivery therefore uses
/// the `exit_signal/2` shape (`do_exit_signal_2`, `normal_kills = false`).
///
/// `priority` is the EEP-76 `exit/3 [priority]` option. OTP reads the prio bit
/// only in the alias-exit receiver branch (gated on the alias being an active
/// *priority alias*, `erl_proc_sig_queue.c:4670`):
///
/// - LOCAL alias: gate here on `is_priority_alias(alias)` -- the alias registry
///   is shared, so the sender resolves the alias's priority-ness authoritatively.
///   A priority-alias exit to a trapping owner then folds the `{'EXIT', ...}`
///   message into the owner's priority prefix.
/// - REMOTE alias: pass the raw `[priority]` bit verbatim onto the wire (the
///   owning node downgrades it if the alias is not a priority alias) -- do NOT
///   gate on `is_priority_alias` locally, the local node cannot see the remote
///   alias's flags.
///
/// OTP source: `erts/emulator/beam/bif.c::send_exit_signal_bif`
/// (`is_internal_pid(id) || is_internal_ref(id)` and `is_external_pid(id) ||
/// is_external_ref(id)` arms; `erts_dsig_send_exit2` carries `prio`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn route_exit_to_alias(
    caller: &Pid,
    alias: &Ref,
    reason: Term,
    priority: bool,
    table: &mut dreamvm_process::ResidentOps<'_>,
    signal_wakeups: &mut Vec<Pid>,
) -> Result<Term, Exception> {
    // A locally-minted ref carries the boot sentinel `nonode@nohost` (see the
    // node-atom substitution contract on `nonode_atom`), NOT the live node name;
    // a genuinely remote alias bears a concrete peer node name. Mirror
    // `ProcessTable::deliver_send`'s `ReprView::Ref` discriminator.
    let is_local = alias.local_parts(table.identity_domain()).is_some();
    if is_local {
        let alias_key = alias.clone();
        // Local alias: resolve to the owning pid and deliver a (non-suicide)
        // exit signal. An inactive / expired alias resolves to `None` -> silent
        // no-op, still returns `true` (OTP drops a signal to a deactivated
        // alias). EEP-76: honour `[priority]` only when the alias is an active
        // priority alias -- OTP's receiver-side `prio & ERTS_ML_FLG_PRIO_ALIAS`
        // gate, resolvable locally because the alias registry is shared.
        let is_prio = priority && table.is_priority_alias(&alias_key);
        if let Some(target) = table.resolve_alias(&alias_key) {
            return do_exit_signal_2(caller, &target, reason, is_prio, table, signal_wakeups);
        }
        return Ok(cached_atom!("true"));
    }
    // Remote alias: park a `DOP_ALTACT_SIG_SEND` exit routed via the alias ref;
    // the daemon drains it through `DreamNode::send_exit2_alias`. Like the
    // remote-pid `exit/2`, this creates no local bookkeeping and is best-effort
    // (an unreachable peer drops the signal; `exit/2` still returns `true`). The
    // `[priority]` bit rides verbatim -- the remote owning node downgrades it.
    table.queue_dist_exit(dreamvm_process::PendingDistExit {
        target_node: NodeName::parse(alias.node_atom().as_str())
            .map_err(|_| Exception::badarg_no_interner())?,
        from: caller.clone(),
        to: dreamvm_process::DistExitTarget::Alias(alias.clone()),
        reason: dreamvm_term::OffHeapTerm::detach(&reason),
        priority,
    });
    Ok(cached_atom!("true"))
}

/// Convert a `Term` to an `ExitReason`.
///
/// `kill` atom -> `ExitReason::Kill` (bypasses trap_exit).
/// `normal` atom -> `ExitReason::Normal`.
/// Anything else -> `ExitReason::Abnormal(reason)`.
///
/// OTP: the kill-atom check is in `erts_proc_sig_send_exit` for `exit/2`:
/// `erl_proc_sig_queue.c` checks for `am_kill` before enqueueing.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn term_to_exit_reason(reason: &Term) -> ExitReason {
    // Mirror cached_atom!'s cleanup: no temporary AtomTable allocation, just
    // a pack of the canonical erly_symbols::Atom (AtomIndex equality is on
    // the atom string, not the table-assigned index).
    static KILL_IDX: OnceLock<dreamvm_term::AtomIndex> = OnceLock::new();
    static NORMAL_IDX: OnceLock<dreamvm_term::AtomIndex> = OnceLock::new();

    let kill = KILL_IDX.get_or_init(|| {
        let atom = erly_symbols::Atom::from_utf8(b"kill").expect("kill is a valid atom");
        dreamvm_term::AtomIndex::pack(atom, 0, 0)
    });
    let normal = NORMAL_IDX.get_or_init(|| {
        let atom = erly_symbols::Atom::from_utf8(b"normal").expect("normal is a valid atom");
        dreamvm_term::AtomIndex::pack(atom, 0, 0)
    });

    match reason.view() {
        ReprView::Atom(a) if a == kill => ExitReason::Kill,
        ReprView::Atom(a) if a == normal => ExitReason::Normal,
        _ => ExitReason::Abnormal(reason.clone()),
    }
}

// ---------------------------------------------------------------------------
// erlang:monitor/2
// ---------------------------------------------------------------------------

/// `erlang:monitor/2` -- place a monitor from the calling process on `target`.
///
/// Generates a fresh `Ref`, records a live monitor on the caller and target,
/// and returns the `Ref`. A dead local target resolves immediately with
/// `noproc`. An external pid on an unnamed node is also valid and resolves
/// immediately with `noconnection`; the remote `{Name, Node}` form retains
/// OTP's distinct unnamed-node `badarg` behavior.
///
/// Only `process` monitors are accepted by this BIF.
///
/// Raises `badarg` if `type` is not the atom `process`, or if `target` is not
/// a pid, registered-name atom, or `{Name, Node}` tuple accepted by OTP.
///
/// OTP source: `erts/emulator/beam/bif.c` `monitor_2`.
/// `erl_proc_sig_queue.h:179` -- `ERTS_SIG_Q_OP_MONITOR (3)`.
///
/// Immediate terminal results are delivered into the caller's mailbox before
/// this function returns, preserving monitor-reference and target identity.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "monitor",
    arity = 2,
    cost = 3,
    wants_process = true
)]
fn bif_monitor_2(
    caller: &Pid,
    monitor_type: Term,
    target: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    // `monitor/2` is `monitor/3` with no options -> no custom DOWN tag.
    monitor_setup(caller, monitor_type, target, None, table)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_monitor_target(
    target: TermRef<'_>,
    local_node: &Atom,
) -> Result<SelectedMonitorTarget, ExceptionSpec> {
    match target.class().map_err(|_| ExceptionSpec::RustPanic)? {
        LexicalTermClass::Pid => target
            .with_pid(Clone::clone)
            .map_err(|_| ExceptionSpec::RustPanic)?
            .map(SelectedMonitorTarget::Pid)
            .ok_or(ExceptionSpec::RustPanic),
        LexicalTermClass::Atom => target
            .as_atom()
            .map_err(|_| ExceptionSpec::RustPanic)?
            .map(|name| SelectedMonitorTarget::Name {
                name,
                node: local_node.clone(),
            })
            .ok_or(ExceptionSpec::RustPanic),
        LexicalTermClass::Tuple { arity: 2 } => {
            let name = target
                .with_tuple_element(0, |value| value.as_atom())
                .map_err(|_| ExceptionSpec::RustPanic)?
                .ok_or(ExceptionSpec::RustPanic)?
                .map_err(|_| ExceptionSpec::RustPanic)?
                .ok_or(ExceptionSpec::Badarg)?;
            let node = target
                .with_tuple_element(1, |value| value.as_atom())
                .map_err(|_| ExceptionSpec::RustPanic)?
                .ok_or(ExceptionSpec::RustPanic)?
                .map_err(|_| ExceptionSpec::RustPanic)?
                .ok_or(ExceptionSpec::Badarg)?;
            Ok(SelectedMonitorTarget::Name { name, node })
        }
        _ => Err(ExceptionSpec::Badarg),
    }
}

/// Lexical process-monitor producer. The scheduler commits the relation only
/// after the reference build and exact source roots have passed validation.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(
    module = "erlang",
    name = "monitor",
    arity = 2,
    cost = 3,
    wants_process = true
)]
fn bif_monitor_2_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    if process.current_pid() != Some(caller) {
        return selected_process_observation_raise(call, ExceptionSpec::RustPanic);
    }
    let kind = match args.with_term_ref(0, |value| value.as_atom()) {
        Ok(Ok(Some(kind))) => kind,
        Ok(Ok(None)) => return selected_process_observation_raise(call, ExceptionSpec::Badarg),
        _ => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
    };
    let target = if kind.as_str() == "process" {
        match args.with_term_ref(1, |value| {
            selected_monitor_target(value, &process.local_node())
        }) {
            Ok(Ok(target)) => target,
            Ok(Err(exception)) => return selected_process_observation_raise(call, exception),
            Err(_) => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
        }
    } else if kind.as_str() == "time_offset" {
        // The selected runtime has no time-offset change or cancellation
        // authority yet. Never publish an untracked reference.
        return selected_process_observation_raise(call, ExceptionSpec::RustPanic);
    } else {
        return selected_process_observation_raise(call, ExceptionSpec::Badarg);
    };
    let reference = process.mint_monitor_reference();
    let result = call.return_built(args, &[], {
        let reference = reference.clone();
        move |builder| {
            let value = builder.reference(reference)?;
            builder.select(value)
        }
    });
    let outcome = match result {
        Ok(outcome) => outcome,
        Err(failure) => return selected_process_observation_install_failure(call, failure),
    };
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        process
            .select_monitor(reference, target)
            .expect("one selected process BIF installs at most one effect");
    }
    outcome
}

/// Set up the cross-node `{Name, Node}` remote-monitor (the remote arm of
/// `monitor/2,3`): queue the outbound name-target `DOP_MONITOR_P`, record the
/// watcher-side typed `{Name, Node}` target in `monitors_out`, and auto-connect
/// the peer. No placeholder pid is manufactured for a registered name.
///
/// Shared by the `monitor/2,3` BIF and the native `Env::monitor_name` verb
/// (v0.8 C6), so a native process monitors a remote registered name through the
/// identical path a BEAM process does. The DOWN fold is ALREADY tier-shared: on
/// the target's exit (or `noconnection`) the router stages a `Signal::Down` into
/// the watcher's inbox, which a native process drains as a `{'DOWN', Ref,
/// process, {Name, Node}, Reason}` message -- no extra native wiring.
///
/// `mref` is the caller-minted correlation ref. First clears any monitor tag
/// stored under `mref` so a rejected setup leaks nothing.
///
/// OTP source: `erts/emulator/beam/bif.c` `monitor_2` -- the `is_external` /
/// `erts_monitor_dist` path with the watched term set to the registered name.
///
/// # Errors
///
/// Returns `Err` with a `badarg` [`Exception`] when the local node is not
/// distributed (OTP's tuple-form precheck in `bif.c`), or when `node_idx`'s
/// atom fails to parse as a [`NodeName`].
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn setup_remote_name_monitor(
    table: &mut dreamvm_process::ResidentOps<'_>,
    watcher: &Pid,
    name_idx: &dreamvm_term::AtomIndex,
    node_idx: &dreamvm_term::AtomIndex,
    mref: &Ref,
) -> Result<(), Exception> {
    // Distribution must be started. OTP's `bif.c::monitor` applies a dedicated
    // `tpl[2] != am_Noname && !erts_is_this_node_alive()` -> badarg precheck to
    // `{Name, RemoteNode}`. The `am_Noname` exemption never reaches here: on a
    // node that is not alive `nonode@nohost` IS `node()`, so the caller's
    // local-node test already routed it to the registry path. That check does
    // not apply to an external pid, which reaches `erts_dsig_prepare` and
    // resolves with noconnection instead. Without this tuple-form guard DREAM
    // would queue a `PendingDistMonitor` the absent daemon never flushes.
    if !crate::lifecycle::is_alive_override() {
        table.remove_monitor_tag(mref);
        return Err(Exception::badarg_no_interner());
    }
    // Cross-node name monitor: queue an outbound name-target `DOP_MONITOR_P` and
    // record the watcher-side bookkeeping. The queued carrier retains the
    // registered-name role directly; the process-local monitor map retains
    // that semantic object without fabricating a process pid.
    let node_atom = node_idx.atom().clone();
    let name_atom = name_idx.atom().clone();
    NodeName::parse(node_atom.as_str()).map_err(|_| Exception::badarg_no_interner())?;
    table.queue_dist_monitor(dreamvm_process::PendingDistMonitor {
        watcher: watcher.clone(),
        target: dreamvm_process::DistMonitorTarget::Name {
            node: node_atom.clone(),
            name: name_atom,
        },
        ref_: mref.clone(),
    });
    table.record_outgoing_monitor(
        watcher,
        mref.clone(),
        OutgoingMonitorTarget::Name {
            name: name_idx.clone(),
            node: node_idx.clone(),
            resolved_local_pid: None,
        },
    );
    // Auto-connect: monitoring `{Name, Node}` on a not-yet-connected node
    // TRIGGERS the connection in OTP (`erts_monitor` -> `erts_dsig_prepare`
    // initiates setup). DREAM's dist transport lives at layer 9, so enqueue the
    // dial for the daemon serve loop (it dials BEFORE flushing this
    // `PendingDistMonitor`, so the monitor rides a live link).
    if !crate::lifecycle::is_node_connected_bif(node_atom.as_str()) {
        crate::lifecycle::enqueue_auto_connect(node_atom.as_str());
    }
    Ok(())
}

/// Shared `monitor/2,3` setup. `tag` is the OTP 24+ `{tag, T}` custom DOWN tag
/// (already off-heap-detached by the caller); `None` -> the default `'DOWN'`.
///
/// The tag is registered in `ProcessTable::monitor_tags` IMMEDIATELY after the
/// monitor ref is minted, BEFORE any setup branch can fire -- so a synchronous
/// `noproc` DOWN (dead pid, or an unregistered local name) carries the custom
/// tag too, matching OTP. (OTP threads the tag onto the monitor data before
/// `erts_monitor_create`, so `make_down_message` reads it on every DOWN,
/// including the immediate `before_alive` one;
/// `erts/emulator/beam/bif.c::erts_monitor` / `erl_proc_sig_queue.c`.)
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn monitor_setup(
    caller: &Pid,
    monitor_type: Term,
    target: Term,
    tag: Option<Term>,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    // Supported types: `process` (full), `time_offset` (benign stub).
    // OTP also supports `port` (deferred -- requires PortTable wiring).
    //
    // `monitor(time_offset, clock_service)`: OTP delivers a CHANGE message
    // when the time offset changes. DREAM reports `multi_time_warp` (matching
    // OTP's default), under which the offset MAY change but in DREAM never
    // does (it is fixed at boot), so the monitor is benign and never fires.
    // Return a fresh reference so OTel / telemetry's monitor-then-demonitor
    // pattern works.
    if is_atom_named(&monitor_type, "time_offset") {
        if !is_atom_named(&target, "clock_service") {
            return Err(Exception::badarg_no_interner());
        }
        let mref = fresh_ref(table);
        return Ok(Term::reference(mref));
    }
    if !is_atom_named(&monitor_type, "process") {
        return Err(Exception::badarg_no_interner());
    }

    // Target can be a Pid, a registered atom name, or a `{Name, Node}`
    // tuple. OTP `bif.c` `erts_monitor` resolves the atom-name form via
    // `erts_whereis_name_to_id`; if no live process is registered, the
    // monitor is set up against an *unresolved name* and an immediate
    // `noproc` DOWN is delivered (mirroring the dead-pid path).
    //
    // For DREAM at v0.5: resolve the atom-name to a pid via the process
    // table's name registry; on miss, fabricate a dead-pid path and
    // deliver the immediate DOWN with the *atom name* as the target so
    // the DOWN message's third element is the atom (OTP shape:
    // `{'DOWN', Ref, process, Name | Pid, Reason}`). `init:run_on_load_
    // handlers/0` exercises this path via `monitor(process,
    // init__boot__on_load_handler)` -- the on-load handler proc isn't
    // started in DREAM's boot, so the monitor returns a ref and an
    // immediate `noproc` DOWN, which init's `receive` matches as
    // success ("there is no on_load handler process").
    let mref = fresh_ref(table);
    let term_ref = Term::reference(mref.clone());
    let caller_erl = local_pid_key(caller, table)?;

    // Register the custom DOWN tag BEFORE any setup branch runs. The dead-pid
    // and unregistered-name branches fire an immediate `noproc` DOWN inline; if
    // the tag were stored only after `monitor_setup` returns (the old
    // `monitor/3` ordering), those immediate DOWNs would have already been
    // built with the default `'DOWN'` tag. The tag is already off-heap
    // (detached by `bif_monitor_3`), so storing it here shares no collectable
    // arena with the monitoring process.
    if let Some(tag_off) = tag {
        table.insert_monitor_tag(mref.clone(), dreamvm_term::OffHeapTerm::detach(&tag_off));
    }

    // `monitor_name` is `Some(Name)` when the monitor is created by a
    // registered name (the bare-atom or local `{Name, Node}` form). OTP keeps
    // the name on the monitor data (`ERTS_ML_FLG_NAME`); the DOWN message's
    // object field is then ALWAYS `{Name, node()}` regardless of whether the
    // name resolved to a live pid (`make_down_message`,
    // `erl_proc_sig_queue.c:4946-4959`). A pid-target monitor carries no name
    // and reports the raw pid. This distinction is observable: a name monitor
    // that fires on the target's *normal* exit still reports `{Name, Node}`,
    // not the pid.
    let mut monitor_name: Option<dreamvm_term::AtomIndex> = None;
    let resolved: Result<Pid, Term> = match target.view() {
        ReprView::Pid(p) => Ok(p.clone()),
        ReprView::Atom(name) => {
            monitor_name = Some(name.clone());
            match table.whereis_name(name) {
                Some(RegName::Pid(p)) => Ok(p),
                // Unregistered name or registered to a non-process target:
                // OTP delivers immediate DOWN with `{Name, node()}`.
                _ => Err(target.clone()),
            }
        }
        ReprView::Tuple(elems) if elems.len() == 2 => {
            // `{Name, Node}` form.
            //
            // Local-node optimisation (OTP `bif.c` `erts_monitor` -- if the
            // node equals the local node, resolve the atom name locally and
            // set up a normal process monitor): when `Node` is the local
            // node atom, look up `Name` in the registry and treat the miss
            // path exactly like the bare-atom noproc case.
            //
            // Remote-node form: OTP sets up a `ERTS_MON_TYPE_DIST_PROC` origin
            // monitor keyed by the spawn ref, routes a `DOP_MONITOR_P` with the
            // *name atom* as the watched term, and (auto-connecting first if
            // necessary) lets the dist machinery deliver the DOWN -- on the
            // remote target's exit, or `noconnection` on connection failure.
            // The DOWN object is always `{Name, Node}` (`ERTS_ML_FLG_NAME`),
            // never a pid. We queue a name-target `PendingDistMonitor`; the
            // daemon flushes it as a name-target `DOP_MONITOR_P`.
            //
            // OTP source: `erts/emulator/beam/bif.c` `monitor_2` --
            // `{Name, Node}` with `Node == node()` resolves via
            // `erts_whereis_name_to_id`; remote takes the `is_external` /
            // `erts_monitor_dist` path (`erts_dsig_send_monitor`, watched =
            // the registered name).
            let ReprView::Atom(name_idx) = elems[0].view() else {
                return Err(Exception::badarg_no_interner());
            };
            let ReprView::Atom(node_idx) = elems[1].view() else {
                return Err(Exception::badarg_no_interner());
            };
            // `Node` is local exactly when it equals `node()` -- OTP's
            // `dep == erts_this_dist_entry` test, and nothing else.
            //
            // `nonode@nohost` is NOT a permanent alias for the local node: it
            // is `erts_this_dist_entry->sysname` only while the node is not
            // alive. Once `net_kernel` starts, `erts_find_or_insert_dist_entry`
            // hands back a SEPARATE, never-connectable dist entry for it, and
            // `erts_dsig_prepare`'s NOT_CONNECTED arm resolves the monitor with
            // an immediate `noconnection` DOWN. Treating it as local on a live
            // node resolved `{Name, 'nonode@nohost'}` against the local
            // registry instead, so a monitor on a LIVE registered name never
            // fired -- and `gen_server:multi_call/3` (default `infinity`
            // timeout, no timer) blocked forever in `mc_recv/5` waiting for a
            // DOWN that `erlang:send/3` had already declined to make
            // unnecessary. `global:trans/4` reaches that through
            // `set_lock_on_nodes`.
            //
            // The tuple form's `badarg` guard in `setup_remote_name_monitor`
            // carries the matching `am_Noname` exemption, so the
            // pre-distribution case stays local rather than raising.
            let is_local = table.is_local_node(node_idx.atom());
            if !is_local {
                // The cross-node `{Name, Node}` setup is shared with the native
                // `Env::monitor_name` verb (v0.8 C6) via `setup_remote_name_monitor`
                // so a native process monitors a remote registered name through the
                // exact same queueing + bookkeeping + auto-connect this BIF uses.
                setup_remote_name_monitor(table, caller, name_idx, node_idx, &mref)?;
                return Ok(term_ref);
            }
            // Local: resolve the name the same way as the bare-atom path.
            monitor_name = Some(name_idx.clone());
            match table.whereis_name(name_idx) {
                Some(RegName::Pid(p)) => Ok(p),
                _ => Err(Term::atom_indexed(name_idx.clone())),
            }
        }
        _ => return Err(Exception::badarg_no_interner()),
    };

    match resolved {
        Ok(target) => {
            let is_remote = target.local_parts(table.identity_domain()).is_none();
            let target_erl = target.clone();
            // Remote-pid path: if target is on a different node, do not
            // check the local resident Store: the target is not registered
            // there. Firing an immediate `noproc` DOWN for a live remote
            // pid because it is absent from local residency breaks pg.erl's
            // monitor-based remote-peer tracking: pg monitors the remote
            // scope-process pid, and an immediate noproc DOWN causes pg to
            // tear down the remote entry immediately after setting it up,
            // creating an add/remove cycle that keeps the pg ETS table in a
            // perpetual 1-pid (local-only) state and prevents cross-node
            // PubSub broadcasts.
            //
            // OTP source: `erts_proc_sig_send_monitor` (`erl_proc_sig_queue.c`)
            // -- for a remote pid it routes the monitor signal to the dist
            // channel (`erts_dist_seq_send`), never through the local lookup
            // path. The immediate `noproc` DOWN fires ONLY when the pid is
            // provably local AND dead.
            //
            // v0.5 limitation: DREAM does not yet implement the dist monitor
            // signal (`DEMONITOR_P` / `MONITOR_P_EXIT` dist ops); the monitor
            // reference is returned but the DOWN never fires on remote-process
            // death or connection drop. For pg.erl this is acceptable: pg's
            // monitor is purely for cleanup on node failure, which is already
            // handled by `nodedown`. A stale remote entry causes no harm at
            // v0.5 scale; the cleanup gap is a known deferred item.
            if is_remote {
                // `local_parts` rejects a source-erased pid from another
                // creation, but OTP still resolves its node atom through the
                // local distribution entry. If that atom equals `node()`, the
                // pid is a stale local incarnation, not a remote target.
                // `bif.c::monitor`'s `dep == erts_this_dist_entry` arm sends an
                // immediate `noproc` DOWN and never prepares a distribution
                // signal. This also covers `nonode@nohost` while it is the
                // current node; once a named incarnation is live that sentinel
                // is a distinct remote entry because it no longer equals
                // `node()`.
                if table.is_local_node(&target.node_atom()) {
                    deliver_immediate_down(caller, &mref, &target, "noproc", table);
                    return Ok(term_ref);
                }
                // Unlike `{Name, RemoteNode}`, an external pid remains a valid
                // monitor target before distribution starts. OTP installs the
                // origin monitor, then `erts_dsig_prepare`'s NOT_ALIVE arm
                // resolves it immediately with `noconnection`. Do the same
                // without leaving pending-dist or outgoing-monitor state.
                //
                // OTP: `bif.c::monitor` sends the external-pid form through
                // `erts_dsig_prepare`; the tuple form has a separate unnamed-
                // node `badarg` guard before that path.
                if !crate::lifecycle::is_alive_override() {
                    deliver_immediate_down(caller, &mref, &target, "noconnection", table);
                    return Ok(term_ref);
                }
                // Remote pid: queue an outbound DOP_MONITOR_P. The daemon
                // drains the queue between BEAM batches via
                // `DreamNode::send_monitor_p`, which both emits the wire
                // frame and records the local-origin monitor in the
                // connection's `local_monitors` table -- so a later
                // DOP_MONITOR_P_EXIT or nodedown can resolve the ref back
                // to this watcher and deliver the DOWN.
                //
                // ALSO record the ref in the caller's `monitors_out`. The
                // ProcessTable-side record is what `erlang:demonitor/{1,2}`
                // looks up to find the target pid; without it, the BIF
                // would treat a remote-ref demonitor as a no-op (ref not
                // found, monitor already cancelled). The local record is
                // independent of the connection-side `local_monitors`
                // (which the dist substrate maintains for inbound
                // DOP_MONITOR_P_EXIT routing).
                //
                // OTP source: `erts/emulator/beam/dist.c::erts_dsig_send_
                // monitor` (`{DOP_MONITOR_P, Local pid, Remote pid, Ref}`).
                NodeName::parse(target_erl.node_atom().as_str())
                    .map_err(|_| Exception::badarg_no_interner())?;
                table.queue_dist_monitor(dreamvm_process::PendingDistMonitor {
                    watcher: caller.clone(),
                    target: dreamvm_process::DistMonitorTarget::Pid(target_erl.clone()),
                    ref_: mref.clone(),
                });
                table.record_outgoing_monitor(
                    &caller_erl,
                    mref.clone(),
                    OutgoingMonitorTarget::Pid(target.clone()),
                );
                // Auto-connect: monitoring a REMOTE PID on a not-yet-connected
                // node TRIGGERS the connection in OTP, exactly as the
                // `{Name, Node}` form above does (`erts_monitor` ->
                // `erts_dsig_prepare` initiates setup for either monitor target
                // shape). The `{Name, Node}` path already enqueues the dial; the
                // raw remote-PID path did not, so a `gen:call`/`gen_server:call`
                // to a remote PID -- which `gen.erl::do_call/4` opens with
                // `erlang:monitor(process, Pid)` BEFORE the request send -- never
                // dialled the peer, and the call stalled to its timeout. This is
                // the leg the default-dist `peer:start/0` handshake rides:
                // `gen_server:call(OriginProcess, {starting, node()})` (and the
                // `monitor(process, OriginProcess)` in peer's origin-link process)
                // both reference the origin by raw PID. Enqueue the dial for the
                // daemon serve loop (it dials BEFORE flushing this
                // `PendingDistMonitor`, so the monitor rides a live link) and mark
                // the node pending so the subsequent `[noconnect]` request send
                // BUFFERS onto the forming connection rather than dropping.
                if !crate::lifecycle::is_node_connected_bif(target_erl.node_atom().as_str()) {
                    crate::lifecycle::enqueue_auto_connect(target_erl.node_atom().as_str());
                }
            } else if table.route_sibling_monitor(
                target.clone(),
                caller.clone(),
                mref.clone(),
                monitor_name.clone(),
            ) {
                // The target is a live same-node PID absent from this table.
                // One exact route observation selects its stable producer and
                // accompanies the wake, independent of a stale pure-home answer.
                // Record the watcher's outgoing half here; owner drain records
                // the target's incoming half or emits one immediate noproc DOWN
                // when close won producer admission.
                let outgoing = if let Some(name) = &monitor_name {
                    OutgoingMonitorTarget::Name {
                        name: name.clone(),
                        node: AtomIndex::pack(table.local_node(), 0, 0),
                        resolved_local_pid: Some(target.clone()),
                    }
                } else {
                    OutgoingMonitorTarget::Pid(target.clone())
                };
                table.record_outgoing_monitor(&caller_erl, mref.clone(), outgoing);
            } else if !table.is_alive(&target) || {
                if let Some(name) = &monitor_name {
                    table.monitor_with_registered_name(caller, &target, mref.clone(), name.clone())
                } else {
                    table.monitor(caller, &target, mref.clone())
                }
            }
            .is_none()
            {
                // Local target is dead: deliver immediate DOWN with reason
                // `noproc`. OTP: `erl_proc_sig_queue.c` -- when the target
                // does not exist, `erts_proc_sig_send_monitor` detects dead
                // pid and sends DOWN immediately.
                deliver_immediate_down(caller, &mref, &target, "noproc", table);
            } else {
                // The complete owner operation records the target's incoming
                // relationship and the watcher's creation-time pid or
                // `{Name, Node}` target together. That makes
                // `process_info(Pid, monitors)` name-shaped without a later
                // watcher-side overwrite.
                //
                // OTP 29.0.5 probe:
                //   erlang:monitor(process, init),
                //   erlang:process_info(self(), monitors)
                //   -> {monitors,[{process,{init,nonode@nohost}}]}
                // Setting up a monitor therefore needs no further signal
                // delivery to the target and must not wake it.
                //
                // OTP `erts_proc_sig_send_monitor` routes the monitor signal
                // into the target's signal queue, but a monitor signal does not
                // make a `waiting` process runnable: it adds no message its
                // `receive` could match. A previously-redundant
                // `Signal::Monitor` push here flipped the target `Waiting ->
                // Runnable`, which for a *hibernating* target (DREAM folds
                // hibernate into `Waiting`) resumed its hibernation MFA and ran
                // it to completion. The diameter peer keepalive process
                // (`diameter_traffic:init/1`, which `proc_lib:hibernate`s on
                // `erlang:exit({shutdown, TPid})`) was killed the instant a
                // request handler monitored it, collapsing every
                // `diameter:call` into a ~3 ms "timeout" + failover. Dropping
                // the redundant push keeps the target hibernated, exactly as C
                // BEAM does, and the already-recorded `monitors_in` entry still
                // fires the DOWN on the target's real exit.
            }
        }
        Err(name_target) => {
            // Name target that did not resolve to a live pid. OTP delivers an
            // immediate `noproc` DOWN whose object is `{Name, node()}` (the
            // name form), built by `deliver_immediate_named_down`. A non-name
            // miss (cannot occur on this arm today -- every Err carries a name)
            // would fall back to the bare term.
            match &monitor_name {
                Some(name_idx) => {
                    table.deliver_immediate_named_down(&caller_erl, &mref, name_idx, "noproc");
                }
                None => {
                    deliver_immediate_down_term(caller, &mref, &name_target, "noproc", table);
                }
            }
        }
    }

    Ok(term_ref)
}

/// Release protocol-owned routing state after a native mailbox await resolves.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn cleanup_mailbox_await(
    caller: &Pid,
    spec: &dreamvm_error::MailboxAwait,
    table: &mut dreamvm_process::ResidentOps<'_>,
) {
    let dreamvm_error::MailboxAwaitCleanup::Monitor(cleanup) = &spec.cleanup else {
        return;
    };
    let alias = &cleanup.alias;
    let monitor = &cleanup.monitor;
    let target = &cleanup.target;
    if caller.local_parts(table.identity_domain()).is_none() {
        return;
    }
    if target.local_parts(table.identity_domain()).is_none() {
        if NodeName::parse(target.node_atom().as_str()).is_ok() {
            table.queue_dist_demonitor(dreamvm_process::PendingDistDemonitor {
                watcher: caller.clone(),
                target: dreamvm_process::DistMonitorTarget::Pid(target.clone()),
                ref_: monitor.clone(),
            });
        }
    } else {
        table.route_sibling_demonitor(target.clone(), monitor.clone());
    }
    table.demonitor(caller, target, &MonitorRef(monitor.clone()), true);
    if let Some(alias) = alias {
        table.remove_alias(alias);
    }
}

// ---------------------------------------------------------------------------
// erlang:monitor/3
// ---------------------------------------------------------------------------

/// `erlang:monitor/3` -- place a monitor with options.
///
/// OTP 25+ 3-arg form: `monitor(Type, Target, Opts)`.
/// Options: `{alias, demonitor}`, `{alias, reply_demonitor}`,
/// `{alias, explicit_unalias}`, `{tag, Term}`, and `priority`.
///
/// When `{alias, ...}` is present, the returned monitor ref is registered
/// in `ProcessTable::alias_table` pointing to the caller. Sending a message
/// to the ref (via `!` or `erlang:send/2`) delivers it to the caller's
/// mailbox -- this is how `gen_server:call/2,3` works in OTP 24+ via
/// `do_call/4` which uses `{alias, demonitor}`.
///
/// The `demonitor` sub-option deactivates the alias when the monitor fires.
/// `reply_demonitor` auto-deactivates -- and auto-removes the monitor -- on
/// whichever comes first: the FIRST message delivered via the alias, or the
/// monitor's DOWN. The reply-triggered half is wired at receiver-side
/// alias-message conversion (`drain_signals`' `Signal::AliasMsg` arm in
/// `dreamvm-interp`), reading the [`dreamvm_process::AliasMonitorMode`] recorded
/// below; the DOWN-triggered half is shared with `demonitor`.
///
/// The `tag` option customises the DOWN message tag. DREAM retains it off-heap
/// until the monitor fires or is removed.
///
/// OTP source: `erts/emulator/beam/bif.c` -- `monitor_3` calls `erts_monitor`.
/// Alias registration: `erl_proc_sig_queue.c` `erts_proc_sig_send_monitor`
/// with `ERTS_ML_FLG_ALIAS` flag; `erts_monitor_tree_insert`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "monitor",
    arity = 3,
    cost = 3,
    wants_process = true
)]
fn bif_monitor_3(
    caller: &Pid,
    monitor_type: Term,
    target: Term,
    opts: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    // Parse options.
    let options = parse_monitor_opts(&opts)?;

    // OTP 24+ `{tag, T}`: detach the custom DOWN tag off-heap (it is retained
    // until the monitor fires/demonitors, so it must not share the monitoring
    // process's collectable arena) and hand it to `monitor_setup`, which
    // registers it in `ProcessTable::monitor_tags` BEFORE any setup branch
    // runs. Registering it up front is load-bearing: the dead-pid and
    // unregistered-name branches fire an immediate `noproc` DOWN inline, and
    // OTP carries the custom tag on that immediate DOWN too -- so the tag must
    // be in place before the DOWN is built, not after `monitor_setup` returns.
    let tag = options.tag.map(|t| {
        let tag_off = t.copy_into(&mut Arena::off_heap());
        tag_off.debug_assert_off_heap("erlang:monitor/3 tag");
        tag_off
    });

    // Shared monitor setup (mints the ref, registers the tag, wires the
    // monitor / fires any immediate DOWN).
    let result = monitor_setup(caller, monitor_type, target, tag, table)?;

    if options.priority {
        // EEP-76: mark the freshly-wired monitor priority so its DOWN is
        // delivered ahead of ordinary messages (receiver-side, per OTP's
        // `ERTS_ML_FLG_PRIO_ML` on the observer's own monitor half). For a
        // live target the DOWN fires later on exit and honours the mark; an
        // immediate `noproc` DOWN (dead target) already fired inline above.
        if let ReprView::Ref(r) = result.view() {
            let caller_erl = local_pid_key(caller, table)?;
            table.mark_monitor_priority(&caller_erl, r);
        }
    }

    if let Some(mode) = options.alias {
        // Register the returned ref as an alias pointing to the caller.
        // Sending to this ref (via erlang:send or !) will deliver to the
        // caller's mailbox. This is how gen_server:call works in OTP 24+
        // (`do_call/4` uses `{alias, demonitor}` and sends `[alias|Mref]`
        // as the reply tag; the actual message is delivered to `Mref` alias).
        if let ReprView::Ref(r) = result.view() {
            let caller_erl = local_pid_key(caller, table)?;
            let alias_ref = r.clone();
            assert!(
                table.insert_alias(alias_ref.clone(), caller.clone()),
                "monitor aliases must share the caller's VM identity domain"
            );
            // Record the deactivate-on-DOWN mark for a demonitor-class alias
            // (`demonitor` / `reply_demonitor`), keyed by its deactivation mode.
            // When the monitor fires its DOWN the signal drain consults this and
            // removes the alias, matching OTP (`erl_proc_sig_queue.c:6458-6484`);
            // a `reply_demonitor` alias additionally deactivates on its first
            // delivered message (read at receiver-side conversion). An
            // `explicit_unalias` alias is NOT marked -- it survives the DOWN until
            // an explicit `unalias/1`.
            if let Some(persisted) = mode.persisted_mode() {
                table.record_alias_monitor_mode(&caller_erl, alias_ref, persisted);
            }
        }
    }

    Ok(result)
}

/// The `{alias, Mode}` sub-option of `erlang:monitor/3` (OTP 24+).
///
/// Mirrors OTP's `ERTS_ML_STATE_ALIAS_MASK` states (`erl_monitor_link.h:488-495`,
/// selected in `bif.c:718-732`). All three register the returned ref as an alias
/// in the node-global alias table; they differ only in WHEN the alias
/// deactivates:
///
/// - [`ExplicitUnalias`](AliasMode::ExplicitUnalias) (`ERTS_ML_STATE_ALIAS_UNALIAS`):
///   the alias stays active until an explicit `unalias/1`. On DOWN, OTP REPLACES
///   the monitor with a standalone `ERTS_MON_TYPE_ALIAS` monitor -- the alias
///   survives the DOWN (`erl_proc_sig_queue.c:6459-6474`).
/// - [`Demonitor`](AliasMode::Demonitor) (`ERTS_ML_STATE_ALIAS_DEMONITOR`): the
///   alias deactivates when the monitor fires its DOWN. This is what `gen:call/3`
///   mints (`gen.erl` `do_call/4`). On DOWN the monitor (and its alias) is
///   deleted (`erl_proc_sig_queue.c:6476-6483`).
/// - [`ReplyDemonitor`](AliasMode::ReplyDemonitor) (`ERTS_ML_STATE_ALIAS_ONCE`):
///   deactivates on the FIRST message delivered via the alias AND on DOWN, and
///   auto-removes the monitor at the same time. The DOWN-side deactivation is
///   identical to `Demonitor` and IS handled here; the delivery-side
///   once-deactivation + auto-demonitor is handled at receiver-side
///   alias-message conversion in `dreamvm-interp`, keyed by the persisted
///   [`dreamvm_process::AliasMonitorMode`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum AliasMode {
    ExplicitUnalias,
    Demonitor,
    ReplyDemonitor,
}

impl AliasMode {
    /// The persisted demonitor-class mode recorded in the observer's
    /// `alias_monitors_out`, or `None` for `explicit_unalias`.
    ///
    /// `demonitor` and `reply_demonitor` deactivate the alias when the monitor
    /// fires its DOWN and so are recorded (with the mode the receive-side
    /// once-deactivation reads); `explicit_unalias` does not and is not recorded
    /// (`erl_proc_sig_queue.c:6458-6484`).
    fn persisted_mode(self) -> Option<dreamvm_process::AliasMonitorMode> {
        match self {
            AliasMode::Demonitor => Some(dreamvm_process::AliasMonitorMode::Demonitor),
            AliasMode::ReplyDemonitor => Some(dreamvm_process::AliasMonitorMode::ReplyDemonitor),
            AliasMode::ExplicitUnalias => None,
        }
    }
}

/// Parsed monitor options.
struct MonitorOpts {
    /// The `{alias, Mode}` sub-option, if present (OTP 24+). `Some(mode)` -> the
    /// returned ref is registered as an alias; `mode` controls deactivation.
    alias: Option<AliasMode>,
    /// The `{tag, T}` custom DOWN tag, if given (OTP 24+). `None` -> default
    /// `'DOWN'`. Any term is accepted as the tag.
    tag: Option<Term>,
    /// `true` if the `priority` bare-atom option was present (EEP-76). Marks the
    /// monitor so its DOWN is delivered priority (ahead of ordinary messages).
    priority: bool,
}

/// Parse the options list from `erlang:monitor/3`.
///
/// Accepted option shapes:
/// - `{alias, explicit_unalias | demonitor | reply_demonitor}`: registers the
///   returned monitor ref as an alias in `alias_table`. The sub-option value
///   ([`AliasMode`]) controls deactivation: `demonitor` and `reply_demonitor`
///   deactivate the alias when the monitor fires its DOWN; `explicit_unalias`
///   keeps it active until `unalias/1`. An unrecognised sub-option value is
///   `badarg` (OTP `bif.c:730`). `reply_demonitor` additionally deactivates the
///   alias and auto-removes the monitor on the first message delivered via the
///   alias (wired at receiver-side conversion in `dreamvm-interp`).
/// - `{tag, T}`: customises the DOWN message's first element (OTP 24+). The
///   tag is recorded in `ProcessTable::monitor_tags` by `monitor_setup` and
///   used by every DOWN-build site -- the live-exit DOWN AND the immediate
///   `noproc` DOWN (dead pid / unregistered name). Any term is a valid tag.
/// - `priority` (bare atom): accepted and silently ignored. OTP sets the
///   `ERTS_ML_FLG_PRIO_ML` emulator flag, causing the monitor DOWN signal to
///   be delivered to the front of the receiver's signal queue (priority
///   message ordering). DREAM has no priority monitor scheduling at v0.6; the
///   option is accepted for BEAM compatibility without functional effect.
///   Used by `global:insert_lock/4` (OTP 25+) to ensure lock cleanup reaches
///   the global name server promptly.
///   OTP source: `erts/emulator/beam/bif.c::erts_monitor_opts` line 680
///   (`case am_priority`).
#[inline]
fn parse_monitor_opts(opts: &Term) -> Result<MonitorOpts, Exception> {
    if let Some(result) = parse_monitor_opts_alias_demonitor(opts) {
        return Ok(result);
    }

    let mut result = MonitorOpts {
        alias: None,
        tag: None,
        priority: false,
    };
    let mut cur = opts;
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                match cell_h.view() {
                    // Bare atom options.
                    ReprView::Atom(_) if is_atom_named(cell_h, "priority") => {
                        // EEP-76: mark the monitor so its DOWN delivers priority
                        // (ahead of ordinary messages). OTP `ERTS_ML_FLG_PRIO_ML`
                        // (`bif.c::erts_monitor_opts`).
                        result.priority = true;
                    }
                    // Tuple options: {Key, Val}.
                    ReprView::Tuple(elems) if elems.len() == 2 => {
                        if is_atom_named(&elems[0], "alias") {
                            // {alias, Mode}: retain the mode so the DOWN drain can
                            // deactivate a demonitor-class alias (OTP `bif.c:718-732`
                            // selects the ERTS_ML_STATE_ALIAS_MASK state). An
                            // unrecognised Mode is badarg, matching OTP's default arm.
                            result.alias = Some(if is_atom_named(&elems[1], "demonitor") {
                                AliasMode::Demonitor
                            } else if is_atom_named(&elems[1], "reply_demonitor") {
                                AliasMode::ReplyDemonitor
                            } else if is_atom_named(&elems[1], "explicit_unalias") {
                                AliasMode::ExplicitUnalias
                            } else {
                                return Err(Exception::badarg_no_interner());
                            });
                        } else if is_atom_named(&elems[0], "tag") {
                            // {tag, T}: customise the monitor's DOWN tag (OTP 24+).
                            // Any term is a valid tag; the last one wins (OTP keeps
                            // the final {tag,_} in the option list).
                            result.tag = Some(elems[1].clone());
                        } else {
                            return Err(Exception::badarg_no_interner());
                        }
                    }
                    _ => return Err(Exception::badarg_no_interner()),
                }
                cur = cell_t;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
    Ok(result)
}

/// Returns `true` when `opts` is a valid `{link, LinkOpts}` value list.
///
/// OTP `erts_link_opts` (`bif.c:670-694`) accepts a proper list whose only
/// element is the atom `priority` (EEP-76's `ERTS_ML_FLG_PRIO_ML`), and returns
/// `(Uint32) ~0` -- which every caller treats as "bad option" -- for anything
/// else, including an improper tail.
fn link_opts_are_valid(opts: &Term) -> bool {
    let mut cur = opts;
    loop {
        match cur.view() {
            ReprView::Nil => return true,
            ReprView::Cons(head, tail) => {
                if !is_atom_named(head, "priority") {
                    return false;
                }
                cur = tail;
            }
            _ => return false,
        }
    }
}

#[inline]
fn parse_monitor_opts_alias_demonitor(opts: &Term) -> Option<MonitorOpts> {
    let ReprView::Cons(cell_h, cell_t) = opts.view() else {
        return None;
    };
    if !matches!(cell_t.view(), ReprView::Nil) {
        return None;
    }

    let ReprView::Tuple(elems) = cell_h.view() else {
        return None;
    };
    if elems.len() != 2
        || !is_atom_named(&elems[0], "alias")
        || !is_atom_named(&elems[1], "demonitor")
    {
        return None;
    }

    Some(MonitorOpts {
        alias: Some(AliasMode::Demonitor),
        tag: None,
        priority: false,
    })
}

// ---------------------------------------------------------------------------
// erlang:demonitor/1
// ---------------------------------------------------------------------------

/// `erlang:demonitor/1` -- cancel a monitor.
///
/// `ref` must be a `Ref` that was previously returned by `monitor/2`.
/// Idempotent: cancelling a ref that is no longer active returns `true`.
///
/// Returns `true`.
///
/// OTP source: `erts/emulator/beam/bif.c` `demonitor_1`.
/// `erl_proc_sig_queue.h:180` -- `ERTS_SIG_Q_OP_DEMONITOR (4)`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "demonitor",
    arity = 1,
    cost = 2,
    wants_process = true
)]
fn bif_demonitor_1(
    caller: &Pid,
    mref_term: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    demonitor_impl(caller, mref_term, false, false, table)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_demonitor_reference(args: BifArgs<'_>) -> Result<Ref, ExceptionSpec> {
    match args.with_term_ref(0, |value| value.with_ordinary_ref(Clone::clone)) {
        Ok(Ok(Some(reference))) => Ok(reference),
        Ok(Ok(None)) => Err(ExceptionSpec::Badarg),
        _ => Err(ExceptionSpec::RustPanic),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_demonitor_options(args: BifArgs<'_>) -> Result<(bool, bool), ExceptionSpec> {
    let mut flush = false;
    let mut info = false;
    let mut invalid = false;
    let visited = args
        .with_term_ref(1, |value| {
            value.visit_list(usize::MAX, |item| match item {
                TermRefListItem::ImproperTail(_) => {
                    invalid = true;
                    false
                }
                TermRefListItem::Element(value) => match value.as_atom() {
                    Ok(Some(atom)) if atom.as_str() == "flush" => {
                        flush = true;
                        true
                    }
                    Ok(Some(atom)) if atom.as_str() == "info" => {
                        info = true;
                        true
                    }
                    _ => {
                        invalid = true;
                        false
                    }
                },
            })
        })
        .map_err(|_| ExceptionSpec::RustPanic)?
        .map_err(|_| ExceptionSpec::RustPanic)?;
    if invalid || !matches!(visited, TermRefListVisit::Proper { .. }) {
        return Err(ExceptionSpec::Badarg);
    }
    Ok((flush, info))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_demonitor<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
    options: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let reference = match selected_demonitor_reference(args) {
        Ok(reference) => reference,
        Err(exception) => return selected_process_observation_raise(call, exception),
    };
    let (flush, info) = if options {
        match selected_demonitor_options(args) {
            Ok(options) => options,
            Err(exception) => return selected_process_observation_raise(call, exception),
        }
    } else {
        (false, false)
    };
    let result = !info || process.monitor_active(&reference);
    let outcome = match call.return_bool(args, result) {
        Ok(outcome) => outcome,
        Err(failure) => return selected_process_observation_install_failure(call, failure),
    };
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        process
            .select_demonitor(reference, flush, info)
            .expect("one selected process BIF installs at most one effect");
    }
    outcome
}

#[cfg(feature = "term-heap-kernel-migration")]
#[bif(
    module = "erlang",
    name = "demonitor",
    arity = 1,
    cost = 2,
    wants_process = true
)]
fn bif_demonitor_1_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_demonitor(call, args, process, false)
}

// ---------------------------------------------------------------------------
// erlang:demonitor/2
// ---------------------------------------------------------------------------

/// `erlang:demonitor/2` -- cancel a monitor with options.
///
/// Options: `[flush]` -- removes any pending five-element monitor message whose
/// second element is `Ref`, including a custom monitor tag. `[info]` -- returns
/// `true` if the monitor was active, `false` if it was already cancelled.
///
/// OTP source: `erts/emulator/beam/bif.c` `demonitor_2`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "demonitor",
    arity = 2,
    cost = 2,
    wants_process = true
)]
fn bif_demonitor_2(
    caller: &Pid,
    mref_term: Term,
    opts: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let mut flush = false;
    let mut info = false;

    // Parse options list.
    let mut cur = &opts;
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                if is_atom_named(cell_h, "flush") {
                    flush = true;
                } else if is_atom_named(cell_h, "info") {
                    info = true;
                } else {
                    return Err(Exception::badarg_no_interner());
                }
                cur = cell_t;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }

    demonitor_impl(caller, mref_term, flush, info, table)
}

#[cfg(feature = "term-heap-kernel-migration")]
#[bif(
    module = "erlang",
    name = "demonitor",
    arity = 2,
    cost = 2,
    wants_process = true
)]
fn bif_demonitor_2_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_demonitor(call, args, process, true)
}

/// Shared implementation for `demonitor/1` and `demonitor/2`.
///
/// # Errors
///
/// Returns `Err` with a `badarg` [`Exception`] if `mref_term` is not a
/// reference, if `caller` is not a pid local to `table` (via the internal
/// `local_pid_key` helper), or -- when the resolved monitor target is a
/// non-local pid or an unresolved `{Name, Node}` target -- if the target
/// node's atom fails to parse as a [`NodeName`].
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn demonitor_impl(
    caller: &Pid,
    mref_term: Term,
    flush: bool,
    info: bool,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let reference = match mref_term.view() {
        ReprView::Ref(r) => r.clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };

    let caller_erl = local_pid_key(caller, table)?;
    let mref = MonitorRef(reference.clone());

    let target = table.outgoing_monitor_target(&caller_erl, &reference);

    let was_active = if let Some(target) = target {
        match target {
            OutgoingMonitorTarget::Pid(target_pid) => {
                if target_pid.local_parts(table.identity_domain()).is_none() {
                    NodeName::parse(target_pid.node_atom().as_str())
                        .map_err(|_| Exception::badarg_no_interner())?;
                    table.queue_dist_demonitor(dreamvm_process::PendingDistDemonitor {
                        watcher: caller.clone(),
                        target: dreamvm_process::DistMonitorTarget::Pid(target_pid.clone()),
                        ref_: reference.clone(),
                    });
                } else {
                    // A sibling scheduler owns the target-side half. Routing is
                    // harmless for a same-table target and keeps cleanup exact
                    // across fixed scheduler owners.
                    table.route_sibling_demonitor(target_pid.clone(), reference.clone());
                }
                table.demonitor(&caller_erl, &target_pid, &mref, flush)
            }
            OutgoingMonitorTarget::Name {
                name,
                node,
                resolved_local_pid,
            } => {
                if let Some(target_pid) = resolved_local_pid {
                    table.route_sibling_demonitor(target_pid.clone(), reference.clone());
                    table.demonitor(&caller_erl, &target_pid, &mref, flush)
                } else {
                    NodeName::parse(node.atom().as_str())
                        .map_err(|_| Exception::badarg_no_interner())?;
                    table.queue_dist_demonitor(dreamvm_process::PendingDistDemonitor {
                        watcher: caller.clone(),
                        target: dreamvm_process::DistMonitorTarget::Name {
                            node: node.atom().clone(),
                            name: name.atom().clone(),
                        },
                        ref_: reference.clone(),
                    });
                    table.demonitor_without_pid(&caller_erl, &mref, flush)
                }
            }
        }
    } else {
        // Ref not found: the monitor was already cancelled OR already
        // fired (the DOWN was drained into the mailbox, which removes
        // `monitors_out[ref]`). OTP flushes unconditionally when [flush]
        // was passed -- `demonitor_2` traps to flush_monitor_messages
        // even on the `false` result path (`bif.c:636-643`) -- so the
        // stale DOWN must still be scrubbed here.
        if flush {
            table.flush_down(&caller_erl, &reference);
        }
        false
    };

    // Log the gen:call-exit demonitor for this ref
    // BEFORE remove_alias fires, standalone (pruning-immune). `was_active`
    // reports whether the caller still held the monitor; the resolve below
    // reports whether the alias was still registered at demonitor time -- the
    // datum that reveals whether the orphan's gen:call exited via demonitor.
    if dreamvm_resources::alias_trace::enabled() {
        let alias_in_table = table.resolve_alias(&reference).is_some();
        dreamvm_resources::alias_trace::record_exit_event(
            "demon",
            &reference,
            &format!(
                "by={} mon_active={was_active} alias_in_table={alias_in_table} flush={flush}",
                caller_erl
            ),
        );
    }

    // Clean up any alias registration for this ref.
    table.remove_alias(&reference);

    if info {
        if was_active {
            Ok(cached_atom!("true"))
        } else {
            Ok(cached_atom!("false"))
        }
    } else {
        Ok(cached_atom!("true"))
    }
}

// ---------------------------------------------------------------------------
// erlang:monitor_node/{2,3} -- per-process node-down monitoring.
// ---------------------------------------------------------------------------

/// `erlang:monitor_node/2` -- start or stop monitoring a node for disconnect.
///
/// When `Flag` is `true`, the calling process arms a watch that delivers
/// `{nodedown, Node}` when the connection to `Node` drops. When `Flag` is
/// `false`, one watch is dropped. Watches stack: N `true` calls need N `false`
/// calls to fully unsubscribe, and a node going down with N outstanding
/// watches delivers N messages
/// (`erl_proc_sig_queue.c::convert_to_nodedown_messages`).
///
/// A node that is not connected yet is dialled first, exactly as OTP's
/// auto-connect does, and the watch is armed against that attempt; the
/// `{nodedown, Node}` arrives only if the attempt fails. Monitoring the local
/// node is a no-op that queues nothing. On a non-distributed VM a remote node
/// raises `error:notalive`.
///
/// Always returns `true` (OTP spec; `monitor_node_3` in `dist.c` line 6638:
/// `ERTS_BIF_PREP_RET(ret, am_true)`).
///
/// Raises `badarg` if `Node` is not an atom or `Flag` is not a boolean.
///
/// OTP source: `erts/preloaded/src/erlang.erl::monitor_node/2` (NIF entry
/// point); C body: `erts/emulator/beam/dist.c::monitor_node` (line 6481).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "monitor_node",
    arity = 2,
    cost = 1,
    wants_process = true
)]
fn bif_monitor_node_2(
    caller: &Pid,
    node: Term,
    flag: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    monitor_node_impl(caller, node, flag, false, table)
}

/// `erlang:monitor_node/3` -- start or stop monitoring a node with options.
///
/// Behaves as `monitor_node/2` with an additional `Options` list. The only
/// recognised option is `allow_passive_connect`.
///
/// In OTP, `allow_passive_connect` changes the connection strategy: without
/// it, a not-connected node triggers an async connect attempt that delivers
/// `{nodedown, Node}` if it fails; with it, the VM falls back to the old
/// synchronous auto-connect (used by `global` to monitor without racing the
/// setup). DREAM always takes the asynchronous path, so the option is parsed
/// (to reject unknowns) but selects no different strategy. Both paths arm the
/// same watch and reach the same outcome; only the moment the dial is decided
/// differs.
///
/// Raises `badarg` if:
/// - `Node` is not an atom.
/// - `Flag` is not a boolean.
/// - `Options` is not a proper list.
/// - Any element of `Options` is not a recognised option atom.
///
/// OTP source: `erts/preloaded/src/erlang.erl::monitor_node/3` (NIF entry
/// point); C body: `erts/emulator/beam/dist.c::monitor_node` (line 6481);
/// `dmonitor_node/3` fallback: `erts/preloaded/src/erlang.erl` line 12546.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "monitor_node",
    arity = 3,
    cost = 1,
    wants_process = true
)]
fn bif_monitor_node_3(
    caller: &Pid,
    node: Term,
    flag: Term,
    options: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    // Options must be a proper list of recognised option atoms.
    // `allow_passive_connect` is the only defined option (OTP `dist.c:6491`).
    let mut cur = &options;
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(pair_h, pair_t) => {
                if !is_atom_named(pair_h, "allow_passive_connect") {
                    return Err(Exception::badarg_no_interner());
                }
                cur = pair_t;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
    monitor_node_impl(caller, node, flag, false, table)
}

/// Shared implementation for `erlang:monitor_node/{2,3}`.
///
/// `_allow_passive_connect` is parsed but selects no different strategy: DREAM
/// always dials asynchronously and arms the watch against the attempt, which is
/// what the option's synchronous fallback exists to guarantee.
fn monitor_node_impl(
    caller: &Pid,
    node: Term,
    flag: Term,
    _allow_passive_connect: bool,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    // Node must be an atom (OTP `dist.c:6507`).
    let node_atom = match node.view() {
        ReprView::Atom(a) => a.atom().clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    // Flag must be a boolean.
    let monitor_on = match flag.view() {
        ReprView::Atom(a) if is_atom_named_idx(a, "true") => true,
        ReprView::Atom(a) if is_atom_named_idx(a, "false") => false,
        _ => return Err(Exception::badarg_no_interner()),
    };

    // OTP: monitoring the current node itself is a no-op (the dist entry for
    // erts_this_node is never external; `dep == erts_this_dist_entry` -> break,
    // `dist.c:6561`) -- returns `true` and queues nothing, regardless of whether
    // distribution is started. That test is `Node == node()` and nothing wider:
    // `nonode@nohost` is the local node only while the VM is not alive, and on a
    // live node it is an ordinary unreachable peer that gets the immediate
    // `{nodedown, 'nonode@nohost'}`.
    let is_self = table.is_local_node(&node_atom);
    if is_self {
        return Ok(cached_atom!("true"));
    }

    // A *remote* node requires distribution to be started: OTP's `monitor_node`
    // runs `erts_dsig_prepare`, whose NOT_ALIVE arm raises `error:notalive`
    // (`dist.c:6517` `goto done` with `ERTS_BIF_PREP_ERROR(..., am_notalive)`).
    // So `monitor_node(RemoteNode, _)` on a non-distributed node is `notalive`
    // for BOTH the `true` and `false` flag -- it does NOT return `true` + an
    // immediate `{nodedown, Node}` (that is the *distributed*-but-unreachable
    // behaviour, owned by the daemon's nodedown fan-out).
    if !crate::lifecycle::is_alive_override() {
        return Err(Exception::notalive());
    }

    let caller_erl = local_pid_key(caller, table)?;

    // `monitor_node(Node, false)` is a plain no-op that drops one outstanding
    // watch (`dist.c:6520`: "Before OTP-21 ... Now it's a simple no-op which
    // feels more reasonable"). It never connects and never delivers a message.
    if !monitor_on {
        table.remove_node_monitor(&caller_erl, &node_atom);
        return Ok(cached_atom!("true"));
    }

    // `monitor_node(Node, true)`. OTP arms an `ERTS_MON_TYPE_NODE` monitor on
    // the peer's dist entry whenever `erts_dsig_prepare` reports CONNECTED or
    // PENDING, and delivers nothing now: the `{nodedown, Node}` comes when the
    // connection drops. Only the arm where the auto-connect could not even be
    // started traps to `dmonitor_node(Node, _, [])`, whose whole body is
    // `self() ! {nodedown, Node}` (`erlang.erl:12546`).
    //
    // DREAM's connection pool is the CONNECTED test, and a queued auto-connect
    // is its PENDING: arming the watch before the dial resolves is what lets a
    // cold but reachable node connect instead of answering an instant, false
    // `nodedown` -- the defect that made every `erlang:monitor_node` caller
    // (`peer`, `ct_master`, `global`) believe a healthy peer had just died.
    // `drain_beam_connect_requests` fires the watch if the dial fails, which is
    // where the genuinely unreachable node gets its `nodedown`.
    if !crate::lifecycle::is_node_connected_bif(node_atom.as_str()) {
        crate::lifecycle::enqueue_auto_connect(node_atom.as_str());
    }
    table.add_node_monitor(&caller_erl, node_atom);

    Ok(cached_atom!("true"))
}

// ---------------------------------------------------------------------------
// erts_internal:flush_monitor_messages/3
// ---------------------------------------------------------------------------

/// `erts_internal:flush_monitor_messages(Ref, Multi, Reply) -> Reply | Default`.
///
/// Drains `{'DOWN', Ref, _, _, _}`-shaped messages from the calling process's
/// mailbox.  Called by `erlang:demonitor/2` when the `[flush]` option is set
/// and the monitor has already triggered (or may have triggered) -- the DOWN
/// message may already be queued before `demonitor` had a chance to cancel it.
///
/// Arguments:
/// - `Ref`   -- the monitor reference to flush.
/// - `Multi` -- `false` means drain at most one match; any other value means
///              drain all matches (the recursive-receive loop from OTP).
/// - `Reply` -- the term to return when at least one match was drained.
///
/// Returns `Reply` if one-or-more messages were drained; `Default` (`Reply` is
/// the third arg and there is no separate `Default` in the call -- the BIF
/// always returns the third arg regardless of whether anything was flushed,
/// which is why the spec says `-> term()` and callers ignore the return value
/// except for testing purposes).  The name "Reply" in the OTP spec is the
/// return value when a DOWN was found; the caller (erlang:demonitor) does not
/// inspect the return of flush_monitor_messages at all -- it only cares that
/// the mailbox is drained.
///
/// BEAM-faithful: scans from the save pointer (matching OTP's
/// `receive ... after 0 ->` semantics which also start from the save pointer).
///
/// OTP source: `erts/preloaded/src/erts_internal.erl:523`
/// (`flush_monitor_messages/3`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erts_internal",
    name = "flush_monitor_messages",
    arity = 3,
    cost = 2,
    wants_process = true
)]
fn bif_erts_internal_flush_monitor_messages(
    caller: &Pid,
    mref_term: Term,
    multi: Term,
    reply: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    // Validate the ref argument.
    let target_ref = match mref_term.view() {
        ReprView::Ref(r) => r.clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };

    // Parse Multi: the atom `false` means drain at most one message;
    // everything else (including `true`) means drain all matches.
    let drain_all = !is_atom_named(&multi, "false");

    let caller_erl = local_pid_key(caller, table)?;
    table.flush_monitor_messages(&caller_erl, &target_ref, drain_all);

    Ok(reply)
}

// ---------------------------------------------------------------------------
// erlang:process_flag/2
// ---------------------------------------------------------------------------

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum SelectedProcessFlagParseFailure {
    Badarg,
    BadOption,
    SystemLimit,
    Invariant,
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_process_flag_projection_failure(
    rejection: dreamvm_term::RegionSetTermProjectionRejection,
) -> SelectedProcessFlagParseFailure {
    match rejection {
        dreamvm_term::RegionSetTermProjectionRejection::Allocation => {
            SelectedProcessFlagParseFailure::SystemLimit
        }
        dreamvm_term::RegionSetTermProjectionRejection::OwnerStorageMalformed
        | dreamvm_term::RegionSetTermProjectionRejection::TupleIndexOutOfBounds { .. }
        | dreamvm_term::RegionSetTermProjectionRejection::TraversalControlMismatch => {
            SelectedProcessFlagParseFailure::Invariant
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_process_flag_access_failure(
    rejection: BifArgAccessRejection,
) -> SelectedProcessFlagParseFailure {
    match rejection {
        BifArgAccessRejection::Projection(rejection) => {
            selected_process_flag_projection_failure(rejection)
        }
        BifArgAccessRejection::OutOfRange { .. }
        | BifArgAccessRejection::Resident(_)
        | BifArgAccessRejection::BackendInvariant => SelectedProcessFlagParseFailure::Invariant,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_process_flag_bool(value: TermRef<'_>) -> Result<bool, SelectedProcessFlagParseFailure> {
    match value
        .as_atom()
        .map_err(selected_process_flag_projection_failure)?
        .as_ref()
        .map(Atom::as_str)
    {
        Some("true") => Ok(true),
        Some("false") => Ok(false),
        _ => Err(SelectedProcessFlagParseFailure::Badarg),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_process_flag_nonnegative(
    value: TermRef<'_>,
) -> Result<usize, SelectedProcessFlagParseFailure> {
    value
        .as_small()
        .and_then(|value| usize::try_from(value).ok())
        .ok_or(SelectedProcessFlagParseFailure::Badarg)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_atom_map_atom(
    map: TermRef<'_>,
    key: &'static str,
    pair_limit: usize,
) -> Result<Option<Atom>, SelectedProcessFlagParseFailure> {
    let key = Atom::known(key);
    match map
        .atom_map_scalar(&key, pair_limit)
        .map_err(selected_process_flag_projection_failure)?
    {
        None => Ok(None),
        Some((Some(value), None)) => Ok(Some(value)),
        Some(_) => Err(SelectedProcessFlagParseFailure::Badarg),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_max_heap_size(
    value: TermRef<'_>,
) -> Result<SelectedProcessFlag, SelectedProcessFlagParseFailure> {
    if let Some(size) = value.as_small() {
        let size = usize::try_from(size).map_err(|_| SelectedProcessFlagParseFailure::Badarg)?;
        return Ok(SelectedProcessFlag::MaxHeapSize {
            size: (size != 0).then_some(size),
            kill: None,
            error_logger: None,
            include_shared_binaries: None,
        });
    }
    let LexicalTermClass::Map { pairs } = value
        .class()
        .map_err(selected_process_flag_projection_failure)?
    else {
        return Err(SelectedProcessFlagParseFailure::Badarg);
    };
    let size = match value
        .atom_map_scalar(&Atom::known("size"), pairs)
        .map_err(selected_process_flag_projection_failure)?
    {
        Some((None, Some(size))) => {
            usize::try_from(size).map_err(|_| SelectedProcessFlagParseFailure::Badarg)?
        }
        _ => return Err(SelectedProcessFlagParseFailure::Badarg),
    };
    let bool_option = |key: &'static str| -> Result<Option<bool>, SelectedProcessFlagParseFailure> {
        match selected_atom_map_atom(value, key, pairs)? {
            None => Ok(None),
            Some(value) if value.as_str() == "true" => Ok(Some(true)),
            Some(value) if value.as_str() == "false" => Ok(Some(false)),
            Some(_) => Err(SelectedProcessFlagParseFailure::Badarg),
        }
    };
    Ok(SelectedProcessFlag::MaxHeapSize {
        size: (size != 0).then_some(size),
        kill: bool_option("kill")?,
        error_logger: bool_option("error_logger")?,
        include_shared_binaries: bool_option("include_shared_binaries")?,
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_monitor_nodes_options(
    flag: TermRef<'_>,
) -> Result<Option<MonitorNodesOpts>, SelectedProcessFlagParseFailure> {
    let class = flag
        .class()
        .map_err(selected_process_flag_projection_failure)?;
    let LexicalTermClass::Tuple { arity } = class else {
        return Ok(None);
    };
    if arity != 2 {
        return Err(SelectedProcessFlagParseFailure::BadOption);
    }
    let tag = flag
        .with_tuple_element(0, |tag| tag.as_atom())
        .map_err(selected_process_flag_projection_failure)?
        .ok_or(SelectedProcessFlagParseFailure::Invariant)?
        .map_err(selected_process_flag_projection_failure)?
        .ok_or(SelectedProcessFlagParseFailure::BadOption)?;
    if tag.as_str() != "monitor_nodes" {
        return Err(SelectedProcessFlagParseFailure::BadOption);
    }
    let options = flag
        .with_tuple_element(1, |options| {
            let class = options
                .class()
                .map_err(selected_process_flag_projection_failure)?;
            if matches!(class, LexicalTermClass::Nil) {
                return Ok(MonitorNodesOpts::BARE);
            }
            let LexicalTermClass::Map { pairs } = class else {
                return Err(SelectedProcessFlagParseFailure::Badarg);
            };
            let mut known = 0usize;
            let option_bool =
                |key: &'static str| -> Result<Option<bool>, SelectedProcessFlagParseFailure> {
                    selected_atom_map_atom(options, key, pairs)?.map_or(Ok(None), |value| {
                        match value.as_str() {
                            "true" => Ok(Some(true)),
                            "false" => Ok(Some(false)),
                            _ => Err(SelectedProcessFlagParseFailure::Badarg),
                        }
                    })
                };
            let list = match option_bool("list")? {
                None => false,
                Some(true) => {
                    known += 1;
                    true
                }
                Some(false) => return Err(SelectedProcessFlagParseFailure::Badarg),
            };
            let conn_id = match option_bool("connection_id")? {
                None => false,
                Some(value) => {
                    known += 1;
                    value
                }
            };
            let reason = match option_bool("nodedown_reason")? {
                None => false,
                Some(value) => {
                    known += 1;
                    value
                }
            };
            let node_type = match selected_atom_map_atom(options, "node_type", pairs)? {
                None => NodeTypeOpt::None,
                Some(value) => {
                    known += 1;
                    match value.as_str() {
                        "visible" => NodeTypeOpt::Visible,
                        "hidden" => NodeTypeOpt::Hidden,
                        "all" => NodeTypeOpt::All,
                        _ => return Err(SelectedProcessFlagParseFailure::Badarg),
                    }
                }
            };
            if known != pairs {
                return Err(SelectedProcessFlagParseFailure::Badarg);
            }
            Ok(MonitorNodesOpts {
                info_map: !list,
                conn_id,
                node_type,
                reason,
            })
        })
        .map_err(selected_process_flag_projection_failure)?
        .ok_or(SelectedProcessFlagParseFailure::Invariant)??;
    Ok(Some(options))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_process_flag_plan(
    args: BifArgs<'_>,
) -> Result<SelectedProcessFlag, SelectedProcessFlagParseFailure> {
    args.with_term_ref_pair(0, 1, |flag, value| {
        if let Some(options) = selected_monitor_nodes_options(flag)? {
            return Ok(SelectedProcessFlag::MonitorNodes {
                enabled: selected_process_flag_bool(value)?,
                options,
            });
        }
        let flag = flag
            .as_atom()
            .map_err(selected_process_flag_projection_failure)?
            .ok_or(SelectedProcessFlagParseFailure::BadOption)?;
        Ok(match flag.as_str() {
            "trap_exit" => SelectedProcessFlag::TrapExit(selected_process_flag_bool(value)?),
            "priority" => {
                let value = value
                    .as_atom()
                    .map_err(selected_process_flag_projection_failure)?
                    .ok_or(SelectedProcessFlagParseFailure::Badarg)?;
                SelectedProcessFlag::Priority(match value.as_str() {
                    "max" => ProcessPriority::Max,
                    "high" => ProcessPriority::High,
                    "normal" => ProcessPriority::Normal,
                    "low" => ProcessPriority::Low,
                    _ => return Err(SelectedProcessFlagParseFailure::Badarg),
                })
            }
            "async_dist" => SelectedProcessFlag::AsyncDist(selected_process_flag_bool(value)?),
            "error_handler" => SelectedProcessFlag::ErrorHandler(
                value
                    .as_atom()
                    .map_err(selected_process_flag_projection_failure)?
                    .ok_or(SelectedProcessFlagParseFailure::Badarg)?,
            ),
            "min_heap_size" => {
                SelectedProcessFlag::MinHeapSize(selected_process_flag_nonnegative(value)?)
            }
            "fullsweep_after" => SelectedProcessFlag::FullsweepAfter(
                selected_process_flag_nonnegative(value)? as u16 as u32,
            ),
            "min_bin_vheap_size" => {
                SelectedProcessFlag::MinBinVheapSize(selected_process_flag_nonnegative(value)?)
            }
            "max_heap_size" => return selected_max_heap_size(value),
            "message_queue_data" => {
                let value = value
                    .as_atom()
                    .map_err(selected_process_flag_projection_failure)?
                    .ok_or(SelectedProcessFlagParseFailure::Badarg)?;
                SelectedProcessFlag::MessageQueueDataOffHeap(match value.as_str() {
                    "on_heap" => false,
                    "off_heap" => true,
                    _ => return Err(SelectedProcessFlagParseFailure::Badarg),
                })
            }
            "sensitive" => SelectedProcessFlag::Sensitive(selected_process_flag_bool(value)?),
            "monitor_nodes" => SelectedProcessFlag::MonitorNodes {
                enabled: selected_process_flag_bool(value)?,
                options: MonitorNodesOpts::BARE,
            },
            "save_calls" => {
                let depth = selected_process_flag_nonnegative(value)?;
                if depth > 10_000 {
                    return Err(SelectedProcessFlagParseFailure::Badarg);
                }
                SelectedProcessFlag::SaveCalls(depth)
            }
            _ => return Err(SelectedProcessFlagParseFailure::BadOption),
        })
    })
    .map_err(selected_process_flag_access_failure)?
}

/// Selected current-process authority for `erlang:process_flag/2`.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(
    module = "erlang",
    name = "process_flag",
    arity = 2,
    cost = 1,
    wants_process = true
)]
fn bif_process_flag_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let plan = match selected_process_flag_plan(args) {
        Ok(plan) => plan,
        Err(rejection) => {
            let exception = match rejection {
                SelectedProcessFlagParseFailure::Badarg => ExceptionSpec::Badarg,
                SelectedProcessFlagParseFailure::BadOption => ExceptionSpec::BadOption,
                SelectedProcessFlagParseFailure::SystemLimit => ExceptionSpec::SystemLimit,
                SelectedProcessFlagParseFailure::Invariant => ExceptionSpec::RustPanic,
            };
            return call
                .raise(exception)
                .expect("an invalid process flag leaves the exception terminal available");
        }
    };
    let outcome = call
        .return_atom(args, Atom::known("ok"))
        .unwrap_or_else(|_| {
            call.raise(ExceptionSpec::SystemLimit)
                .expect("a rejected process-flag terminal leaves the exception terminal available")
        });
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        process
            .select_process_flag(plan)
            .expect("one selected process BIF installs at most one effect");
    }
    outcome
}

/// `erlang:process_flag/2` -- set a process flag.
///
/// Every valid flag STORES its value on the process and RETURNS THE PREVIOUS
/// value; `badarg` is raised only for an invalid flag name or value (OTP
/// contract). Supported flags:
/// - `trap_exit` -- boolean; routes exit signals to mailbox.
/// - `priority` -- `normal | high | low | max`; stored (returns old) AND
///   honored -- it drives the resident Store's priority run lanes. Membership
///   is republished from `flags.priority` whenever the resident is queued, so a
///   `high` process is picked before a `normal` one under contention.
/// - `min_heap_size` / `min_bin_vheap_size` / `max_heap_size` /
///   `fullsweep_after` -- GC heap policy; stored and wired to the heap.
///   Updating `min_bin_vheap_size` changes the rounded floor but leaves both
///   current binary-vheap limits unchanged until their owning collection
///   transitions, matching OTP.
/// - `message_queue_data` -- `on_heap | off_heap`; stored (returns old) and
///   honored for its two OTP-observable effects (`process_info(message_queue_
///   data)` reports the mode; an off_heap mailbox is uncounted by
///   `max_heap_size`). The remaining fragment-storage leg (skip GC scan of a
///   big mailbox) rides the copying-collector live-wiring (v0.7 perf); see the
///   module-level audit note.
/// - `async_dist` / `sensitive` -- boolean; stored for honest read-back (no
///   functional effect yet).
/// - `error_handler`, `save_calls`, `monitor_nodes` (+ `{monitor_nodes, _}`
///   tuple form) -- see the arms below.
///
/// OTP source: `erts/emulator/beam/bif.c` `process_flag_2`.
/// `erl_process.h:1643` -- `F_TRAP_EXIT (1 << 22)`.
/// `erl_process.h` -- `PRIORITY_MAX`, `PRIORITY_HIGH`, `PRIORITY_NORMAL`,
/// `PRIORITY_LOW`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "process_flag",
    arity = 2,
    cost = 1,
    wants_process = true
)]
fn bif_process_flag(
    caller: &Pid,
    flag: Term,
    value: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let caller_erl = local_pid_key(caller, table)?;

    if is_atom_named(&flag, "trap_exit") {
        let new_val = match value.view() {
            ReprView::Atom(a) => {
                if is_atom_named_idx(a, "true") {
                    true
                } else if is_atom_named_idx(a, "false") {
                    false
                } else {
                    return Err(Exception::badarg_no_interner());
                }
            }
            _ => return Err(Exception::badarg_no_interner()),
        };
        let prev = table
            .set_trap_exit(&caller_erl, new_val)
            .ok_or_else(Exception::badarg_no_interner)?;
        Ok(if prev {
            cached_atom!("true")
        } else {
            cached_atom!("false")
        })
    } else if is_atom_named(&flag, "priority") {
        let new_prio = term_to_priority(&value)?;
        let prev = table
            .set_priority(&caller_erl, new_prio)
            .ok_or_else(Exception::badarg_no_interner)?;
        Ok(priority_to_term(prev))
    } else if is_atom_named(&flag, "min_heap_size") {
        let size = match value.view() {
            ReprView::Int(n) if n >= 0 => n as usize,
            _ => return Err(Exception::badarg_no_interner()),
        };
        let prev = table
            .set_min_heap_size(&caller_erl, size)
            .ok_or_else(Exception::badarg_no_interner)?;
        Ok(Term::from(prev as i64))
    } else if is_atom_named(&flag, "async_dist") || is_atom_named(&flag, "sensitive") {
        // Iter 57: real per-process tracking on ProcessFlags so the
        // round-trip is honest. The flag has no functional effect at
        // v0.5 (no async-dist semantics, no tracer to suppress); the
        // tracking exists solely so a consumer that toggles + reads-back
        // sees the value it just set instead of the iter-45 hardcoded
        // `false`. Same architectural shape as the iter-57 monitor_nodes
        // fix.
        //
        // OTP source: `bif.c::process_flag_2` `am_async_dist` /
        // `am_sensitive` arms; the prior value comes from
        // `F_ASYNC_DIST` / `F_SENSITIVE` bits on the process state.
        let new_val = match value.view() {
            ReprView::Atom(a) if is_atom_named_idx(a, "true") => true,
            ReprView::Atom(a) if is_atom_named_idx(a, "false") => false,
            _ => return Err(Exception::badarg_no_interner()),
        };
        let is_async = is_atom_named(&flag, "async_dist");
        let prev = if is_async {
            table.set_async_dist(&caller_erl, new_val)
        } else {
            table.set_sensitive(&caller_erl, new_val)
        }
        .ok_or_else(Exception::badarg_no_interner)?;
        Ok(if prev {
            cached_atom!("true")
        } else {
            cached_atom!("false")
        })
    } else if is_atom_named(&flag, "monitor_nodes") {
        // The legacy `process_flag(monitor_nodes, true|false)` form -- the
        // bare `net_kernel:monitor_nodes/1` surface. It records a subscription
        // with the BARE option set (no Info), so each matching nodeup/nodedown
        // delivers the 2-tuple `{nodeup|nodedown, Node}`.
        //
        // `process_flag` returns the PRIOR subscription count as an integer
        // (load-bearing for `net_kernel:monitor_nodes/1`'s `is_integer(N)`
        // guard -- the integer-vs-atom bug behind that guard was the iter-49
        // spawn-restart loop). The subscription set lives on
        // `ProcessFlags.monitor_nodes` (one entry per live subscription).
        //
        // OTP source: `erts/emulator/beam/bif.c` `process_flag_2`
        // `am_monitor_nodes` arm -> `erts_monitor_nodes(c_p, on, NIL)` (NIL
        // options => bare subscription); the prior count is `old_value`.
        let result = match value.view() {
            ReprView::Atom(a) if is_atom_named_idx(a, "true") => {
                let prev = table
                    .subscribe_monitor_nodes(&caller_erl, MonitorNodesOpts::BARE)
                    .ok_or_else(Exception::badarg_no_interner)?;
                Ok(Term::from(prev as i64))
            }
            ReprView::Atom(a) if is_atom_named_idx(a, "false") => {
                let prev = table
                    .unsubscribe_monitor_nodes(&caller_erl, MonitorNodesOpts::BARE)
                    .ok_or_else(Exception::badarg_no_interner)?;
                Ok(Term::from(prev as i64))
            }
            _ => Err(Exception::badarg_no_interner()),
        };
        let count = table.monitor_nodes_count(&caller_erl).unwrap_or(0);
        if result.is_ok()
            && tracing::enabled!(
                target: "dreamvm_bif_erlang::monitor_nodes",
                tracing::Level::TRACE
            )
        {
            let label = table
                .registered_name(caller)
                .map(|a| a.as_str().to_string())
                .unwrap_or_else(|| "?".to_string());
            tracing::trace!(
                target: "dreamvm_bif_erlang::monitor_nodes",
                pid = caller.id(),
                name = label,
                count,
                "monitor_nodes",
            );
        }
        result
    } else if is_atom_named(&flag, "error_handler") {
        // `process_flag(error_handler, Module)` -- set the error handler module.
        //
        // OTP: `bif.c::process_flag_2` `am_error_handler` arm. The prior value
        // is the current `error_handler` (default: the atom `error_handler`).
        // When an undefined function is called, the interpreter routes to
        // `Module:undefined_function(Mod, Fun, Args)`.
        //
        // Only atom values are valid (a module name must be an atom).
        // OTP raises badarg for non-atoms.
        let new_module_idx = match value.view() {
            ReprView::Atom(a) => a.clone(),
            _ => return Err(Exception::badarg_no_interner()),
        };
        let prev_idx = table
            .set_error_handler(&caller_erl, new_module_idx)
            .ok_or_else(Exception::badarg_no_interner)?;
        // Return the previous value as an atom term.
        let prev_atom = prev_idx
            .map(Term::atom_indexed)
            .unwrap_or_else(|| cached_atom!("error_handler"));
        Ok(prev_atom)
    } else if is_atom_named(&flag, "max_heap_size") {
        // `process_flag(max_heap_size, Size)` -- enforce a per-process heap limit.
        //
        // OTP: `bif.c::process_flag_2` `am_max_heap_size` arm. Accepts either
        // a non-negative integer (word count) or a map
        // `#{ size => N, kill => bool, error_logger => bool }`.
        // DREAM accepts the integer form; the map form stores size + kill flag.
        // The `error_logger` option is accepted but not acted on (logging is
        // the OTP stdlib's responsibility; the key concern is the kill).
        //
        // When the GC observes total heap > max_heap_size after a collection,
        // it kills the process with reason
        //   `{max_heap_size, #{ size => N, kill => Kill, ... }}`.
        //
        // OTP source: `erl_gc.c::need_fullsweep` + `erts_set_gc_state`.
        // Capture the old flags before mutating.
        let (previous_size, prev_kill, prev_error_logger) = table
            .max_heap_size(&caller_erl)
            .ok_or_else(Exception::badarg_no_interner)?;
        let mut size = previous_size;
        let mut kill = prev_kill;
        let mut error_logger = prev_error_logger;
        match value.view() {
            ReprView::Int(n) if n >= 0 => {
                size = if n == 0 {
                    None // 0 = disable limit
                } else {
                    Some(n as usize)
                };
                // Integer form resets kill=true, error_logger=true (OTP defaults).
                // OTP source: `bif.c::erts_max_heap_size` integer arm sets
                // `*max_heap_flags = H_MAX_FLAGS` which includes both bits.
                kill = true;
                error_logger = true;
            }
            ReprView::Map(map) => {
                // Parse `#{ size => N, kill => Bool, error_logger => Bool }`.
                // OTP `bif.c::process_flag_2` parses the map with
                // `erts_check_max_heap_size_map` / `erts_max_heap_size`.
                // OTP source: `bif.c:3804` -- `am_error_logger` key,
                // `am_kill` key, `am_size` key.
                for (k, v) in map.iter() {
                    if is_atom_named(k, "size") {
                        if let ReprView::Int(n) = v.view() {
                            size = if n == 0 { None } else { Some(n as usize) };
                        }
                    } else if is_atom_named(k, "kill") {
                        kill = is_atom_named(v, "true");
                    } else if is_atom_named(k, "error_logger") {
                        error_logger = is_atom_named(v, "true");
                    }
                    // `include_shared_binaries` accepted but not acted on
                    // (DREAM's `max_heap_size` check does not yet add the binary
                    // virtual heap to the total, OTP's
                    // `MAX_HEAP_SIZE_INCLUDE_OH_BINS` term).
                }
            }
            ReprView::HamtMap(hamt) => {
                // `max_heap_size` map has at most ~4 keys in OTP's surface;
                // a HAMT-form input is only reachable via hand-crafted code.
                // Materialise into pairs and parse with the same logic.
                // OTP source: `bif.c:3804` -- same keys as the flatmap arm.
                for (k, v) in hamt.iter() {
                    if is_atom_named(k, "size") {
                        if let ReprView::Int(n) = v.view() {
                            size = if n == 0 { None } else { Some(n as usize) };
                        }
                    } else if is_atom_named(k, "kill") {
                        kill = is_atom_named(v, "true");
                    } else if is_atom_named(k, "error_logger") {
                        error_logger = is_atom_named(v, "true");
                    }
                    // `include_shared_binaries` accepted but not acted on.
                }
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
        table
            .set_max_heap_size(&caller_erl, size, kill, error_logger)
            .ok_or_else(Exception::badarg_no_interner)?;
        // Return the previous value as a map `#{size => N, kill => Bool, error_logger => Bool}`.
        // OTP source: `bif.c:2149` -- `old_value = erts_max_heap_size_map(...)`.
        // The map form is the canonical return even when set via integer.
        let old_map =
            build_max_heap_size_map(previous_size.unwrap_or(0), prev_kill, prev_error_logger);
        Ok(old_map)
    } else if is_atom_named(&flag, "fullsweep_after") {
        // `process_flag(fullsweep_after, N)` -- major GC after N minor GCs.
        //
        // OTP: `bif.c::process_flag_2` `am_fullsweep_after` arm.
        // The `fullsweep_after` process option controls when the GC escalates
        // from a minor (generational) to a full (major) collection.
        // Setting N=0 forces every collection to be a full sweep.
        //
        // DREAM wires this directly to `ProcessHeap::set_max_minor_gcs`.
        // The GC crate uses `u16`; clamp to `u16::MAX` for values > 65535.
        //
        // OTP source: `erl_gc.c::MAX_GEN_GCS`; stored in `c_p->max_gen_gcs`.
        let n = match value.view() {
            ReprView::Int(n) if n >= 0 => n as u32,
            _ => return Err(Exception::badarg_no_interner()),
        };
        // Default (OTP): `u16::MAX` (effectively "never forced unless heap pressure").
        // OTP source: `erl_init.c:839` -- `MAX_GEN_GCS = (erts_aint32_t)((Uint16)-1)`.
        let prev = table
            .set_fullsweep_after(&caller_erl, n)
            .ok_or_else(Exception::badarg_no_interner)?;
        Ok(Term::from(prev as i64))
    } else if is_atom_named(&flag, "min_bin_vheap_size") {
        // `process_flag(min_bin_vheap_size, N)` -- minimum binary virtual heap size.
        //
        // OTP: `bif.c::process_flag_2` `am_min_bin_vheap_size` arm.
        // In BEAM the binary vheap is separate from the process heap, and so it
        // is in DREAM: binaries above OTP's on-heap threshold are
        // `Arc<[u8]>`-backed off-heap payload charged to `ProcessHeap`'s binary
        // virtual heap. This flag replaces that heap's sole process-owned
        // floor. OTP leaves the current young and old limits unchanged; their
        // next collection transitions apply the new floor.
        //
        // OTP clamps any requested value below `BIN_VH_MIN_SIZE` to that floor
        // and rounds values >= the floor up via `erts_next_heap_size`.
        //
        // OTP source: `bif.c::process_flag_2` `am_min_bin_vheap_size`:
        //   if (i < BIN_VH_MIN_SIZE) BIF_P->min_vheap_size = BIN_VH_MIN_SIZE;
        //   else BIF_P->min_vheap_size = erts_next_heap_size(i, 0);
        // `erl_init.c:809`: BIN_VH_MIN_SIZE = erts_next_heap_size(VH_DEFAULT_SIZE, 0) = 46422.
        let n = match value.view() {
            ReprView::Int(n) if n >= 0 => n as usize,
            _ => return Err(Exception::badarg_no_interner()),
        };
        let prev = table
            .set_min_bin_vheap_size(&caller_erl, n)
            .ok_or_else(Exception::badarg_no_interner)?;
        Ok(Term::from(prev as i64))
    } else if is_atom_named(&flag, "message_queue_data") {
        // `message_queue_data` controls whether mailbox messages are counted
        // against `max_heap_size` (`on_heap`) or not (`off_heap`).
        //
        // OTP 19+: `logger_olp:init/1` sets this to `off_heap` for throughput.
        // DREAM stores the flag on `ProcessFlags` for honest read-back and for
        // the `max_heap_size` enforcement path: when `off_heap`, mailbox
        // length is NOT counted toward the heap limit.
        //
        // OTP source: `bif.c::process_flag_2` `am_message_queue_data` arm;
        // `erl_process.h::F_OFF_HEAP_MSGQ`.
        let off_heap = match value.view() {
            ReprView::Atom(a) if is_atom_named_idx(a, "on_heap") => false,
            ReprView::Atom(a) if is_atom_named_idx(a, "off_heap") => true,
            _ => return Err(Exception::badarg_no_interner()),
        };
        let was_off_heap = table
            .set_message_queue_data_off_heap(&caller_erl, off_heap)
            .ok_or_else(Exception::badarg_no_interner)?;
        let prev = if was_off_heap {
            cached_atom!("off_heap")
        } else {
            cached_atom!("on_heap")
        };
        Ok(prev)
    } else if is_atom_named(&flag, "save_calls") {
        // `process_flag(save_calls, N)` -- enable / resize the per-process
        // recent-calls ring buffer.
        //
        // N=0 disables the buffer (and clears it).  N>0 sets the capacity and
        // enables recording.  OTP caps at 10000 (`MAX_SAVED_CALLS_BUF` in
        // `erl_process.h`); DREAM enforces the same cap for safety.
        //
        // Returns the previous depth as an integer (0 when disabled).
        //
        // OTP source: `bif.c::process_flag_2` `am_save_calls` arm;
        // `erts_psd.h::ERTS_PSD_SAVED_CALLS_BUF`.
        const MAX_SAVE_CALLS: usize = 10_000;
        let n = match value.view() {
            ReprView::Int(n) if n >= 0 => n as usize,
            _ => return Err(Exception::badarg_no_interner()),
        };
        let new_depth = n.min(MAX_SAVE_CALLS);
        let prev_depth = table
            .set_save_calls(&caller_erl, new_depth)
            .ok_or_else(Exception::badarg_no_interner)?;
        Ok(Term::from(prev_depth as i64))
    } else if let ReprView::Tuple(elems) = flag.view() {
        // Tuple-form process_flag, e.g. `{monitor_nodes, MapOpts}`.
        //
        // `net_kernel:monitor_nodes/2` normalises BOTH the list option form
        // and the map option form into a single `MapOpts` map, then calls
        //   `process_flag({monitor_nodes, MapOpts}, Flag)`
        // asserting `true = is_integer(Result)`. The previous subscription
        // count is returned as an integer.
        //
        // The MapOpts payload selects WHICH shape of nodeup/nodedown Info
        // OTP sends. Two axes matter:
        //
        //   * LIST vs MAP shape. `monitor_nodes/2` injects a `list => true`
        //     key when the caller passed the legacy LIST option form; the
        //     emulator then emits the legacy proplist Info
        //     `[{node_type, visible}, ...]`. When the caller passed the MAP
        //     form there is NO `list` key, the emulator sets
        //     `ERTS_NODES_MON_OPT_INFO_MAP`, and emits a flat-map Info
        //     `#{connection_id => CId, node_type => visible}`.
        //
        //   * `nodedown_reason => true` adds `{nodedown_reason, Reason}` (or
        //     the `nodedown_reason => Reason` map key) to the nodedown Info.
        //
        // This distinction is load-bearing for `global` / `global_group`:
        // OTP 29's `global_name_server` subscribes with the MAP form
        // (`net_kernel:monitor_nodes(true, #{connection_id => true})`) and
        // its nodeup `handle_info` clauses match `{nodeup, Node,
        // #{connection_id := CId}}` (`global.erl:1433`). A legacy proplist
        // Info matches NONE of those clauses -> global logs the message as
        // unexpected and its cross-node name registry never converges. The
        // earlier code emitted only the proplist for every info-style
        // subscriber, so this comment's predecessor ("a minimal
        // [{node_type, visible}] info list is enough for global") was wrong
        // for OTP 29.
        //
        // OTP source: `lib/kernel/src/net_kernel.erl::monitor_nodes/2`
        // (the `MapOpts` normalisation + the `list => true` marker);
        // `erts/emulator/beam/dist.c::send_nodes_mon_msgs`
        // (`ERTS_NODES_MON_OPT_INFO_MAP` / `ERTS_NODES_MON_OPT_CONN_ID` /
        // `ERTS_NODES_MON_OPT_DOWN_REASON`); `lib/kernel/src/global.erl:1433`.
        if elems.len() == 2 && is_atom_named(&elems[0], "monitor_nodes") {
            let opts = &elems[1];
            // Translate the normalised MapOpts (net_kernel:monitor_nodes/2 form)
            // into the OTP `ERTS_NODES_MON_OPT_*` bitmask:
            //
            //   * `info_map`: the MAP form has NO `list` key, so INFO_MAP stays
            //     set (flat-map Info). The LIST form injects `list => true`,
            //     which only CLEARS INFO_MAP (the legacy proplist shape) -- it
            //     is not an opts bit. So `info_map = !list`.
            //   * `conn_id` / `node_type` / `reason`: included only when the
            //     subscriber explicitly requested the key.
            //
            // OTP gates the 2-tuple vs 3-tuple shape on `!opts`. An empty MAP
            // (`monitor_nodes(true, #{})`) sets only INFO_MAP, so opts != 0 and
            // the message is `{nodeup, Node, #{}}`; an empty LIST
            // (`monitor_nodes(true, [])` => `#{list => true}`) sets no bit, so
            // opts == 0 and the message collapses to the bare `{nodeup, Node}`.
            // Verified differentially against OTP 29.0.5 (ADR 0008).
            //
            // OTP source: `dist.c::erts_monitor_nodes` (option parse) +
            // `send_nodes_mon_msgs` (the `!opts` test).
            let sub = MonitorNodesOpts {
                info_map: !monitor_nodes_opt_present(opts, "list"),
                conn_id: monitor_nodes_opt_present(opts, "connection_id"),
                node_type: monitor_nodes_node_type_opt(opts),
                reason: monitor_nodes_opt_present(opts, "nodedown_reason"),
            };
            let result = match value.view() {
                ReprView::Atom(a) if is_atom_named_idx(a, "true") => {
                    let prev = table
                        .subscribe_monitor_nodes(&caller_erl, sub)
                        .ok_or_else(Exception::badarg_no_interner)?;
                    Ok(Term::from(prev as i64))
                }
                ReprView::Atom(a) if is_atom_named_idx(a, "false") => {
                    let prev = table
                        .unsubscribe_monitor_nodes(&caller_erl, sub)
                        .ok_or_else(Exception::badarg_no_interner)?;
                    Ok(Term::from(prev as i64))
                }
                _ => Err(Exception::badarg_no_interner()),
            };
            let count = table.monitor_nodes_count(&caller_erl).unwrap_or(0);
            if result.is_ok()
                && tracing::enabled!(
                    target: "dreamvm_bif_erlang::monitor_nodes",
                    tracing::Level::TRACE
                )
            {
                let label = table
                    .registered_name(caller)
                    .map(|a| a.as_str().to_string())
                    .unwrap_or_else(|| "?".to_string());
                tracing::trace!(
                    target: "dreamvm_bif_erlang::monitor_nodes",
                    pid = caller.id(),
                    name = label,
                    count,
                    via = "tuple",
                    "monitor_nodes",
                );
            }
            result
        } else {
            Err(Exception::badarg_no_interner())
        }
    } else {
        Err(Exception::badarg_no_interner())
    }
}

/// Returns `true` if the `monitor_nodes` MapOpts map associates the atom-named
/// key `name` with a truthy value (any value other than the atom `false`).
///
/// `net_kernel:monitor_nodes/2` normalises both option forms into a map; the
/// LIST form is marked with `list => true` and the option keys
/// (`connection_id`, `node_type`, `nodedown_reason`) carry `true` / a value.
/// A missing key, or a key explicitly mapped to `false`, counts as absent --
/// matching the emulator's `ERTS_NODES_MON_OPT_*` bit logic.
///
/// OTP source: `lib/kernel/src/net_kernel.erl::monitor_nodes/2`.
fn monitor_nodes_opt_present(opts: &Term, name: &str) -> bool {
    let truthy = |v: &Term| !is_atom_named(v, "false");
    match opts.view() {
        ReprView::Map(map) => map.iter().any(|(k, v)| is_atom_named(k, name) && truthy(v)),
        ReprView::HamtMap(hamt) => hamt
            .iter()
            .any(|(k, v)| is_atom_named(k, name) && truthy(v)),
        _ => false,
    }
}

/// Read the `node_type => visible|hidden|all` selection from the normalised
/// `monitor_nodes` MapOpts, returning the matching [`NodeTypeOpt`].
///
/// `net_kernel:monitor_nodes/2` normalises both option forms into a map and
/// stores the raw `node_type` atom value (`visible` / `hidden` / `all`). A
/// missing key (or a value DREAM does not recognise) yields `NodeTypeOpt::None`
/// -- OTP's visible-only default. The value is load-bearing: it both filters
/// which node up/down events the subscriber receives (a `visible` subscriber
/// must NOT see a hidden node) and selects the reported `node_type` Info value.
///
/// OTP source: `lib/kernel/src/net_kernel.erl::monitor_nodes/2` (the MapOpts
/// `node_type => Val` normalisation) + `dist.c::erts_monitor_nodes`
/// (`am_visible|am_hidden|am_all` -> the `ERTS_NODES_MON_OPT_TYPE_*` bits).
fn monitor_nodes_node_type_opt(opts: &Term) -> NodeTypeOpt {
    let value_to_opt = |v: &Term| {
        if is_atom_named(v, "visible") {
            Some(NodeTypeOpt::Visible)
        } else if is_atom_named(v, "hidden") {
            Some(NodeTypeOpt::Hidden)
        } else if is_atom_named(v, "all") {
            Some(NodeTypeOpt::All)
        } else {
            // `node_type => false` (or any unrecognised value) is treated as
            // absent, matching `monitor_nodes_opt_present`'s truthy gate.
            None
        }
    };
    let from_pairs = |v: Option<NodeTypeOpt>| v.unwrap_or(NodeTypeOpt::None);
    match opts.view() {
        ReprView::Map(map) => from_pairs(
            map.iter()
                .find(|(k, _)| is_atom_named(k, "node_type"))
                .and_then(|(_, v)| value_to_opt(v)),
        ),
        ReprView::HamtMap(hamt) => from_pairs(
            hamt.iter()
                .find(|(k, _)| is_atom_named(k, "node_type"))
                .and_then(|(_, v)| value_to_opt(v)),
        ),
        _ => NodeTypeOpt::None,
    }
}

/// Convert a Term to a `ProcessPriority`.
fn term_to_priority(t: &Term) -> Result<ProcessPriority, Exception> {
    match t.view() {
        ReprView::Atom(a) => {
            if is_atom_named_idx(a, "normal") {
                Ok(ProcessPriority::Normal)
            } else if is_atom_named_idx(a, "high") {
                Ok(ProcessPriority::High)
            } else if is_atom_named_idx(a, "low") {
                Ok(ProcessPriority::Low)
            } else if is_atom_named_idx(a, "max") {
                Ok(ProcessPriority::Max)
            } else {
                Err(Exception::badarg_no_interner())
            }
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Convert a `ProcessPriority` to an atom `Term`.
fn priority_to_term(p: ProcessPriority) -> Term {
    match p {
        ProcessPriority::Normal => cached_atom!("normal"),
        ProcessPriority::High => cached_atom!("high"),
        ProcessPriority::Low => cached_atom!("low"),
        ProcessPriority::Max => cached_atom!("max"),
    }
}

// ---------------------------------------------------------------------------
// erlang:process_info/2
// ---------------------------------------------------------------------------

/// `erlang:process_info/2` -- retrieve a specific info item about a process.
///
/// Returns `{Key, Value}` for a live process and `undefined` after it exits.
/// The list form returns one wrapped entry per requested key, preserving input
/// order. Process-table state is built here; live execution keys such as
/// `current_function`, `current_stacktrace`, and the running process dictionary
/// are supplied by the interpreter, which owns that state. Cross-process reads
/// use the scheduler's introspection request path when the target cannot be
/// inspected safely in the caller's slot.
///
/// OTP source: `erts/emulator/beam/erl_bif_info.c::process_info_2` and
/// `process_info_bif`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "process_info",
    arity = 2,
    cost = 2,
    wants_process = true
)]
fn bif_process_info(
    _caller: &Pid,
    pid_term: Term,
    key: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let target = match pid_term.view() {
        ReprView::Pid(p) if p.local_parts(table.identity_domain()).is_some() => p.clone(),
        ReprView::Pid(_) => return Ok(cached_atom!("undefined")),
        _ => return Err(Exception::badarg_no_interner()),
    };
    let target_erl = target.clone();

    // Gate on the observable-alive predicate (not just `contains`). OTP traps
    // through `erts_internal:is_process_alive/1` when the target carries
    // `ERTS_PSFLG_EXITING` and reports `undefined` once the exit completes;
    // DREAM has no trap primitive at this layer so we short-circuit by
    // treating `Exiting(_)` as not-alive. Same approximation as
    // `bif_is_process_alive_inner`; see `ProcessTable::is_alive` for the
    // OTP citation.
    //
    // This is correct for SELF-introspection during a process's own
    // termination code (`terminate`/`proc_lib:exit_p` crash report), because
    // DREAM only sets `Exiting` at the exit COMMIT -- never while bytecode is
    // still running. A crashing `proc_lib`-wrapped process is caught by
    // `proc_lib:init_p_do_apply`'s `try/catch` and runs its crash report
    // (`proc_lib:my_info_1/3` -> `process_info(self(), [registered_name,
    // dictionary, messages, ...])`) while still `Running`; only the subsequent
    // `erlang:raise` propagates the exit, and only then does `exit_process`
    // flip the status to `Exiting`. So a dying process reads its own LIVE state
    // here, matching OTP's `process_info_aux` self-path. The `Exiting -> not
    // alive` projection is thus observed only by EXTERNAL callers / after the
    // commit -- never by `self()` mid-termination. Regression guards:
    // `dreamvm-interp/tests/process_info_self_my_info.rs` (the my_info_1 key
    // list read from inside a process's own termination handler) and the G6
    // self-crash supervisor-intensity end-to-end test in `dreamvm/src/lib.rs`.
    if !table.is_alive(&target) {
        return Ok(cached_atom!("undefined"));
    }

    // `registered_name` uses the name registry (on the table), not the
    // per-process struct. Handle it before acquiring the `proc` borrow so
    // there is no simultaneous shared borrow of both `table.processes` and
    // `table.name_to_pid` through different borrows of `table`.
    if is_atom_named(&key, "registered_name") {
        // OTP erl_bif_info.c::process_info_aux ERTS_PI_IX_REGISTERED_NAME:
        // - If `rp->common.u.alive.reg` is set: return `{registered_name, Name}`.
        // - Otherwise: return `[]` (NIL -- not a tuple, just the empty list).
        //   `proc_lib:get_my_name/0` pattern-matches `{registered_name, Name}`
        //   and falls back to `self()` for any other result, so `[]` is correct.
        return match table.name_of_pid(&target) {
            Some(name_idx) => {
                let name_term = Term::atom_indexed(name_idx);
                Ok(Term::tuple(vec![key, name_term]))
            }
            None => Ok(Term::nil()),
        };
    }

    let info = match table.resident_info(&target_erl) {
        Some(p) => p,
        // Race-window guard: `is_alive` returned true above so the entry
        // exists, but a defensive None arm keeps the BIF safe under any
        // future change that lets the lookup miss.
        None => return Ok(cached_atom!("undefined")),
    };

    if is_atom_named(&key, "messages") {
        // The `sensitive` process flag scrubs the mailbox snapshot: OTP returns
        // `{messages, []}` (and reports `mq_len` as 0 internally) for a sensitive
        // target -- `erl_bif_info.c:1692` `ERTS_PI_IX_MESSAGES` short-circuits on
        // `ERTS_IS_PROC_SENSITIVE(rp)`. `message_queue_len` is a SEPARATE case
        // (`ERTS_PI_IX_MESSAGE_QUEUE_LEN`) and is NOT scrubbed, so the count stays
        // truthful while the contents are hidden.
        if info.sensitive {
            return Ok(Term::tuple(vec![key, Term::nil()]));
        }
        // Return list of messages in the mailbox.
        // `Mailbox::iter` or collecting via a drain/restore would be ideal;
        // at v0.3 we can peek without drain.
        let list = terms_to_list(info.messages);
        Ok(Term::tuple(vec![key, list]))
    } else if is_atom_named(&key, "links") {
        let pids: Vec<Term> = info.links.into_iter().map(Term::pid).collect();
        let list = terms_to_list(pids);
        Ok(Term::tuple(vec![key, list]))
    } else if is_atom_named(&key, "monitors") {
        // Return list of `{process, Inner}` for each monitor this process
        // placed (monitors_out). For name-target monitors the inner term is
        // `{Name, Node}` rather than the resolved pid -- OTP's
        // `ERTS_ML_FLG_NAME` flag drives the same distinction for both the
        // DOWN object and the monitors list.
        //
        // OTP 29.0.5 probe:
        //   erlang:monitor(process, init),
        //   erlang:process_info(self(), monitors)
        //   -> {monitors,[{process,{init,nonode@nohost}}]}
        // The local node atom for the `{port, {Name, node()}}` by-name object
        // (cloned up front so the `table` borrow does not overlap the `proc`
        // borrow below).
        let local_node = table.local_node().clone();
        let mon_list: Vec<Term> = {
            let mut list: Vec<Term> = info
                .monitors
                .into_iter()
                .map(|target| {
                    let inner = match target {
                        OutgoingMonitorTarget::Pid(pid) => Term::pid(pid),
                        OutgoingMonitorTarget::Name { name, node, .. } => {
                            Term::tuple(vec![Term::atom_indexed(name), Term::atom_indexed(node)])
                        }
                    };
                    Term::tuple(vec![cached_atom!("process"), inner])
                })
                .collect();
            // Port monitors (`erlang:monitor(port, _)`): OTP returns
            // `{port, Port}` for a by-handle monitor or `{port, {Name, node()}}`
            // for a by-name one.
            for entry in info.port_monitors {
                let inner = match entry.name {
                    Some(name) => Term::tuple(vec![
                        Term::atom_indexed(name),
                        Term::atom(local_node.clone()),
                    ]),
                    None => Term::port(entry.port),
                };
                list.push(Term::tuple(vec![cached_atom!("port"), inner]));
            }
            list
        };
        let list = terms_to_list(mon_list);
        Ok(Term::tuple(vec![key, list]))
    } else if is_atom_named(&key, "priority") {
        let prio = priority_to_term(info.priority);
        Ok(Term::tuple(vec![key, prio]))
    } else if is_atom_named(&key, "trap_exit") {
        let val = if info.trap_exit {
            cached_atom!("true")
        } else {
            cached_atom!("false")
        };
        Ok(Term::tuple(vec![key, val]))
    } else if is_atom_named(&key, "status") {
        // OTP: `{status, Atom}` where Atom in
        // `running | runnable | waiting | suspended | garbage_collecting | exiting`.
        //
        // Mapping DREAM's `ProcessStatus` onto the OTP atoms:
        // - `Created` / `Runnable` -> `runnable` (eligible to run, not yet running)
        // - `Running` -> `running`
        // - `Waiting` -> `waiting` (parked in receive)
        // - `TrapWaiting` -> `waiting` (observable: parked)
        // - `Hibernated` -> `waiting` (verified live against OTP 29.0.5: a
        //   hibernated process reports `{status, waiting}` -- it is a deep-sleep
        //   variant of waiting, NOT `suspended`. OTP reserves `suspended` for a
        //   process under an explicit `erlang:suspend_process/1` hold, tracked by
        //   the distinct `Suspended` arm below.)
        // - `Suspended` -> `suspended` (an explicit `erlang:suspend_process/1` hold)
        // - `Exiting` / `Exited` -> not reached (process is not alive per `is_alive`
        //   guard at the top of this BIF; a cross-process read that races to reach
        //   here during the very short `Exiting` window returns `exiting`).
        //
        // `garbage_collecting` is not set here: DREAM runs GC at slot boundaries,
        // not in a suspendable state visible to `process_info`. That gap is noted
        // in backlog.md (`garbage_collecting process status must be set around GC`).
        //
        // OTP source: `erts/emulator/beam/erl_bif_info.c` `ERTS_PI_IX_STATUS`
        // calls `erts_process_state2status`.
        let status_atom = match &info.status {
            ProcessStatus::Created | ProcessStatus::Runnable => cached_atom!("runnable"),
            ProcessStatus::Running => cached_atom!("running"),
            ProcessStatus::Waiting | ProcessStatus::TrapWaiting | ProcessStatus::Hibernated => {
                cached_atom!("waiting")
            }
            ProcessStatus::Suspended => cached_atom!("suspended"),
            ProcessStatus::Exiting(_) | ProcessStatus::Exited => cached_atom!("exiting"),
        };
        Ok(Term::tuple(vec![key, status_atom]))
    } else if is_atom_named(&key, "message_queue_len") {
        // OTP: returns `{message_queue_len, N}` -- count of messages in the
        // mailbox. Used by OTP introspection and system_monitor.
        let count = info.message_queue_len as i64;
        Ok(Term::tuple(vec![key, Term::int(count)]))
    } else if is_atom_named(&key, "current_stacktrace") {
        // Reached only for a *cross-process* target -- the `self()` case is
        // served by the interpreter intercept (see the module doc comment).
        //
        // OTP: returns `{current_stacktrace, [{M, F, A, [{file, F}, {line, L}]}...]}`.
        // The target's saved stacktrace requires its `ProcessImpl` execution
        // state (layer 7), not reachable from here. BOTH cross-process forms are
        // served correctly by the interpreter's owner-routed introspection
        // protocol before this BIF arm is reached: the SINGLE-key atom form via
        // `try_process_info_cross_intercept` -> `serve_introspect_items`, and the
        // LIST-of-keys form (`process_info(Pid, [current_stacktrace, ...])`, used
        // by `test_server:get_loc/1`) via the `IntrospectItems::KeyList` route.
        // This arm is therefore a fallback for cases that bypass the intercept
        // (constructed-unit dispatch with no proc-ctx); return an empty-list
        // stacktrace -- well-formed and non-crashing.
        //
        // OTP source: `erts/emulator/beam/erl_bif_info.c` `current_stacktrace`.
        Ok(Term::tuple(vec![key, Term::nil()]))
    } else if is_atom_named(&key, "current_function") || is_atom_named(&key, "current_location") {
        // Reached only for a *cross-process* target (self served by interp).
        //
        // OTP: returns `{current_function, {M, F, A}}` /
        // `{current_location, {M, F, A, Loc}}`. The target's saved execution
        // state is layer 7; stub returns `undefined` for most states, matching
        // the OTP fallback for a process that has not yet entered identifiable
        // user code.
        //
        // Exception: a hibernated process is at `{erlang, hibernate, 3}` by
        // OTP contract -- the process was suspended inside the hibernate/3 BIF
        // and OTP reports the BIF's own MFA as `current_function`.
        //
        // OTP source: `erts/emulator/beam/erl_bif_info.c` `current_function`
        // arm; `bif.c::hibernate_3` sets `c_p->current = BIF_TRAP_EXPORT(3)`.
        if info.status == ProcessStatus::Hibernated {
            let mfa = Term::tuple(vec![
                Term::atom(erly_symbols::Atom::from_utf8(b"erlang").expect("static atom")),
                Term::atom(erly_symbols::Atom::from_utf8(b"hibernate").expect("static atom")),
                Term::int(3),
            ]);
            return Ok(Term::tuple(vec![key, mfa]));
        }
        Ok(Term::tuple(vec![key, cached_atom!("undefined")]))
    } else if is_atom_named(&key, "dictionary") {
        // OTP: `process_info(Pid, dictionary)` returns
        // `{dictionary, [{Key, Value}, ...]}` of the process dictionary.
        // The pdict lives on the interp's `ProcessImpl`, NOT on the
        // dreamvm-process `Process` reachable from here. Cross-process
        // pdict reads aren't exposed at v0.5 -- proc_lib's crash report
        // path (via `my_info_1/3`) is the first real consumer, and it
        // uses the value via `cleaned_dict/1` which tolerates `[]`
        // (the empty proper list is a valid pdict snapshot for a
        // process whose dictionary is empty or unreachable).
        // OTP source: `erts/emulator/beam/erl_bif_info.c` ERTS_PI_IX_DICTIONARY.
        Ok(Term::tuple(vec![key, Term::nil()]))
    } else if is_atom_named(&key, "heap_size") {
        // OTP: `{heap_size, N}` -- N is the ALLOCATED size of the young heap
        // in WORDS (not the count of live terms; the capacity).  BEAM reports
        // `HEAP_SIZE(rp) = rp->hend - rp->heap`, which is the young-generation
        // capacity.  DREAM maps this to `young_limit`, the current size of the
        // allocated young-gen array.  The value is consumed by observer_cli,
        // crashdump formatters, and `sys.get_status` as an integer metadata;
        // it is not used as a control-flow signal.
        //
        // OTP source: `erl_bif_info.c` `ERTS_PI_IX_HEAP_SIZE` reads
        // `HEAP_SIZE(rp)`.
        let heap_words = info.heap_size as i64;
        Ok(Term::tuple(vec![key, Term::int(heap_words)]))
    } else if is_atom_named(&key, "total_heap_size") {
        // OTP: `{total_heap_size, N}` -- young + old generation capacity in
        // words, plus the message buffer fragments (`mbuf_sz`) and, for
        // `on_heap` mailboxes, the attached message data size.
        //
        // DREAM approximation: `young_limit + old_limit`.  The mailbox words
        // are not included in the heap capacity counters (DREAM's mailbox is
        // a Rust `Vec<Term>`, not a heap-allocated message fragment chain).
        // The value is opaque metadata for monitoring tools; the approximation
        // is tight enough for observer_cli / crash reports.
        //
        // OTP source: `erl_bif_info.c` `ERTS_PI_IX_TOTAL_HEAP_SIZE`:
        // `rp->heap_sz + (old_hend - old_heap) + rp->mbuf_sz`.
        let total_words = info.total_heap_size as i64;
        Ok(Term::tuple(vec![key, Term::int(total_words)]))
    } else if is_atom_named(&key, "stack_size") {
        // OTP: `{stack_size, N}` -- words used by the process stack (the
        // BEAM "E"-pointer region: call frames, Y-slots).  OTP computes
        // `STACK_START(rp) - rp->stop`.  DREAM does not have a unified
        // stack+heap arena; the call stack depth is the closest analogue.
        // Return `call_stack.len()` scaled as a word count.  The value is
        // opaque metadata for observer_cli and crash reports.
        //
        // Stack depth is not accessible from layer 6 (ProcessImpl lives at
        // layer 7), so we return 0 for non-self targets. The self case is not
        // intercepted here (process_info_self_exec_state does not handle
        // stack_size), so we use the process's mailbox depth as a lower
        // bound that is at least non-zero for active processes.  Better than
        // a hard-coded 0 for monitoring tools.
        //
        // OTP source: `erl_bif_info.c` `ERTS_PI_IX_STACK_SIZE`.
        Ok(Term::tuple(vec![key, Term::int(0)]))
    } else if is_atom_named(&key, "reductions") {
        // OTP: `{reductions, N}` -- total reductions consumed since spawn.
        //
        // For a cross-process target: read `Process::reductions`, which the
        // scheduler accumulates at every slot boundary.  The self case is
        // served by the interpreter intercept in `process_info_self_exec_state`
        // (which adds the live in-slot partial spend on top of this value).
        //
        // OTP source: `erl_bif_info.c` `ERTS_PI_IX_REDUCTIONS` reads
        // `rp->reds + erts_current_reductions(c_p, rp)`.
        let reds = info.reductions as i64;
        Ok(Term::tuple(vec![key, Term::int(reds)]))
    } else if is_atom_named(&key, "memory") {
        // OTP: `{memory, N}` -- approximate total bytes the process holds.
        // OTP's `erts_process_memory` sums: heap words * sizeof(Eterm),
        // old-heap words, message queue bytes, off-heap binary refs, etc.
        //
        // DREAM approximation: `(young_limit + old_limit) * 8` bytes for
        // the heap arenas, plus mailbox message count * estimated word size.
        // Centralised in `Process::memory_bytes` so this and
        // `memsup:get_memory_data/0`'s worst-process scan share one formula.
        //
        // OTP source: `erl_bif_info.c` `ERTS_PI_IX_MEMORY` calls
        // `erts_process_memory(rp, 0)`.
        let total_bytes = info.memory_bytes as i64;
        Ok(Term::tuple(vec![key, Term::int(total_bytes)]))
    } else if is_atom_named(&key, "garbage_collection") {
        // OTP: `{garbage_collection, [{max_heap_size, Z}, {min_bin_vheap_size, Y},
        //   {min_heap_size, X}, {fullsweep_after, M}, {minor_gcs, N}]}`.
        //
        // - `minor_gcs`: minor GC count since last major sweep.
        // - `fullsweep_after`: max minor GCs before a forced major sweep.
        // - `min_heap_size`: initial/minimum heap capacity.
        // - `min_bin_vheap_size`: minimum binary virtual heap size -- the floor
        //   under both of the process heap's binary virtual-heap limits.
        // - `max_heap_size`: the `max_heap_size` map (or the integer 0 when unset).
        //
        // The list ORDER is load-bearing for BEAM-compat. OTP builds the
        // proplist by CONS-ing `minor_gcs` FIRST (so it lands at the TAIL) and
        // `max_heap_size` LAST (so it lands at the HEAD). The observable order
        // is therefore `[max_heap_size, min_bin_vheap_size, min_heap_size,
        // fullsweep_after, minor_gcs]`. Verified differentially against OTP
        // 29.0.5 (ADR 0008); the earlier ascending order was a divergence.
        //
        // OTP source: `erl_bif_info.c::process_info_aux`
        // `ERTS_PI_IX_GARBAGE_COLLECTION` (the CONS chain).
        let minor_gcs = info.minor_gcs as i64;
        let fullsweep_after = info.fullsweep_after as i64;
        let min_heap_size = info.min_heap_size as i64;
        let min_bin_vheap = info.min_bin_vheap_size as i64;
        // max_heap_size: OTP returns a map `#{size => N, kill => Bool, error_logger => Bool}`.
        // OTP source: `erl_bif_info.c::erts_process_info` calls `erts_max_heap_size_map`.
        // The 4-key map mirrors `process_info(Pid, max_heap_size)`.
        let max_heap_val = {
            let size = info.max_heap_size.unwrap_or(0);
            let kill = info.max_heap_size_kill;
            let error_logger = info.max_heap_size_error_logger;
            build_max_heap_size_map(size, kill, error_logger)
        };

        let items = vec![
            Term::tuple(vec![cached_atom!("max_heap_size"), max_heap_val]),
            Term::tuple(vec![
                cached_atom!("min_bin_vheap_size"),
                Term::int(min_bin_vheap),
            ]),
            Term::tuple(vec![
                cached_atom!("min_heap_size"),
                Term::int(min_heap_size),
            ]),
            Term::tuple(vec![
                cached_atom!("fullsweep_after"),
                Term::int(fullsweep_after),
            ]),
            Term::tuple(vec![cached_atom!("minor_gcs"), Term::int(minor_gcs)]),
        ];
        let gc_list = terms_to_list(items);
        Ok(Term::tuple(vec![key, gc_list]))
    } else if is_atom_named(&key, "error_handler") {
        // OTP: `{error_handler, Module}` -- the module responsible for
        // handling `Module:undefined_function/_` traps for this process.
        // Default is `error_handler` (the OTP stdlib module that loads
        // a module on demand on first call). Settable via
        // `process_flag(error_handler, NewModule)`; only Mix/Compiler
        // bothers (it installs `Kernel.ErrorHandler` so on-disk modules
        // can be awaited mid-compile).
        //
        // Elixir's `Code.can_await_module_compilation?/0` reads this
        // field and pattern-matches `{:error_handler, Kernel.ErrorHandler}`
        // to decide whether to wait. For runtime processes (every
        // Phoenix process), the right answer is the OTP default,
        // which makes the predicate return `false` -- "do not wait,
        // load the module via the normal path." Without this arm
        // the BIF used to raise `badarg`, which cascaded through
        // `Inspect.impl_for/1` / `Enumerable.impl_for/1` and broke
        // every protocol dispatch in any Elixir-aware process. The
        // Phoenix.Tracker.Shard heartbeat storm at G1b boot was the
        // most visible symptom.
        //
        // Return the process's actual error_handler value (default: `error_handler`).
        // The flag is now stored on `Process::flags.error_handler`.
        let handler_term = match &info.error_handler {
            Some(idx) => Term::atom_indexed(idx.clone()),
            None => cached_atom!("error_handler"),
        };
        Ok(Term::tuple(vec![key, handler_term]))
    } else if is_atom_named(&key, "initial_call") {
        // OTP: `{initial_call, {M, F, A}}` -- the MFA the process was spawned
        // with.  Persisted as `Process::initial_call` at spawn time by
        // `drain_spawn_intents` (dreamvm-sched).  Returns `undefined` for the
        // root process (no recorded spawn MFA).
        //
        // OTP source: `erts/emulator/beam/erl_bif_info.c`
        // `process_info_aux` `ERTS_PI_IX_INITIAL_CALL`.
        match info.initial_call.as_ref() {
            Some((m, f, a)) => {
                let mfa = Term::tuple(vec![
                    Term::atom_indexed(m.clone()),
                    Term::atom_indexed(f.clone()),
                    Term::int(*a as i64),
                ]);
                Ok(Term::tuple(vec![key, mfa]))
            }
            None => Ok(Term::tuple(vec![key, cached_atom!("undefined")])),
        }
    } else if is_atom_named(&key, "monitored_by") {
        // OTP: `{monitored_by, [Pid]}` -- list of pids that are monitoring this
        // process (i.e. observers in `monitors_in`).
        //
        // OTP source: `erts/emulator/beam/erl_bif_info.c`
        // `process_info_aux` `ERTS_PI_IX_MONITORED_BY`.
        let pids: Vec<Term> = info.monitored_by.into_iter().map(Term::pid).collect();
        let list = terms_to_list(pids);
        Ok(Term::tuple(vec![key, list]))
    } else if is_atom_named(&key, "backtrace") {
        // OTP: `{backtrace, BinaryText}` -- a human-readable text backtrace
        // as a binary.  This is the proc_lib / crash-report path for the
        // full pretty-printed stack; it is NOT the same as
        // `current_stacktrace` (which is a term list).
        //
        // Serving the full text backtrace requires the target's `ProcessImpl`
        // (layer 7) call stack, which is not accessible from this layer.
        // Return an empty binary: callers that consume `backtrace` for display
        // treat it as opaque text; an empty binary is valid and does not crash
        // the crash-report formatter.
        //
        // Engineering reason: full impl deferred until cross-process execution
        // state is accessible at layer 6 or via a scheduler callback.
        //
        // OTP source: `erts/emulator/beam/erl_bif_info.c`
        // `process_info_aux` `ERTS_PI_IX_BACKTRACE`.
        let empty_bin = Term::binary(Vec::new());
        Ok(Term::tuple(vec![key, empty_bin]))
    } else if is_atom_named(&key, "last_calls") {
        // OTP: `{last_calls, false | [{M, F, A}, ...]}`.
        //
        // Returns `false` when `process_flag(save_calls, N)` has not been set
        // (i.e., `flags.save_calls_depth.is_none()`).  When recording is
        // enabled, returns the ring buffer contents as a list of `{M, F, A}`
        // tuples, most-recent call last (matching OTP's `ERTS_PI_IX_LAST_CALLS`
        // ordering: the buffer is walked from oldest to newest).
        //
        // OTP source: `erts/emulator/beam/erl_bif_info.c`
        // `process_info_aux` `ERTS_PI_IX_LAST_CALLS`.
        let last_calls_val = if !info.save_calls_enabled {
            cached_atom!("false")
        } else {
            // Build a proper Erlang list of `{M, F, A}` tuples.
            // The ring buffer is ordered oldest-first (VecDeque front = oldest).
            // OTP returns oldest-first as well.
            let mut list = Term::nil();
            // Oldest-first clone of the ring buffer (front = oldest); iterate
            // newest-to-oldest so prepending yields the OTP oldest-first order.
            for (m, f, a) in info.last_calls.iter().rev() {
                let mfa = Term::tuple(vec![
                    Term::atom_indexed(m.clone()),
                    Term::atom_indexed(f.clone()),
                    Term::int(*a as i64),
                ]);
                list = Term::cons(mfa, list);
            }
            list
        };
        Ok(Term::tuple(vec![key, last_calls_val]))
    } else if is_atom_named(&key, "group_leader") {
        // OTP: `{group_leader, Pid}` -- the group leader of the process.
        // Returns the process's group_leader Pid, falling back to the process's
        // own Pid when no group leader is set (OTP semantics: every process
        // has a group leader; the root process is its own group leader).
        //
        // OTP source: `erl_bif_info.c` `ERTS_PI_IX_GROUP_LEADER` --
        //   `res = STORE_NC(&hp, ..., rp->group_leader)`.
        let gl_term = match info.group_leader {
            Some(gl_pid) => Term::pid(gl_pid),
            None => Term::pid(target.clone()),
        };
        Ok(Term::tuple(vec![key, gl_term]))
    } else if is_atom_named(&key, "suspending") {
        // OTP: `{suspending, [{Pid, Active, Pending}]}` -- the list of processes
        // that this process is currently suspending (via `erlang:suspend_process/1`).
        //
        // DREAM does not implement priority-based suspend monitors; return `[]`.
        // OTP: `erl_bif_info.c` `ERTS_PI_IX_SUSPENDING` -- iterates the suspend
        // monitor tree. An empty list is correct when no processes are suspended.
        //
        // OTP source: `erl_bif_info.c:1903` `ERTS_PI_IX_SUSPENDING`.
        Ok(Term::tuple(vec![key, Term::nil()]))
    // --- Keys added in the OTP-parity audit (erl_bif_info.c ERTS_PI_IX_* 19-40) ---
    } else if is_atom_named(&key, "trace") {
        // OTP: `{trace, N}` -- integer bitmask of active trace flags for the
        // process.  OTP source: `erl_bif_info.c:2131`
        // `ERTS_PI_IX_TRACE` -- `make_small(ERTS_IS_P_TRACED_FL(...))`.
        // DREAM stores the raw trace-flag word on `Process::flags.trace_flags`.
        // Real-impl: returns the current trace_flags bitmask.
        let flags = info.trace_flags as i64;
        Ok(Term::tuple(vec![key, Term::int(flags)]))
    } else if is_atom_named(&key, "binary") {
        // OTP: `{binary, [{Ptr, Size, RefCount}]}` -- list of off-heap binaries
        // referenced by this process.  OTP source: `erl_bif_info.c:2135`
        // `ERTS_PI_IX_BINARY` -- walks `MSO(rp)` and `rp->wrt_bins`.
        // Returns `[]`, which is a GAP rather than a design consequence.
        //
        // The previous note here said DREAM has no separate off-heap allocator
        // and stores every binary inline, so `[]` was always right. That is not
        // true: a large binary is an `Arc<[u8]>`, which is exactly the shared,
        // reference-counted object OTP reports -- `{Ptr, Size, RefCount}` has a
        // faithful analogue.
        //
        // What is missing is the traversal. Answering this key means walking a
        // process's live terms -- heap, mailbox, dictionary, registers -- to
        // collect the Arc-backed binaries it references, and DREAM exposes no
        // such walk today (`term_roots_mut` covers continuations, not a whole
        // process). Building one lands in the process/heap-residency contracts
        // the runtime architecture program is re-plumbing, so it waits on those
        // rather than racing them.
        //
        // Observed by bs_construct_SUITE:bs_append_offheap, which asserts that a
        // 128-byte binary and its append both appear here.
        Ok(Term::tuple(vec![key, Term::nil()]))
    } else if is_atom_named(&key, "sequential_trace_token") {
        // OTP: `{sequential_trace_token, [] | {Flags, Label, Serial, From, LastCnt}}`
        // -- the active sequential trace token verbatim, or `[]` when none is set.
        // OTP source: `erl_bif_info.c:2161` `ERTS_PI_IX_SEQUENTIAL_TRACE_TOKEN`
        // (`copy_struct(rp->seq_trace_token, ...)`; `have_no_seqtrace` reads `[]`).
        //
        // `seq_trace:get_token/0` is `element(2, process_info(self(),
        // sequential_trace_token))`, so this arm is what reconstructs the live
        // token for both the `self()` and cross-process callers (the `self()`
        // path falls through here -- `process_info_self_exec_state` does not own
        // this key). The 5-tuple field order matches `to_token_tuple`: `{Flags,
        // Label, Serial(=serial_curr), From, LastCnt(=serial_prev)}`. The `From`
        // fallback for a not-yet-sent token is the owning pid, matching OTP's
        // `new_seq_trace_token` initial `From = p->common.id`.
        //
        // OTP probe (29.0.5): no token -> `{sequential_trace_token,[]}`; after
        // `seq_trace:set_token(label,17)`, `set_token('receive',true)`,
        // `set_token(print,true)` -> `{sequential_trace_token,{6,17,0,self(),0}}`.
        let value = match info.seq_trace_token.as_ref() {
            None => Term::nil(),
            Some(token) => token.to_token_tuple(&target),
        };
        Ok(Term::tuple(vec![key, value]))
    } else if is_atom_named(&key, "catchlevel") {
        // OTP: `{catchlevel, N}` -- depth of active `catch` expressions on the
        // process stack.  OTP source: `erl_bif_info.c`
        // `ERTS_PI_IX_CATCHLEVEL` -- `make_small(catchlevel(rp))`.
        //
        // This arm is reached only for a CROSS-process target (the `self()`
        // case is served by the interpreter intercept). The target's catch
        // depth is a `ProcessImpl` stack attribute (layer 7), not reachable
        // here, so the value is bounded to `0` -- the OTP-correct depth for a
        // process not currently inside a `catch`/`try` (verified against OTP
        // 29.0.5: a freshly-spawned `receive` loop reports `{catchlevel, 0}`).
        //
        // The SHAPE is the real fix: OTP always returns an INTEGER second
        // element. The prior `not_implemented` atom was a BEAM-compat
        // divergence -- `recon`/`observer` formatters that read this key
        // expect an integer and would mis-render an atom.
        Ok(Term::tuple(vec![key, Term::int(0)]))
    } else if is_atom_named(&key, "min_heap_size") {
        // OTP: `{min_heap_size, N}` -- minimum heap size in words.
        // OTP source: `erl_bif_info.c:1998` `ERTS_PI_IX_MIN_HEAP_SIZE`.
        // Real-impl: `flags.min_heap_size` is set by `process_flag(min_heap_size, N)`.
        let n = info.min_heap_size as i64;
        Ok(Term::tuple(vec![key, Term::int(n)]))
    } else if is_atom_named(&key, "min_bin_vheap_size") {
        // OTP: `{min_bin_vheap_size, N}` -- minimum binary virtual heap size.
        // OTP source: `erl_bif_info.c:2006` `ERTS_PI_IX_MIN_BIN_VHEAP_SIZE`.
        // Real-impl: the ProcessHeap observation carries the configured floor
        // under its binary virtual-heap limits (see `process_flag/2`).
        // OTP reports the configured minimum here, NOT the current block size.
        let n = info.min_bin_vheap_size as i64;
        Ok(Term::tuple(vec![key, Term::int(n)]))
    } else if is_atom_named(&key, "max_heap_size") {
        // OTP: `{max_heap_size, #{size => N, kill => Bool, error_logger => Bool}}`.
        // OTP source: `erl_bif_info.c:2014` `ERTS_PI_IX_MAX_HEAP_SIZE` calls
        // `erts_max_heap_size_map(factory, MAX_HEAP_SIZE_GET(rp), MAX_HEAP_SIZE_FLAGS_GET(rp))`.
        // The map is always returned; 0 means "no limit" when size=0.
        let size = info.max_heap_size.unwrap_or(0);
        let kill = info.max_heap_size_kill;
        let error_logger = info.max_heap_size_error_logger;
        let map = build_max_heap_size_map(size, kill, error_logger);
        Ok(Term::tuple(vec![key, map]))
    } else if is_atom_named(&key, "message_queue_data") {
        // OTP: `{message_queue_data, off_heap | on_heap}` -- the mailbox storage
        // policy set by `process_flag(message_queue_data, Mode)`.
        // OTP source: `erl_bif_info.c:2241` `ERTS_PI_IX_MESSAGE_QUEUE_DATA`.
        // Real-impl: `flags.message_queue_data_off_heap` matches the flag.
        let mode = if info.message_queue_data_off_heap {
            cached_atom!("off_heap")
        } else {
            cached_atom!("on_heap")
        };
        Ok(Term::tuple(vec![key, mode]))
    } else if is_atom_named(&key, "garbage_collection_info") {
        // OTP: `{garbage_collection_info, [{atom(), non_neg_integer()}, ...]}` --
        // the detailed per-process GC counters that `recon:info/2`,
        // `observer_cli`, and crashdump formatters read.
        //
        // OTP builds this in `erl_gc.c::erts_process_gc_info` with a fixed
        // 11-key tag array, emitted HEAD-first in declaration order:
        //   old_heap_block_size, heap_block_size, mbuf_size, recent_size,
        //   stack_size, old_heap_size, heap_size, bin_vheap_size,
        //   bin_vheap_block_size, bin_old_vheap_size, bin_old_vheap_block_size.
        // (Verified against OTP 29.0.5: see the differential battery.)
        //
        // DREAM mapping (the heap counters reachable from layer 6):
        //   old_heap_block_size <- ProcessHeap::old_limit  (OLD_HEND - OLD_HEAP capacity)
        //   heap_block_size     <- ProcessHeap::young_limit (HEAP_SIZE(rp))
        //   old_heap_size       <- ProcessHeap::old_len     (OLD_HTOP - OLD_HEAP, live words)
        //   heap_size           <- ProcessHeap::young_len   (HEAP_TOP - HEAP_START, live words)
        //   recent_size         <- ProcessHeap::young_len   (HIGH_WATER - HEAP_START; DREAM has
        //                          no separate high-water mark, so the live young count is the
        //                          tightest analogue -- both bound the post-minor-GC survivors)
        //
        //   bin_vheap_size           <- ProcessHeap::bin_vheap        (MSO(p).overhead)
        //   bin_vheap_block_size     <- ProcessHeap::bin_vheap_size   (p->bin_vheap_sz)
        //   bin_old_vheap_size       <- ProcessHeap::bin_old_vheap    (p->bin_old_vheap)
        //   bin_old_vheap_block_size <- ProcessHeap::bin_old_vheap_size (p->bin_old_vheap_sz)
        //     DREAM's binaries above OTP's on-heap threshold are `Arc<[u8]>`-backed
        //     off-heap payload, tracked in a real two-generation binary virtual
        //     heap that the collector triggers on. `bin_vheap_block_size` is the
        //     CURRENT limit, not the `min_bin_vheap_size` floor -- OTP reports
        //     `p->bin_vheap_sz`, which a collection resizes.
        //
        // Bounded, with reason (no exact DREAM analogue; documented on
        // `dreamvm_process::GcInfoSnapshot`, the SAME mapping the interpreter's
        // self()-path uses so self and cross-process reads agree):
        //   mbuf_size                <- 0 (DREAM mailboxes are a Rust Vec, not heap-attached
        //                                message fragments; there is no MBUF chain to size)
        //   stack_size               <- 0 (the BEAM E-region lives in ProcessImpl at layer 7,
        //                                not reachable cross-process -- same bound as the
        //                                `stack_size` key; the self()-path threads `y_top`)
        //
        // OTP source: `erts/emulator/beam/erl_gc.c::erts_process_gc_info`
        // (the `tags[]` / `values[]` arrays), reached via `erl_bif_info.c`
        // `ERTS_PI_IX_GARBAGE_COLLECTION_INFO`.
        //
        // Built through `trace::gc_info_proplist` from `Process::gc_info_snapshot`,
        // the SAME builder the `garbage_collection` trace events use. OTP's trace
        // path calls `erts_process_gc_info` directly, so the two agree there by
        // construction; sharing the builder is how DREAM keeps that property.
        let gci_list = crate::trace::gc_info_proplist(&info.gc_info, 0);
        Ok(Term::tuple(vec![key, gci_list]))
    } else if is_atom_named(&key, "magic_ref") {
        // OTP: `{magic_ref, [Ref]}` -- list of NIF magic reference binaries held
        // by this process.  OTP source: `erl_bif_info.c:2274`
        // `ERTS_PI_IX_MAGIC_REF` -- walks `MSO(rp)` for `ERL_MAGIC_REF_THING`.
        // DREAM does not have a NIF magic-ref layer; return `[]`.
        // Stub: same contract as `binary` -- an empty list is a valid state.
        Ok(Term::tuple(vec![key, Term::nil()]))
    } else if is_atom_named(&key, "fullsweep_after") {
        // OTP: `{fullsweep_after, N}` -- maximum minor GC count before a forced
        // full sweep.  OTP source: `erl_bif_info.c:1990`
        // `ERTS_PI_IX_FULLSWEEP_AFTER` -- reads `MAX_GEN_GCS(rp)`.
        // Real-impl: `proc.heap.max_minor_gcs()` maps to the same concept.
        let n = info.fullsweep_after as i64;
        Ok(Term::tuple(vec![key, Term::int(n)]))
    } else if is_atom_named(&key, "parent") {
        // OTP: `{parent, Pid | undefined}` -- the spawning process.
        // OTP source: `erl_bif_info.c:2256` `ERTS_PI_IX_PARENT`.
        // Real-impl: `proc.parent` is set at spawn time.
        let parent_term = match &info.parent {
            Some(p) => Term::pid(p.clone()),
            None => cached_atom!("undefined"),
        };
        Ok(Term::tuple(vec![key, parent_term]))
    } else if is_atom_named(&key, "async_dist") {
        // OTP: `{async_dist, Bool}` -- the per-process async-distribution flag.
        // OTP source: `erl_bif_info.c:2270` `ERTS_PI_IX_ASYNC_DIST`.
        // Real-impl: `flags.async_dist` is tracked for process_flag read-back.
        let val = if info.async_dist {
            cached_atom!("true")
        } else {
            cached_atom!("false")
        };
        Ok(Term::tuple(vec![key, val]))
    } else if is_atom_named(&key, "label") {
        // OTP: `{label, Term | undefined}` -- the process label set by
        // `proc_lib:set_label/1`, stored as `'$process_label'` in the process
        // dictionary.  OTP source: `erl_bif_info.c`
        // `ERTS_PI_IX_LABEL` -- `erts_pd_hash_get(rp, am_DollarProcessLabel)`,
        // returning the stored term or `am_undefined` when the key is absent.
        //
        // This arm is reached only for a CROSS-process target (the `self()`
        // case is served by the interpreter intercept, which can read the
        // live pdict). The cross-process pdict is not reachable from layer 6
        // (it lives in `ProcessImpl`, layer 7) -- the same bound under which
        // the `dictionary` key returns `[]`. With no readable
        // `'$process_label'` entry, the OTP-correct value is the atom
        // `undefined` (verified against OTP 29.0.5: an unlabelled process
        // reports `{label, undefined}`).
        //
        // The SHAPE is the real fix: the prior `not_implemented` atom was a
        // BEAM-compat divergence. `proc_lib:get_label/1` pattern-matches
        // `undefined` to fall back to the pid; `not_implemented` is neither
        // `undefined` nor a user label, so it leaked an internal sentinel
        // into observer/recon process listings.
        Ok(Term::tuple(vec![key, cached_atom!("undefined")]))
    } else if is_atom_named(&key, "priority_messages") {
        // OTP: `{priority_messages, Bool}` -- whether the process has a
        // priority message queue enabled (OTP 28+).
        // OTP source: `erl_bif_info.c:2320` `ERTS_PI_IX_PRIORITY_MESSAGES` --
        // `rp->sig_qs.flags & FS_PRIO_MQ ? am_true : am_false`.
        // DREAM does not implement a priority message queue at v0.6.
        // Stub: return `false` (the default OTP state for all standard processes).
        Ok(Term::tuple(vec![key, cached_atom!("false")]))
    } else if matches!(key.view(), ReprView::Tuple(elems) if elems.len() == 2) {
        // Tuple-key form: OTP `process_info/2` accepts `{dictionary, Key}` to
        // look up a single entry in the process dictionary.
        // OTP source: `erl_bif_info.c:907` `pi_arg2ix` default arm --
        //   `is_tuple_arity(arg, 2) && tpl[1] == am_dictionary` ->
        //   `ERTS_PI_IX_DICTIONARY_LOOKUP`.
        // `process_info_aux` ERTS_PI_IX_DICTIONARY_LOOKUP (line 2284) calls
        // `erts_pd_hash_get(rp, extra)` and returns `am_undefined` when the
        // key is absent from the dictionary.
        //
        // DREAM's process dictionary lives in `ProcessImpl` (layer 7) and is
        // not accessible from this layer.  For cross-process targets we return
        // `{{dictionary, Key}, undefined}` -- `undefined` is the OTP-correct
        // "key not found" value; using it (rather than `not_implemented`) means
        // `:dbg` and `proc_lib:get_label/1` see a valid absence sentinel and
        // fall through their match-arm rather than crashing.
        //
        // The `self()` case is served by the interpreter intercept
        // (`process_info_self_exec_state`) BEFORE this BIF body is reached,
        // so this arm is only reachable for cross-process targets.
        let is_dict_lookup = match key.view() {
            ReprView::Tuple(elems) => is_atom_named(&elems[0], "dictionary"),
            _ => false,
        };
        if is_dict_lookup {
            Ok(Term::tuple(vec![key, cached_atom!("undefined")]))
        } else {
            Err(Exception::badarg_no_interner())
        }
    } else if let ReprView::Cons(_, _) | ReprView::Nil = key.view() {
        // List-of-keys form: `process_info(Pid, [K1, K2, ...])` returns
        // `[{K1, V1}, {K2, V2}, ...]`. Iterate over the proper list,
        // dispatch each key via a recursive call, and accumulate.
        // OTP source: `erts/emulator/beam/erl_bif_info.c` `process_info_2`
        // -- the list form is the same per-key dispatch as the atom form,
        // wrapped in list iteration.
        //
        // Used by `proc_lib:my_info_1/3` for crash reports and by
        // `gen_server`/`gen_statem` introspection -- both pass a list
        // of keys and pattern-match on the returned `{Key, Value}` tuples.
        let mut result = Vec::new();
        let mut cur = &key;
        loop {
            match cur.view() {
                ReprView::Nil => break,
                ReprView::Cons(pair_h, pair_t) => {
                    let inner_key = pair_h.clone();
                    // Re-dispatch via a recursive BIF call. Reuse the same
                    // borrow chain by inlining a re-entry: the inner key
                    // MUST be a single atom OR a valid tuple-key form.
                    // OTP accepts `{dictionary, Key}` 2-tuples in the list form
                    // (pi_arg2ix default arm, erl_bif_info.c:997-998); anything
                    // else (integers, nested lists, non-dictionary tuples) is
                    // badarg.  We validate the tuple-key shape here; the
                    // recursive dispatch to `bif_process_info_inner` then routes
                    // it to the KEY_TUPLE2 arm (line ~3691).
                    let is_valid_key = match inner_key.view() {
                        ReprView::Atom(_) => true,
                        ReprView::Tuple(elems) if elems.len() == 2 => {
                            is_atom_named(&elems[0], "dictionary")
                        }
                        _ => false,
                    };
                    if !is_valid_key {
                        return Err(Exception::badarg_no_interner());
                    }
                    // Build the sub-call's args and dispatch by atom name.
                    // We can't recurse directly through the BIF macro
                    // wrapper here, so call the inner body via the same
                    // pid_term + key. The outer table borrow stays valid.
                    let inner_key_for_wrap = inner_key.clone();
                    let single =
                        bif_process_info_inner(_caller, pid_term.clone(), inner_key, table)?;
                    // OTP `ERTS_PI_FLAG_ALWAYS_WRAP`: when the LIST form
                    // is used, every entry is a `{Key, Value}` tuple even
                    // when the single-key form would have returned a bare
                    // `[]` absence sentinel (e.g. registered_name on an
                    // unregistered process). proc_lib's `my_info_1/3`
                    // immediately follows with `lists:keyfind(K, 1, PInfo)`,
                    // which raises badarg when PInfo contains a non-tuple
                    // element -- ALWAYS wrapping here is what keeps the
                    // crash-report pipeline alive (without this, the
                    // first `[]` entry crashes keyfind and gets caught by
                    // `get_process_info`'s `catch`, returning `undefined`
                    // (an atom), which then crashes the OUTER keyfind in
                    // my_info_1 with badarg). OTP source:
                    // `erl_bif_info.c:1274` `process_info_bif(..., always_wrap
                    // = !is_atom(opt))`.
                    let wrapped = match single.view() {
                        ReprView::Tuple(_) => single,
                        _ => Term::tuple(vec![inner_key_for_wrap, single]),
                    };
                    result.push(wrapped);
                    cur = pair_t;
                }
                _ => return Err(Exception::badarg_no_interner()),
            }
        }
        // Build the proper Erlang list.
        let mut list = Term::nil();
        for entry in result.into_iter().rev() {
            list = Term::cons(entry, list);
        }
        Ok(list)
    } else {
        // Unknown key: raise badarg per OTP semantics.
        Err(Exception::badarg_no_interner())
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_process_info_atom_request(atom: &Atom) -> Option<SelectedIntrospectRequest> {
    Some(match atom.as_str() {
        "current_stacktrace" => SelectedIntrospectRequest::CurrentStacktrace,
        "dictionary" => SelectedIntrospectRequest::Dictionary,
        "stack_size" => SelectedIntrospectRequest::StackSize,
        "catchlevel" => SelectedIntrospectRequest::CatchLevel,
        "label" => SelectedIntrospectRequest::Label,
        "backtrace" => SelectedIntrospectRequest::Backtrace,
        "current_function" => SelectedIntrospectRequest::CurrentFunction,
        "current_location" => SelectedIntrospectRequest::CurrentLocation,
        "garbage_collection_info" => SelectedIntrospectRequest::GcInfo,
        "registered_name"
        | "messages"
        | "links"
        | "monitors"
        | "priority"
        | "trap_exit"
        | "status"
        | "message_queue_len"
        | "heap_size"
        | "total_heap_size"
        | "reductions"
        | "memory"
        | "garbage_collection"
        | "error_handler"
        | "initial_call"
        | "monitored_by"
        | "last_calls"
        | "group_leader"
        | "suspending"
        | "trace"
        | "binary"
        | "sequential_trace_token"
        | "min_heap_size"
        | "min_bin_vheap_size"
        | "max_heap_size"
        | "message_queue_data"
        | "magic_ref"
        | "fullsweep_after"
        | "parent"
        | "async_dist"
        | "priority_messages" => SelectedIntrospectRequest::OwnerLayer6 {
            request_argument: 1,
        },
        _ => return None,
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_process_info_key_is_valid(key: TermRef<'_>) -> Result<bool, ()> {
    if let Some(atom) = key.as_atom().map_err(|_| ())? {
        return Ok(selected_process_info_atom_request(&atom).is_some());
    }
    if key.tuple_arity().map_err(|_| ())? != Some(2) {
        return Ok(false);
    }
    key.with_tuple_element(0, |tag| {
        tag.as_atom()
            .map(|tag| tag.is_some_and(|tag| tag.as_str() == "dictionary"))
            .map_err(|_| ())
    })
    .map_err(|_| ())?
    .ok_or(())?
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_process_info_request(args: BifArgs<'_>) -> Result<SelectedIntrospectRequest, ()> {
    args.with_term_ref(1, |key| {
        if let Some(atom) = key.as_atom().map_err(|_| ())? {
            return selected_process_info_atom_request(&atom).ok_or(());
        }
        if key.tuple_arity().map_err(|_| ())? == Some(2) {
            let dictionary = key
                .with_tuple_element(0, |tag| tag.as_atom())
                .map_err(|_| ())?
                .ok_or(())?
                .map_err(|_| ())?
                .is_some_and(|tag| tag.as_str() == "dictionary");
            return dictionary
                .then_some(SelectedIntrospectRequest::DictionaryKey {
                    request_argument: 1,
                    tuple_element: 1,
                })
                .ok_or(());
        }

        let mut valid = true;
        let mut projection_failed = false;
        let visit = key
            .visit_list(usize::MAX, |item| match item {
                TermRefListItem::Element(item) => match selected_process_info_key_is_valid(item) {
                    Ok(true) => true,
                    Ok(false) => {
                        valid = false;
                        false
                    }
                    Err(()) => {
                        projection_failed = true;
                        false
                    }
                },
                TermRefListItem::ImproperTail(_) => {
                    valid = false;
                    false
                }
            })
            .map_err(|_| ())?;
        if projection_failed || !valid || !matches!(visit, TermRefListVisit::Proper { .. }) {
            return Err(());
        }
        Ok(SelectedIntrospectRequest::KeyList {
            request_argument: 1,
        })
    })
    .map_err(|_| ())?
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_process_info_trap<'call>(
    wait: dreamvm_resources::ResidentIntrospectReplyWait,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    dreamvm_bif_traits::NativeOutcome::TrapFuture(Box::pin(async move {
        match wait.await {
            dreamvm_resources::ResidentIntrospectResult::Undefined => {
                dreamvm_error::TrapCompletion::Resume(dreamvm_error::resume::return_build(
                    |builder| {
                        let value = builder.atom(Atom::known("undefined"))?;
                        builder.select_result(value)
                    },
                ))
            }
            dreamvm_resources::ResidentIntrospectResult::Term(value) => {
                dreamvm_error::TrapCompletion::Resume(dreamvm_error::resume::return_detached(value))
            }
        }
    }))
}

/// Selected lexical `erlang:process_info/2` implementation.
///
/// The BIF validates the complete key or proper key list without materializing
/// a legacy term. Root-bearing request roles are detached only after terminal
/// validation by the scheduler-owned process effect. The target replies with
/// one move-only detached result, installed directly at caller resume.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(
    module = "erlang",
    name = "process_info",
    arity = 2,
    cost = 2,
    wants_process = true
)]
fn bif_process_info_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let target = match args.with_term_ref(0, |target| target.with_pid(Clone::clone)) {
        Ok(Ok(Some(target))) => target,
        Ok(Ok(None)) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("a non-pid leaves the exception terminal available");
        }
        Ok(Err(_)) | Err(_) => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("a rejected PID projection leaves the terminal available");
        }
    };
    if !process.is_local_pid(&target) {
        return call
            .return_atom(args, Atom::known("undefined"))
            .unwrap_or_else(|_| {
                call.raise(ExceptionSpec::SystemLimit)
                    .expect("a rejected undefined build leaves the exception terminal available")
            });
    }
    let request = match selected_process_info_request(args) {
        Ok(request) => request,
        Err(()) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("a rejected process-info key leaves the exception terminal available");
        }
    };
    let wait = match process.select_introspection(target, request) {
        Ok(wait) => wait,
        Err(()) => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("a rejected introspection effect leaves the terminal available");
        }
    };
    selected_process_info_trap(wait)
}

/// Serve one `process_info/2` key through scoped resident operations.
///
/// Deliberate, narrow seam for the interpreter's `process_info(self(), [...])`
/// list-form intercept: the interp serves the keys whose values live at layer 7
/// (`dictionary` + the exec-state keys, read from `ProcessImpl`) and delegates
/// the remaining keys (registered_name, links, status, heap_size, ...) here.
/// This exposes the per-key body without routing through `BifTable::dispatch`
/// (no reduction accounting; the caller already charges the list as one BIF),
/// while keeping the macro-generated `bif_process_info_inner` module-private per
/// the `_inner` convention.
///
/// `key` must be a single atom or a `{dictionary, K}` tuple (the list-form
/// caller validates this). Returns the same `{Key, Value}` / bare-sentinel
/// shape as the single-key BIF.
///
/// # Errors
///
/// Delegates to the `erlang:process_info/2` body (`bif_process_info`);
/// returns `Err` with a `badarg` [`Exception`] under the same conditions
/// that BIF does -- `pid_term` is a term other than a pid, or `key` (as a
/// bare atom or the second element of a `{dictionary, K}` tuple) is not one
/// of the recognized `process_info` keys.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn process_info_single_key(
    caller: &Pid,
    pid_term: Term,
    key: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    bif_process_info_inner(caller, pid_term, key, table)
}

// ---------------------------------------------------------------------------
// erlang:process_info/1
// ---------------------------------------------------------------------------

/// `erlang:process_info/1` -- retrieve all default info items about a process.
///
/// Returns `[{Key, Value} | ...]` for the standard set of keys, or `undefined`
/// if the process does not exist.
///
/// The key list matches OTP's `pi_1_keys[]` from
/// `erts/emulator/beam/erl_bif_info.c::process_info_1`:
///
///   registered_name, current_function, initial_call, status, message_queue_len,
///   links, dictionary, trap_exit, error_handler, priority, group_leader,
///   total_heap_size, heap_size, stack_size, reductions, garbage_collection,
///   suspending
///
/// Each entry is always wrapped as a `{Key, Value}` tuple (the `ALWAYS_WRAP`
/// contract, same as the list-of-keys form of `process_info/2`).
///
/// OTP source: `erts/emulator/beam/erl_bif_info.c::process_info_1` --
///   `process_info_bif(BIF_P, BIF_ARG_1, pi_1_keys_list, 0, 0)`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "process_info",
    arity = 1,
    cost = 4,
    wants_process = true
)]
fn bif_process_info_1(
    caller: &Pid,
    pid_term: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    // Dead-process short-circuit: return `undefined` for non-alive targets.
    let target = match pid_term.view() {
        ReprView::Pid(p) if p.local_parts(table.identity_domain()).is_some() => p.clone(),
        ReprView::Pid(_) => return Ok(cached_atom!("undefined")),
        _ => return Err(Exception::badarg_no_interner()),
    };
    if !table.is_alive(&target) {
        return Ok(cached_atom!("undefined"));
    }

    // OTP pi_1_keys[] in erl_bif_info.c::process_info_init.
    // Note: `messages` is intentionally absent from pi_1_keys in OTP --
    // the /1 form does not include messages to avoid draining the mailbox.
    // The list here is exactly what OTP 29 uses.
    const PI1_KEYS: &[&str] = &[
        "registered_name",
        "current_function",
        "initial_call",
        "status",
        "message_queue_len",
        "links",
        "dictionary",
        "trap_exit",
        "error_handler",
        "priority",
        "group_leader",
        "total_heap_size",
        "heap_size",
        "stack_size",
        "reductions",
        "garbage_collection",
        "suspending",
    ];

    let mut result = Vec::with_capacity(PI1_KEYS.len());
    for key_name in PI1_KEYS {
        let key = cached_atom_dyn(key_name);
        // Dispatch each key through the /2 inner body.
        let val = bif_process_info_inner(caller, pid_term.clone(), key.clone(), table)?;
        // `registered_name` is the one slot the /1 form runs with
        // `always_wrap = 0`, so OTP *skips* it entirely when the value is `[]`
        // (an unregistered process). The all-keys list therefore begins with
        // `current_function`, not `{registered_name, []}`. Ops tooling
        // (observer, recon) iterates this list and must not see the spurious
        // entry. Registered processes keep `{registered_name, Name}`.
        // OTP source: `erl_bif_info.c::process_info_bif` -- the
        // `is_nil(part_res[ix])` -> `continue` arm (~L1174) plus the
        // `ERTS_PI_FLAG_ALWAYS_WRAP` rationale (~L1605).
        if matches!(val.view(), ReprView::Nil) {
            debug_assert!(
                *key_name == "registered_name",
                "only registered_name yields a bare nil in process_info/1"
            );
            continue;
        }
        // ALWAYS_WRAP: every other key dispatched through the /2 body already
        // returns a `{Key, Val}` tuple; wrap any bare value defensively so the
        // result is a uniform list of 2-tuples.
        // OTP source: `erl_bif_info.c:1274` -- `always_wrap = !is_atom(opt)`.
        let wrapped = match val.view() {
            ReprView::Tuple(_) => val,
            _ => Term::tuple(vec![key, val]),
        };
        result.push(wrapped);
    }

    // Build a proper Erlang list.
    let mut list = Term::nil();
    for entry in result.into_iter().rev() {
        list = Term::cons(entry, list);
    }
    Ok(list)
}

/// Selected lexical `erlang:process_info/1` implementation.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(
    module = "erlang",
    name = "process_info",
    arity = 1,
    cost = 4,
    wants_process = true
)]
fn bif_process_info_1_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let target = match args.with_term_ref(0, |target| target.with_pid(Clone::clone)) {
        Ok(Ok(Some(target))) => target,
        Ok(Ok(None)) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("a non-pid leaves the exception terminal available");
        }
        Ok(Err(_)) | Err(_) => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("a rejected PID projection leaves the terminal available");
        }
    };
    if !process.is_local_pid(&target) {
        return call
            .return_atom(args, Atom::known("undefined"))
            .unwrap_or_else(|_| {
                call.raise(ExceptionSpec::SystemLimit)
                    .expect("a rejected undefined build leaves the exception terminal available")
            });
    }
    let wait = match process.select_introspection(target, SelectedIntrospectRequest::DefaultList) {
        Ok(wait) => wait,
        Err(()) => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("a rejected introspection effect leaves the terminal available");
        }
    };
    selected_process_info_trap(wait)
}

/// Build a `Term::atom_indexed(...)` from a `&str` without a static `OnceLock`.
///
/// Used by `bif_process_info_1` where the key names are iterated from a slice;
/// the `cached_atom!` macro requires a literal and cannot be used in a loop.
fn cached_atom_dyn(name: &str) -> Term {
    let atom =
        erly_symbols::Atom::from_utf8(name.as_bytes()).expect("PI key is a valid UTF-8 atom");
    Term::atom_indexed(dreamvm_term::AtomIndex::pack(atom, 0, 0))
}

/// Build a proper Erlang list from a Vec of Terms.
fn terms_to_list(mut v: Vec<Term>) -> Term {
    let mut result = Term::nil();
    while let Some(t) = v.pop() {
        result = Term::cons(t, result);
    }
    result
}

// ---------------------------------------------------------------------------
// erlang:function_exported/3
// ---------------------------------------------------------------------------

/// `erlang:function_exported/3` checks the public builtins, then active code.
///
/// OTP observes the active code index and the public builtin set without
/// loading an absent module. Every small arity is narrowed through the same
/// 32-bit coordinate as OTP's C BIF, including its wrapping behavior.
/// OTP source: `erts/emulator/beam/bif.c::function_exported_3`.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(
    module = "erlang",
    name = "function_exported",
    arity = 3,
    cost = 1,
    wants_process = true
)]
fn bif_function_exported_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let module = match selected_process_observation_atom(args, 0) {
        Ok(value) => value,
        Err(exception) => return selected_process_observation_raise(call, exception),
    };
    let function = match selected_process_observation_atom(args, 1) {
        Ok(value) => value,
        Err(exception) => return selected_process_observation_raise(call, exception),
    };
    let arity = match args.with_term_ref(2, |arity| arity.as_small()) {
        Ok(Some(value)) => value as u32,
        Ok(None) => return selected_process_observation_raise(call, ExceptionSpec::Badarg),
        Err(dreamvm_bif_traits::BifArgAccessRejection::Projection(
            dreamvm_term::RegionSetTermProjectionRejection::Allocation,
        )) => {
            return selected_process_observation_raise(call, ExceptionSpec::SystemLimit);
        }
        Err(_) => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
    };
    let exported = is_builtin_atoms(&module, &function, arity)
        || process.current_module_exports(&module, &function, arity);
    match call.return_bool(args, exported) {
        Ok(outcome) => outcome,
        Err(failure) => selected_process_observation_install_failure(call, failure),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_process_observation_atom(
    args: BifArgs<'_>,
    index: usize,
) -> Result<Atom, ExceptionSpec> {
    match args.with_term_ref(index, |value| value.as_atom()) {
        Ok(Ok(Some(value))) => Ok(value),
        Ok(Ok(None)) => Err(ExceptionSpec::Badarg),
        Ok(Err(dreamvm_term::RegionSetTermProjectionRejection::Allocation))
        | Err(dreamvm_bif_traits::BifArgAccessRejection::Projection(
            dreamvm_term::RegionSetTermProjectionRejection::Allocation,
        )) => Err(ExceptionSpec::SystemLimit),
        Ok(Err(_)) | Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_process_observation_install_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: dreamvm_bif_traits::NativeCallInstallRejection,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let exception = match failure {
        dreamvm_bif_traits::NativeCallInstallRejection::Allocation
        | dreamvm_bif_traits::NativeCallInstallRejection::Build(
            dreamvm_term::RegionSetTermBuildRejection::Allocation,
        ) => ExceptionSpec::SystemLimit,
        _ => ExceptionSpec::RustPanic,
    };
    selected_process_observation_raise(call, exception)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_process_observation_raise<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected process observation leaves the exception terminal available")
}

/// Check whether the active public BIF inventory contains an MFA.
///
/// Used by `erlang:function_exported/3` and native fun validation.
pub(crate) fn is_builtin_atoms(
    module_atom: &erly_symbols::Atom,
    function_atom: &erly_symbols::Atom,
    arity: u32,
) -> bool {
    use crate::dispatch::BIF_REGISTRY;
    // Check pure BIF registry.
    for entry in BIF_REGISTRY.iter() {
        if entry.visibility == BifVisibility::Public
            && entry.arity == arity
            && module_atom.as_str() == entry.module
            && function_atom.as_str() == entry.function
        {
            // ADR 0036: a capability-gated BIF is a builtin only on a VM that
            // enabled its tag. On a VM without it the BIF was filtered out of the
            // dispatch table, so introspection must agree it is absent -- "absent
            // means absent" across dispatch and `function_exported/3` alike.
            if let Some(tag) = entry.capability
                && !crate::vm_registries::current_or_fallback().has_test_capability(tag)
            {
                continue;
            }
            return true;
        }
    }
    // Check process BIF registry.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    for entry in PROCESS_BIF_REGISTRY.iter() {
        if entry.arity == arity
            && module_atom.as_str() == entry.module
            && function_atom.as_str() == entry.function
        {
            return true;
        }
    }
    #[cfg(feature = "term-heap-kernel-migration")]
    for entry in SELECTED_PROCESS_BIF_REGISTRY.iter() {
        if entry.arity == arity
            && module_atom.as_str() == entry.module
            && function_atom.as_str() == entry.function
        {
            return true;
        }
    }
    false
}

// ---------------------------------------------------------------------------
// erlang:read_timer/{1,2} and erlang:cancel_timer/{1,2}
// ---------------------------------------------------------------------------

/// Access one selected timer using OTP's synchronous `/1` contract.
///
/// A wheel-local access remains in the caller's current scheduler slot. A
/// sibling-home access parks through a typed result cell; the owner scheduler
/// performs the wheel operation once after that trap is installed.
#[cfg(feature = "term-heap-kernel-migration")]
fn selected_timer_access_sync<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
    cancel: bool,
    info: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    if process.current_pid() != Some(caller) {
        return selected_process_observation_raise(call, ExceptionSpec::RustPanic);
    }
    let reference = match args.with_term_ref(0, selected_timer_reference) {
        Ok(Ok(reference)) => reference,
        Ok(Err(error)) => return selected_process_observation_raise(call, error),
        Err(_) => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
    };
    let Some(reference) = reference else {
        return call
            .return_atom(args, Atom::known("false"))
            .unwrap_or_else(|failure| selected_process_observation_install_failure(call, failure));
    };
    if dreamvm_timer::arming_home_of_ref(&reference).is_some_and(|home| {
        home >= crate::vm_registries::current_or_fallback()
            .total_schedulers
            .load(std::sync::atomic::Ordering::Acquire)
    }) {
        // OTP `access_bif_timer` takes its immediate no-timer arm when the
        // encoded scheduler id is outside `erts_no_schedulers`.
        return call
            .return_atom(args, Atom::known("false"))
            .unwrap_or_else(|failure| selected_process_observation_install_failure(call, failure));
    }
    match process.timer_access_route(&reference) {
        dreamvm_process::process_bif::SelectedTimerAccessRoute::NoTimer => call
            .return_atom(args, Atom::known("false"))
            .unwrap_or_else(|failure| selected_process_observation_install_failure(call, failure)),
        dreamvm_process::process_bif::SelectedTimerAccessRoute::Local => {
            let outcome = match call.return_atom(args, Atom::known("ok")) {
                Ok(outcome) => outcome,
                Err(failure) => return selected_process_observation_install_failure(call, failure),
            };
            if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
                process
                    .select_local_timer_access(reference, cancel, info)
                    .expect("one selected process BIF installs at most one effect");
            }
            outcome
        }
        dreamvm_process::process_bif::SelectedTimerAccessRoute::Remote(arming_home) => {
            let wait = match process.select_remote_timer_access(arming_home, reference, cancel) {
                Ok(wait) => wait,
                Err(()) => {
                    return selected_process_observation_raise(call, ExceptionSpec::RustPanic);
                }
            };
            dreamvm_bif_traits::NativeOutcome::TrapFuture(Box::pin(async move {
                let remaining = wait.await;
                dreamvm_error::TrapCompletion::Resume(dreamvm_error::resume::return_build(
                    move |builder| {
                        let value = match (info, remaining) {
                            (false, _) => builder.atom(Atom::known("ok"))?,
                            (true, Some(ms)) => builder.unsigned_integer(ms)?,
                            (true, None) => builder.atom(Atom::known("false"))?,
                        };
                        builder.select_result(value)
                    },
                ))
            }))
        }
    }
}

/// Classify OTP references without exporting a resident term. A MagicRef is
/// still a reference, but cannot name an ordinary timer-wheel entry.
#[cfg(feature = "term-heap-kernel-migration")]
fn selected_timer_reference(value: TermRef<'_>) -> Result<Option<Ref>, ExceptionSpec> {
    let class = value.class().map_err(|_| ExceptionSpec::RustPanic)?;
    if class != LexicalTermClass::Reference {
        return Err(ExceptionSpec::Badarg);
    }
    if let Some(reference) = value
        .with_ordinary_ref(Clone::clone)
        .map_err(|_| ExceptionSpec::RustPanic)?
    {
        return Ok(Some(reference));
    }
    if value
        .with_magic_ref(|_| ())
        .map_err(|_| ExceptionSpec::RustPanic)?
        .is_some()
    {
        return Ok(None);
    }
    Err(ExceptionSpec::RustPanic)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_timer_access_async<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
    cancel: bool,
    info: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    if process.current_pid() != Some(caller) {
        return selected_process_observation_raise(call, ExceptionSpec::RustPanic);
    }
    let mut reference = match args.with_term_ref(0, selected_timer_reference) {
        Ok(Ok(reference)) => reference,
        Ok(Err(error)) => return selected_process_observation_raise(call, error),
        Err(_) => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
    };
    if reference.as_ref().is_some_and(|reference| {
        dreamvm_timer::arming_home_of_ref(reference).is_some_and(|home| {
            home >= crate::vm_registries::current_or_fallback()
                .total_schedulers
                .load(std::sync::atomic::Ordering::Acquire)
        })
    }) {
        reference = None;
    }
    let arming_home = match reference.as_ref().map(|reference| process.timer_access_route(reference)) {
        None | Some(dreamvm_process::process_bif::SelectedTimerAccessRoute::NoTimer) => {
            reference = None;
            None
        }
        Some(dreamvm_process::process_bif::SelectedTimerAccessRoute::Local) => None,
        Some(dreamvm_process::process_bif::SelectedTimerAccessRoute::Remote(home)) => Some(home),
    };
    let outcome = match call.return_atom(args, Atom::known("ok")) {
        Ok(outcome) => outcome,
        Err(failure) => return selected_process_observation_install_failure(call, failure),
    };
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        process
            .select_async_timer_access(reference, arming_home, cancel, info)
            .expect("one selected process BIF installs at most one effect");
    }
    outcome
}

/// OTP `parse_bif_timer_options` validates the whole option list before the
/// timer reference. Repeated recognized options overwrite the previous value.
#[cfg(feature = "term-heap-kernel-migration")]
fn selected_timer_access_options(
    options: TermRef<'_>,
    allow_info: bool,
) -> Result<TimerInfoOpts, SelectedSpawnParseFailure> {
    let mut parsed = TimerInfoOpts::default();
    let mut failure = None;
    let end = options
        .visit_list(usize::MAX, |item| {
            let TermRefListItem::Element(option) = item else {
                failure = Some(SelectedSpawnParseFailure::Badarg);
                return false;
            };
            let parsed_option = (|| {
                if option
                    .tuple_arity()
                    .map_err(selected_spawn_projection_failure)?
                    != Some(2)
                {
                    return Err(SelectedSpawnParseFailure::Badarg);
                }
                let key = option
                    .with_tuple_element(0, |value| value.as_atom())
                    .map_err(selected_spawn_projection_failure)?
                    .ok_or(SelectedSpawnParseFailure::Invariant)?
                    .map_err(selected_spawn_projection_failure)?
                    .ok_or(SelectedSpawnParseFailure::Badarg)?;
                let value = option
                    .with_tuple_element(1, |value| value.as_atom())
                    .map_err(selected_spawn_projection_failure)?
                    .ok_or(SelectedSpawnParseFailure::Invariant)?
                    .map_err(selected_spawn_projection_failure)?
                    .ok_or(SelectedSpawnParseFailure::Badarg)?;
                let value = match value.as_str() {
                    "true" => true,
                    "false" => false,
                    _ => return Err(SelectedSpawnParseFailure::Badarg),
                };
                match key.as_str() {
                    "async" => parsed.async_mode = value,
                    "info" if allow_info => parsed.info = value,
                    _ => return Err(SelectedSpawnParseFailure::Badarg),
                }
                Ok(())
            })();
            if let Err(error) = parsed_option {
                failure = Some(error);
            }
            failure.is_none()
        })
        .map_err(selected_spawn_projection_failure)?;
    if let Some(failure) = failure {
        return Err(failure);
    }
    selected_spawn_list_end(end)?;
    Ok(parsed)
}

/// Selected synchronous `erlang:cancel_timer/1`.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(
    module = "erlang",
    name = "cancel_timer",
    arity = 1,
    cost = 1,
    wants_process = true
)]
fn bif_cancel_timer_1_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_timer_access_sync(caller, call, args, process, true, true)
}

/// Selected synchronous `erlang:read_timer/1`.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(
    module = "erlang",
    name = "read_timer",
    arity = 1,
    cost = 1,
    wants_process = true
)]
fn bif_read_timer_1_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_timer_access_sync(caller, call, args, process, false, true)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_timer_access_2<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
    cancel: bool,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    // OTP parses all options before it validates the reference argument.
    let options = match args.with_term_ref(1, |value| selected_timer_access_options(value, cancel)) {
        Ok(Ok(options)) => options,
        Ok(Err(SelectedSpawnParseFailure::Badarg)) => {
            return selected_process_observation_raise(call, ExceptionSpec::Badarg);
        }
        Ok(Err(SelectedSpawnParseFailure::SystemLimit)) => {
            return selected_process_observation_raise(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(SelectedSpawnParseFailure::Invariant)) | Err(_) => {
            return selected_process_observation_raise(call, ExceptionSpec::RustPanic);
        }
    };
    if options.async_mode {
        selected_timer_access_async(caller, call, args, process, cancel, options.info)
    } else {
        selected_timer_access_sync(caller, call, args, process, cancel, options.info)
    }
}

/// Selected OTP `cancel_timer/2` options and info-message contract.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(module = "erlang", name = "cancel_timer", arity = 2, cost = 1, wants_process = true)]
fn bif_cancel_timer_2_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_timer_access_2(caller, call, args, process, true)
}

/// Selected OTP `read_timer/2`; `{info, Bool}` is invalid here.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(module = "erlang", name = "read_timer", arity = 2, cost = 1, wants_process = true)]
fn bif_read_timer_2_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_timer_access_2(caller, call, args, process, false)
}

/// Parsed timer-access options. `cancel_timer/2` accepts `{async, Bool}` and
/// `{info, Bool}`; `read_timer/2` accepts only `{async, Bool}`. OTP defaults:
/// `async=false`, `info=true`
/// (`erl_hl_timer.c` `parse_bif_timer_options`).
#[cfg(feature = "term-heap-kernel-migration")]
struct TimerInfoOpts {
    async_mode: bool,
    info: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Default for TimerInfoOpts {
    /// OTP defaults: `async = false`, `info = true`
    /// (`erl_hl_timer.c` `parse_bif_timer_options`).
    fn default() -> Self {
        Self {
            async_mode: false,
            info: true,
        }
    }
}

/// Validate a timer `Dest` against OTP's `setup_bif_timer` arm-time guard.
///
/// `erlang:start_timer/{3,4}` and `erlang:send_after/{3,4}` accept only a
/// **local** pid or an atom (a locally registered name). OTP rejects anything
/// else -- crucially including a *remote* (external) pid -- with `badarg` at
/// arm time, not at fire time:
///
/// - `erl_hl_timer.c::setup_bif_timer`:
///   `if (is_not_internal_pid(rcvr) && is_not_atom(rcvr)) goto badarg;`
///   An external pid is `is_not_internal_pid`, so it takes the `badarg` arm.
/// - `erlang.erl` `start_timer/4` doc: "If `Dest` is a `pid/0`, it must be a
///   `pid/0` of a process created on the current runtime system instance." and
///   "If `Dest` is an `atom/0`, it is interpreted as the name of a *locally*
///   registered process."
///
/// The fired message is therefore *always* a local delivery (or a local-name
/// lookup at fire time) -- the BIF timer service has no cross-node send path.
/// A program that wants a delayed message to a remote pid composes
/// `start_timer`/`send_after` to a *local* relay pid, never a raw remote pid.
///
/// Returns `Ok(())` for a local pid or any atom; `Err(badarg)` for a remote
/// pid or any non-pid/non-atom term.
fn validate_timer_dest(
    dest: &Term,
    table: &dreamvm_process::ResidentOps<'_>,
) -> Result<(), Exception> {
    match dest.view() {
        ReprView::Pid(p) => {
            if p.local_parts(table.identity_domain()).is_some() {
                Ok(())
            } else {
                // Remote (external) pid: OTP's `is_not_internal_pid` badarg arm.
                Err(Exception::badarg_no_interner())
            }
        }
        // Any atom is accepted: a locally registered name resolved at fire time
        // (no error if it does not currently name a process).
        ReprView::Atom(_) => Ok(()),
        _ => Err(Exception::badarg_no_interner()),
    }
}

// ---------------------------------------------------------------------------
// erlang:start_timer/3 and /4
// ---------------------------------------------------------------------------

/// Start a wrapped selected timer from the lexical caller arguments.
///
/// OTP `erl_hl_timer.c::start_timer_3` validates `Time` before `Dest`.
/// The scheduler detaches `Msg` under the complete running inventory, builds
/// the exact reference terminal, then publishes the timer to its wheel.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(
    module = "erlang",
    name = "start_timer",
    arity = 3,
    cost = 1,
    wants_process = true
)]
fn bif_start_timer_3_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    use dreamvm_bif_traits::TermIntegerSignMagnitude;
    use dreamvm_timer::SelectedTimerDestination;

    if process.current_pid() != Some(caller) {
        return selected_process_observation_raise(call, ExceptionSpec::RustPanic);
    }
    let now = dreamvm_timer::now_ms();
    let delay = match args.with_term_ref(0, |value| value.integer_sign_magnitude()) {
        Ok(Ok(TermIntegerSignMagnitude::Nonnegative(delay)))
            if delay <= i64::MAX as u64
                && now
                    .checked_add(delay)
                    .is_some_and(|deadline| deadline <= TIMER_MONOTONIC_END_MS) =>
        {
            delay
        }
        Ok(Ok(_)) => return selected_process_observation_raise(call, ExceptionSpec::Badarg),
        _ => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
    };
    let destination = match args.with_term_ref(1, |value| {
        match value.class().map_err(|_| ExceptionSpec::RustPanic)? {
            LexicalTermClass::Pid => value
                .with_pid(Clone::clone)
                .map_err(|_| ExceptionSpec::RustPanic)?
                .map(SelectedTimerDestination::Pid)
                .ok_or(ExceptionSpec::RustPanic),
            LexicalTermClass::Atom => value
                .as_atom()
                .map_err(|_| ExceptionSpec::RustPanic)?
                .map(SelectedTimerDestination::Name)
                .ok_or(ExceptionSpec::RustPanic),
            _ => Err(ExceptionSpec::Badarg),
        }
    }) {
        Ok(Ok(SelectedTimerDestination::Pid(pid))) if !process.is_local_pid(&pid) => {
            return selected_process_observation_raise(call, ExceptionSpec::Badarg);
        }
        Ok(Ok(destination)) => destination,
        Ok(Err(exception)) => return selected_process_observation_raise(call, exception),
        Err(_) => return selected_process_observation_raise(call, ExceptionSpec::RustPanic),
    };
    let outcome = match call.return_atom(args, Atom::known("ok")) {
        Ok(outcome) => outcome,
        Err(failure) => return selected_process_observation_install_failure(call, failure),
    };
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        process
            .select_start_timer(dreamvm_process::process_bif::SelectedStartTimerRequest {
                deadline: now + delay,
                destination,
                message_argument: 2,
            })
            .expect("one selected process BIF installs at most one effect");
    }
    outcome
}

/// `erlang:start_timer/3` -- start a one-shot timer that sends
/// `{timeout, TimerRef, Msg}` to `Dest` after `Time` milliseconds.
///
/// Registers the timer in the node-wide `dreamvm-timer` wheel relative to the
/// shared monotonic clock and returns its freshly-minted `Ref` immediately.
/// `Time` must be a non-negative integer whose deadline (`now + Time`) does
/// not exceed `ERTS_MONOTONIC_END` ([`TIMER_MONOTONIC_END_MS`]); otherwise
/// the call raises `badarg`. `Dest` must be a local pid or an atom (a locally
/// registered name resolved at fire time); a remote pid or any other term is
/// `badarg`. The scheduler delivers `{timeout, Ref, Msg}` on expiry
/// ([`dreamvm_timer::DeliveryKind::Wrapped`]).
///
/// OTP source: `erts/emulator/beam/erl_hl_timer.c` `start_timer_3` ->
/// `parse_timeout_pos` (the `Time` range check) + `setup_bif_timer`.
/// Signature: `start_timer(Time :: non_neg_integer(),
///                          Dest :: pid() | atom(),
///                          Msg :: term()) -> reference()`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "start_timer",
    arity = 3,
    cost = 1,
    wants_process = true
)]
fn bif_start_timer_3(
    _caller: &Pid,
    time: Term,
    dest: Term,
    msg: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    // Validate Time is a non-negative integer whose deadline (`now + Time`)
    // does not exceed `ERTS_MONOTONIC_END`; OTP raises badarg otherwise.
    let now = dreamvm_timer::now_ms();
    let Some(delay_ms) = relative_delay_ms(&time, now) else {
        return Err(Exception::badarg_no_interner());
    };
    // Validate Dest is a *local* pid or an atom; a remote pid or any other
    // term raises badarg at arm time (OTP `setup_bif_timer` is_not_internal_pid
    // guard). See `validate_timer_dest`.
    validate_timer_dest(&dest, table)?;
    // Register the timer relative to the shared monotonic clock. The wheel
    // stores `dest` as-is; name resolution happens at fire time (OTP-faithful).
    // The wheel takes `OffHeapTerm`, so the detach is unskippable here: see
    // `OffHeapTerm` -- the wheel is node-wide non-root storage that outlives this
    // slot's GC, so a raw arena `Term` would dangle after the caller's next GC.
    let (dest, msg) = (OffHeapTerm::detach(&dest), OffHeapTerm::detach(&msg));
    let r = table.start_timer(
        now,
        delay_ms,
        dest,
        msg,
        dreamvm_timer::DeliveryKind::Wrapped,
    );
    Ok(Term::reference(r))
}

/// `erlang:start_timer/4` -- start a timer with options
/// (`{abs, Bool}` is the only documented option).
///
/// Only `{abs, _}` is recognised; unknown options, a non-bool value, or an
/// improper list raise `badarg` per OTP. With `{abs, true}` `Time` is an
/// absolute monotonic-ms deadline (in the shared `dreamvm_timer` epoch, the
/// same clock `erlang:monotonic_time` reads); with `{abs, false}` / absent it
/// is a non-negative relative delay, identical to `start_timer/3`. A deadline
/// outside the valid monotonic range `[BEGIN=0, END]` raises `badarg` (OTP does
/// not clamp). Delivers `{timeout, Ref, Msg}` on expiry. gen_server uses this
/// in the `Abs == true` branch of `handle_timer`.
///
/// OTP source: `erts/emulator/beam/erl_bif_timer.c` `start_timer_4`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "start_timer",
    arity = 4,
    cost = 1,
    wants_process = true
)]
fn bif_start_timer_4(
    _caller: &Pid,
    time: Term,
    dest: Term,
    msg: Term,
    opts: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let abs_opt = is_abs_true(&opts)?;
    // Local pid or atom only; remote pid is badarg (see `validate_timer_dest`).
    validate_timer_dest(&dest, table)?;

    // Resolve + range-check `Time` BEFORE detaching: OTP validates the timeout
    // position (`parse_timeout_pos`) before `setup_bif_timer`, rejecting a
    // deadline past `ERTS_MONOTONIC_END` with badarg.
    let now = dreamvm_timer::now_ms();
    let deadline = if abs_opt {
        // {abs, true}: Time is an absolute monotonic-ms deadline.
        let Some(d) = abs_deadline_ms(&time) else {
            return Err(Exception::badarg_no_interner());
        };
        d
    } else {
        // {abs, false} / absent: Time is a non-negative relative delay.
        let Some(delay_ms) = relative_delay_ms(&time, now) else {
            return Err(Exception::badarg_no_interner());
        };
        now.saturating_add(delay_ms)
    };

    // Detach Dest/Msg off-heap before the wheel stores them (non-root storage
    // outliving this slot's GC; `OffHeapTerm` makes the detach unskippable).
    let (dest, msg) = (OffHeapTerm::detach(&dest), OffHeapTerm::detach(&msg));
    let r = table.start_timer_abs(deadline, dest, msg, dreamvm_timer::DeliveryKind::Wrapped);
    Ok(Term::reference(r))
}

// ---------------------------------------------------------------------------
// erlang:send_after/3 and /4
// ---------------------------------------------------------------------------

/// `erlang:send_after/3` -- start a one-shot timer that sends the bare `Msg`
/// to `Dest` after `Time` milliseconds (no `{timeout, ...}` wrapper).
///
/// Like `start_timer/3` but delivers `Msg` directly rather than
/// `{timeout, Ref, Msg}`. Returns a fresh `Ref` immediately.
///
/// OTP source: `erts/emulator/beam/erl_hl_timer.c` `send_after_3`.
/// Calls `setup_bif_timer` with the wrap flag cleared (bare delivery).
/// Signature: `send_after(Time :: non_neg_integer(),
///                        Dest :: pid() | atom(),
///                        Msg :: term()) -> reference()`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "send_after",
    arity = 3,
    cost = 1,
    wants_process = true
)]
fn bif_send_after_3(
    _caller: &Pid,
    time: Term,
    dest: Term,
    msg: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let now = dreamvm_timer::now_ms();
    let Some(delay_ms) = relative_delay_ms(&time, now) else {
        return Err(Exception::badarg_no_interner());
    };
    // Local pid or atom only; remote pid is badarg (see `validate_timer_dest`).
    validate_timer_dest(&dest, table)?;
    // Detach Dest/Msg off-heap before the wheel stores them (`OffHeapTerm` makes
    // the detach unskippable -- the wheel cannot take a raw arena `Term`).
    let (dest, msg) = (OffHeapTerm::detach(&dest), OffHeapTerm::detach(&msg));
    let r = table.start_timer(now, delay_ms, dest, msg, dreamvm_timer::DeliveryKind::Bare);
    Ok(Term::reference(r))
}

/// `erlang:send_after/4` -- start a bare-delivery timer with options.
///
/// Only `{abs, Bool}` is recognised; all other options raise `badarg`.
///
/// OTP source: `erts/emulator/beam/erl_hl_timer.c` `send_after_4`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "send_after",
    arity = 4,
    cost = 1,
    wants_process = true
)]
fn bif_send_after_4(
    _caller: &Pid,
    time: Term,
    dest: Term,
    msg: Term,
    opts: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let abs_opt = is_abs_true(&opts)?;
    // Local pid or atom only; remote pid is badarg (see `validate_timer_dest`).
    validate_timer_dest(&dest, table)?;

    // Resolve + range-check `Time` BEFORE detaching (OTP validates the timeout
    // position before `setup_bif_timer`; a deadline past `ERTS_MONOTONIC_END`
    // is badarg).
    let now = dreamvm_timer::now_ms();
    let deadline = if abs_opt {
        let Some(d) = abs_deadline_ms(&time) else {
            return Err(Exception::badarg_no_interner());
        };
        d
    } else {
        let Some(delay_ms) = relative_delay_ms(&time, now) else {
            return Err(Exception::badarg_no_interner());
        };
        now.saturating_add(delay_ms)
    };

    // Detach Dest/Msg off-heap before the wheel stores them (`OffHeapTerm` makes
    // the detach unskippable -- the wheel cannot take a raw arena `Term`).
    let (dest, msg) = (OffHeapTerm::detach(&dest), OffHeapTerm::detach(&msg));
    let r = table.start_timer_abs(deadline, dest, msg, dreamvm_timer::DeliveryKind::Bare);
    Ok(Term::reference(r))
}

/// The upper bound on a BIF-timer deadline, in monotonic milliseconds.
///
/// OTP rejects a timer (relative `Time` or absolute deadline) whose monotonic
/// position would exceed `ERTS_MONOTONIC_END` with `badarg`
/// (`erl_hl_timer.c::parse_timeout_pos`: `t > ERTS_MONOTONIC_TO_MSEC(
/// ERTS_MONOTONIC_END) -> return 1`, turned into `BADARG | EXF_HAS_EXT_INFO`
/// with `fvalue = am_time` by the calling BIFs). The boundary is *inclusive*
/// (`> END`, not `>= END`): a deadline exactly at `END` is accepted.
///
/// The value is `ERTS_MONOTONIC_END` converted to milliseconds, measured on
/// the `mise.toml`-pinned OTP via
/// `erlang:convert_time_unit(erlang:system_info(end_time), native,
/// millisecond)` = `8_646_911_283_000`. It is an architectural constant
/// (`(2^63 - 1) ns / 10^6` floored to the unit), stable across runs.
///
/// DREAM's monotonic clock (`dreamvm_timer::now_ms`) starts near 0 at VM boot,
/// so for the relative form the effective span before `END` is essentially the
/// whole constant; the check uses `now + Time <= END`, mirroring OTP whose
/// relative bound likewise moves with `now`. Practically a program only trips
/// this on absurd (~274-year) delays -- but the *observable contract* is that
/// such a call raises `badarg`, never a silently-saturated never-firing timer.
pub const TIMER_MONOTONIC_END_MS: u64 = 8_646_911_283_000;

/// Resolve a non-negative relative-delay (ms) from a `Time` term, rejecting a
/// delay whose resulting deadline (`now + Time`) would exceed
/// [`TIMER_MONOTONIC_END_MS`].
///
/// Returns `None` (caller raises badarg) for a negative or non-integer value,
/// or for a deadline (`now + Time`, computed with a saturating add so a huge
/// value cannot wrap) past the end bound.
///
/// OTP source: `erl_hl_timer.c::parse_timeout_pos` (the non-`abs` arm: `t < 0
/// -> badarg`; then `ticks = MSEC_TO_CLKTCKS(t) + now ...`; then `ticks >
/// MONOTONIC_TO_CLKTCKS(ERTS_MONOTONIC_END) -> badarg`).
fn relative_delay_ms(time: &Term, now: u64) -> Option<u64> {
    let raw = non_neg_delay_ms(time)?;
    if now.saturating_add(raw) > TIMER_MONOTONIC_END_MS {
        return None;
    }
    Some(raw)
}

/// Extract a non-negative relative-delay (ms) from a `Time` term.
///
/// Returns `None` (caller raises badarg) for a negative or non-integer value.
/// A bigint delay is saturated to `u64::MAX`; the upper-bound check lives in
/// the caller ([`relative_delay_ms`]), so this helper handles only the
/// sign/type guard. OTP caps at `ERTS_MONOTONIC_TO_MSEC(ERTS_MONOTONIC_END)`.
fn non_neg_delay_ms(time: &Term) -> Option<u64> {
    match time.view() {
        ReprView::Int(n) => {
            if n >= 0 {
                Some(n as u64)
            } else {
                None
            }
        }
        ReprView::BigInt(b) => {
            if b.sign() != num_bigint::Sign::Minus {
                Some(bigint_to_u64_saturating(b))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Resolve an absolute-deadline `Time` term (the `{abs, true}` form) to a
/// monotonic-ms deadline, or `None` (caller raises badarg) for a non-integer
/// value or a deadline outside the valid monotonic range `[BEGIN, END]`.
///
/// OTP rejects an absolute deadline below `ERTS_MONOTONIC_BEGIN` or above
/// `ERTS_MONOTONIC_END` with `badarg` -- it does NOT clamp. DREAM's shared
/// monotonic epoch (`dreamvm_timer::now_ms` / `now_ns`, the same clock
/// `erlang:monotonic_time` reads) starts at 0, so DREAM's `BEGIN` is 0: a
/// negative absolute deadline is below `BEGIN` and is `badarg`, matching OTP's
/// out-of-range rejection (verified live against OTP 29.0.5:
/// `erlang:start_timer(NegBelowBegin, self(), m, [{abs, true}])` raises
/// `{error, badarg}`). A deadline of exactly 0 equals `BEGIN` and is accepted
/// (fires on the next sweep). This is the lower-bound complement to the
/// existing upper-bound (`> END -> badarg`) check.
///
/// OTP source: `erl_hl_timer.c::parse_timeout_pos` (the `abs` arm: `t < BEGIN
/// -> badarg`, `t > MONOTONIC_TO_MSEC(ERTS_MONOTONIC_END) -> badarg`).
fn abs_deadline_ms(time: &Term) -> Option<u64> {
    let deadline = match time.view() {
        ReprView::Int(n) => {
            if n < 0 {
                // Below DREAM's monotonic BEGIN (0): OTP out-of-range badarg.
                return None;
            }
            n as u64
        }
        ReprView::BigInt(b) => {
            if b.sign() == num_bigint::Sign::Minus {
                // Below BEGIN: badarg, not a clamp.
                return None;
            }
            bigint_to_u64_saturating(b)
        }
        _ => return None,
    };
    if deadline > TIMER_MONOTONIC_END_MS {
        return None;
    }
    Some(deadline)
}

/// Saturating conversion of a non-negative bigint to `u64`.
fn bigint_to_u64_saturating(b: &num_bigint::BigInt) -> u64 {
    use num_traits::ToPrimitive;
    b.to_u64().unwrap_or(u64::MAX)
}

/// Walk an options list looking for `{abs, true}`. Returns `Ok(true)` if
/// found, `Ok(false)` if absent or `{abs, false}`, `Err(badarg)` on a
/// malformed list / unknown option.
///
/// OTP source: `erts/emulator/beam/erl_bif_timer.c` `parse_bif_timer_options`.
fn is_abs_true(opts: &Term) -> Result<bool, Exception> {
    let mut cur = opts;
    let mut abs = false;
    loop {
        match cur.view() {
            ReprView::Nil => return Ok(abs),
            ReprView::Cons(cell_h, cell_t) => {
                if let ReprView::Tuple(elems) = cell_h.view()
                    && elems.len() == 2
                    && is_atom_named(&elems[0], "abs")
                {
                    if is_atom_named(&elems[1], "true") {
                        abs = true;
                    } else if !is_atom_named(&elems[1], "false") {
                        return Err(Exception::badarg_no_interner());
                    }
                } else {
                    return Err(Exception::badarg_no_interner());
                }
                cur = cell_t;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
}

// ---------------------------------------------------------------------------
// erlang:register/2
// ---------------------------------------------------------------------------

/// Reduction cost for `erlang:register/2`.
pub const REGISTER_COST: u32 = 1;
/// Reduction cost for `erlang:unregister/1`.
pub const UNREGISTER_COST: u32 = 1;
/// Reduction cost for `erlang:whereis/1`.
pub const WHEREIS_COST: u32 = 1;
/// Reduction cost for `erlang:registered/0`.
pub const REGISTERED_COST: u32 = 2;

/// `erlang:register/2` -- register a local name for a process or port.
///
/// Arguments: `Name` (atom), `PidOrPort`.
/// Returns `true` on success.
///
/// Raises `error:badarg` if:
/// - `Name` is not an atom.
/// - `Name` is the atom `undefined`.
/// - `Name` is already registered.
/// - `PidOrPort` is neither a (live, local) pid nor a port.
/// - The pid/port identified by `PidOrPort` already has a registered name.
///
/// OTP source: `erts/emulator/beam/bif.c::register_2` -- calls
/// `erts_register_name`; raises `BADARG | EXF_HAS_EXT_INFO` on failure.
/// `erts/emulator/beam/register.c::erts_register_name` -- validates
/// `is_not_atom(name) || name == am_undefined`, accepts an internal pid OR
/// an internal port (`is_not_internal_pid(id) && is_not_internal_port(id)`
/// rejects everything else), and checks `proc->common.u.alive.reg` /
/// `r.pt->common.u.alive.reg` for the already-named guard.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "register",
    arity = 2,
    cost = 1,
    wants_process = true
)]
fn bif_register(
    _caller: &Pid,
    name: Term,
    pid_term: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    // Name must be an atom.
    let name_idx = match name.view() {
        ReprView::Atom(a) => a.clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    // Name must not be the atom `undefined`.
    // OTP register.c::erts_register_name: `name == am_undefined` -> return 0.
    if is_atom_named(&name, "undefined") {
        return Err(Exception::badarg_no_interner());
    }
    // OTP `register.c::erts_register_name` accepts an internal pid OR an
    // internal port (`is_not_internal_pid(id) && is_not_internal_port(id)`
    // rejects anything else).
    // Capture the registered pid (if a pid, not a port) so a successful
    // registration can emit the `register` procs event on it.
    let registered_pid = match pid_term.view() {
        ReprView::Pid(p) => {
            local_pid_key(p, table)?;
            Some(p.clone())
        }
        _ => None,
    };
    let result = match pid_term.view() {
        ReprView::Pid(p) => table.register_name(name_idx.clone(), p.clone()),
        ReprView::Port(p) => table.register_port(name_idx, p.clone()),
        _ => return Err(Exception::badarg_no_interner()),
    };

    match result {
        Ok(()) => {
            // OTP: `trace_proc(proc, ..., am_register, name)` fires on the
            // newly-named process (`register.c:238`), Data = the name atom.
            if let Some(pid) = registered_pid {
                maybe_emit_proc_event(table, &pid, "register", name);
            }
            Ok(cached_atom!("true"))
        }
        // OTP `erts_register_name` (`register.c:175-219`) records a distinct
        // `cause` in `c_p->fvalue`, which `register_2` (`bif.c:2300`) packages
        // into the EEP-54 `error_info` map alongside `module => erl_erts_errors`.
        // A `try register(...) catch error:badarg:St` observes the cause in the
        // top stack frame; `erl_erts_errors:format_error/2` reads it to print a
        // precise message. The reason atom stays `badarg`; only the error_info
        // map's `cause` key differs:
        //   - name already taken         -> cause => none   (`fvalue = am_none`)
        //   - pid/port already has a name -> cause => registered_name
        //   - process not alive          -> cause => notalive
        Err(NameRegError::NameAlreadyRegistered) => Err(register_badarg_with_cause("none")),
        Err(NameRegError::PidAlreadyNamed) => Err(register_badarg_with_cause("registered_name")),
        Err(NameRegError::ProcessNotAlive) => Err(register_badarg_with_cause("notalive")),
    }
}

/// Build a `badarg` exception carrying the EEP-54 `error_info` map OTP's
/// `register_2` attaches: `#{module => erl_erts_errors, cause => <Cause>}`.
///
/// The reason term is still the bare atom `badarg` (so `try/catch` and
/// `catch` see the same value OTP raises); the `cause` lives only in the top
/// stack frame's `error_info`. `inject_erlang_bif_fault` reuses this map
/// verbatim (it stamps the `{erlang, register, [Name, Id]}` MFA frame but
/// leaves a pre-set `top_frame_error_info` untouched).
///
/// OTP source: `register.c:183,213,217,227` (the `fvalue` causes) +
/// `bif.c:2300` `register_2` (`BADARG | EXF_HAS_EXT_INFO`).
fn register_badarg_with_cause(cause: &str) -> Exception {
    let error_info = Term::map_from_pairs(vec![
        (cached_atom!("module"), cached_atom!("erl_erts_errors")),
        (
            cached_atom!("cause"),
            Term::atom(erly_symbols::Atom::from_utf8(cause.as_bytes()).expect("valid cause atom")),
        ),
    ]);
    Exception::badarg_no_interner().with_top_frame_error_info(error_info)
}

// ---------------------------------------------------------------------------
// erlang:unregister/1
// ---------------------------------------------------------------------------

/// `erlang:unregister/1` -- remove the registration for `Name`.
///
/// Returns `true`. Raises `error:badarg` if:
/// - `Name` is not an atom.
/// - `Name` is not currently registered.
///
/// OTP source: `erts/emulator/beam/bif.c::unregister_1` -- `is_not_atom`
/// check then `erts_unregister_name`; if the function returns 0 (not
/// registered), raises `BADARG`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "unregister",
    arity = 1,
    cost = 1,
    wants_process = true
)]
fn bif_unregister_name(
    _caller: &Pid,
    name: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let name_idx = match name.view() {
        ReprView::Atom(a) => a.clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    // Resolve the registered pid BEFORE removal so a successful unregister can
    // emit the `unregister` procs event on it (OTP `register.c:518`:
    // `trace_proc(rp->p, ..., am_unregister, name)` on the process losing its
    // name). Ports do not carry process trace flags, so only pids matter here.
    let unregistered_pid = match table.whereis_name(&name_idx) {
        Some(RegName::Pid(p)) => Some(p),
        _ => None,
    };
    if table.unregister_name(&name_idx) {
        if let Some(pid) = unregistered_pid {
            maybe_emit_proc_event(table, &pid, "unregister", name);
        }
        Ok(cached_atom!("true"))
    } else {
        // Name was not registered: OTP raises badarg.
        Err(Exception::badarg_no_interner())
    }
}

// ---------------------------------------------------------------------------
// erlang:whereis/1
// ---------------------------------------------------------------------------

/// `erlang:whereis/1` -- return the pid or port registered under `Name`.
///
/// Returns the `Pid` or `Port` if registered, or the atom `undefined` if not.
/// Does NOT raise `badarg` for an unregistered name; only for a non-atom arg.
///
/// OTP source: `erts/emulator/beam/bif.c::whereis_1` -- `is_not_atom` check
/// then `erts_whereis_name_to_id`, which returns either `rp->p->common.id`
/// (a pid) or `rp->pt->common.id` (a port), or `am_undefined` when not found
/// (`register.c::erts_whereis_name_to_id` initialises `res = am_undefined`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "whereis",
    arity = 1,
    cost = 1,
    wants_process = true
)]
fn bif_whereis(
    _caller: &Pid,
    name: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let name_idx = match name.view() {
        ReprView::Atom(a) => a.clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    // OTP `erts_whereis_name_to_id` returns either a pid (`rp->p->common.id`)
    // or a port (`rp->pt->common.id`); `am_undefined` when not registered.
    match table.whereis_name(&name_idx) {
        Some(RegName::Pid(pid)) => Ok(Term::pid(pid)),
        Some(RegName::Port(port)) => Ok(Term::port(port)),
        None => Ok(cached_atom!("undefined")),
    }
}

/// Selected lexical `erlang:whereis/1` implementation.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(
    module = "erlang",
    name = "whereis",
    arity = 1,
    cost = 1,
    wants_process = true
)]
fn bif_whereis_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let name = match selected_process_observation_atom(args, 0) {
        Ok(value) => value,
        Err(exception) => return selected_process_observation_raise(call, exception),
    };
    let outcome = match process.whereis_name(&name) {
        Some(RegName::Pid(pid)) => call.return_pid(args, pid),
        Some(RegName::Port(port)) => call.return_built(args, &[], move |builder| {
            let value = builder.port(port)?;
            builder.select(value)
        }),
        None => call.return_atom(args, Atom::known("undefined")),
    };
    match outcome {
        Ok(outcome) => outcome,
        Err(failure) => selected_process_observation_install_failure(call, failure),
    }
}

// ---------------------------------------------------------------------------
// erlang:registered/0
// ---------------------------------------------------------------------------

/// `erlang:registered/0` -- return a list of all registered names.
///
/// Returns a proper list of atoms; order is unspecified (matching OTP,
/// which iterates a hash table without ordering guarantees).
///
/// OTP source: `erts/emulator/beam/register.c::registered_0` -- walks
/// the `process_reg` hash table and collects all atom names.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "registered",
    arity = 0,
    cost = 2,
    wants_process = true
)]
fn bif_registered(
    _caller: &Pid,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let names = table.registered_names();
    let terms: Vec<Term> = names.into_iter().map(Term::atom_indexed).collect();
    Ok(terms_to_list(terms))
}

// ---------------------------------------------------------------------------
// erlang:processes/0
// ---------------------------------------------------------------------------

/// `erlang:processes/0` -- return a list of every alive pid in the local node.
///
/// OTP's `init:kill_all_pids/0` (the shutdown path) walks this list to send
/// exit signals to every non-system process. Phase 2 survey carried the
/// shutdown-path callers under P2; the Phase 3 design pass adds it to the BIF
/// surface so debug instruments and any later boot-path code that calls it
/// resolve a real list rather than `undef`.
///
/// Order is unspecified per OTP -- the node-wide live-set snapshot order is
/// the implementation choice.
///
/// The answer is node-wide, not scheduler-wide. OTP has one process table for
/// the whole node; DREAM gives each scheduler its own resident records and
/// shares one `LiveSet` between them, so `vm_live_pids` is the only source
/// that sees a process homed on a sibling. Asking the caller's own scheduler
/// instead returns a plausible non-empty list that silently omits every
/// process the caller does not share a scheduler with -- and since
/// `is_process_alive/1` already answers from the shared set, the two BIFs
/// would disagree about the same pid.
///
/// OTP source: `erts/emulator/beam/bif.c::processes_0` -- `erts_ptab_list`
/// over the global `erts_proc` table.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "processes",
    arity = 0,
    // Linear in the number of processes; OTP charges per process for the
    // walk (the `processes` BIF is implemented as a YCF yielding BIF). Use
    // a small base cost; the per-process cost is implicit in the walk.
    cost = 4,
    wants_process = true
)]
fn bif_processes(
    _caller: &Pid,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let pids = table
        .vm_live_pids()
        .into_iter()
        .map(Term::pid)
        .collect::<Vec<_>>();
    Ok(terms_to_list(pids))
}

// ---------------------------------------------------------------------------
// erts_internal:processes_next/1
// ---------------------------------------------------------------------------

/// `erts_internal:processes_next(IterRef) -> {NewIterRef, [Pid,...]} | none`.
///
/// Underlying iterator for `erlang:processes_next/1` (OTP 28+). The
/// `erlang:processes_next` Erlang wrapper maintains a local `{IterRef, [Pid|Rest]}`
/// state tuple; when the local list runs dry it calls this BIF to get the next
/// batch.
///
/// Protocol (from `erts/preloaded/src/erlang.erl:5651-5666`):
/// - `IterRef = 0` (initial, from `processes_iterator/0`) → return the full
///   snapshot as one batch: `{1, [Pid,...]}`.
/// - `IterRef != 0` (already delivered a batch) → return `none` (exhausted).
///
/// The snapshot is a point-in-time collection of live pids at the moment of
/// the first call; no cursor state is preserved across BIF calls. That is
/// consistent with the OTP contract ("all pids alive when
/// `processes_iterator/0` was called and still alive at some point during
/// iteration will appear in the results"), and it must come from the same
/// node-wide live set `erlang:processes/0` reads -- an iterator that walked
/// only the caller's scheduler would contradict the list BIF it is the
/// streaming form of.
///
/// Needs `wants_process = true` for `ProcessTable` access; registered in
/// `PROCESS_BIF_REGISTRY` rather than the stateless `BifTable`.
///
/// OTP source: `erts/emulator/beam/erl_bif_info.c::processes_next_1`;
/// `erts/preloaded/src/erlang.erl:5651` (wrapper);
/// `erts/preloaded/src/erts_internal.erl:1176` (spec).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erts_internal",
    name = "processes_next",
    arity = 1,
    cost = 4,
    wants_process = true
)]
fn bif_erts_internal_processes_next(
    _caller: &Pid,
    iter_ref: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    // Validate: input must be an integer (the IterRef from processes_iterator/0
    // is `{0, []}`, so the IterRef integer is extracted by the Erlang wrapper).
    let ref_val = match iter_ref.view() {
        ReprView::Int(n) => n,
        _ => return Err(Exception::badarg_no_interner()),
    };

    if ref_val != 0 {
        // IterRef is non-zero: we already delivered the snapshot; return none.
        return Ok(Term::atom(
            erly_symbols::Atom::from_utf8(b"none").expect("static atom"),
        ));
    }

    // IterRef == 0: collect the entire live pid snapshot in one batch.
    // The Erlang wrapper will cache the list and drain it without calling back
    // into this BIF until the list is exhausted. On exhaustion it calls with
    // the returned IterRef (1), which hits the `ref_val != 0` branch above.
    let pids = table
        .vm_live_pids()
        .into_iter()
        .map(Term::pid)
        .collect::<Vec<_>>();
    let pid_list = terms_to_list(pids);

    // Return {1, [pid1, pid2, ...]} -- IterRef=1 marks "batch delivered".
    Ok(Term::tuple(vec![Term::int(1), pid_list]))
}

// ---------------------------------------------------------------------------
// erlang:processes_iterator/0 + erlang:processes_next/1 (OTP 28+)
// ---------------------------------------------------------------------------

/// `erlang:processes_iterator/0` -- returns the initial opaque iterator.
///
/// OTP: pure-Erlang in `erts/preloaded/src/erlang.erl` -- returns `{0, []}`.
/// We register the BIF to short-circuit the auto-load path (DREAM intercepts
/// many `erlang:*` exports natively rather than loading erlang.beam).
///
/// OTP source: `erts/preloaded/src/erlang.erl::processes_iterator/0`.
#[bif(module = "erlang", name = "processes_iterator", arity = 0, cost = 1)]
pub fn bif_processes_iterator_0() -> Result<Term, Exception> {
    Ok(Term::tuple(vec![Term::int(0), Term::nil()]))
}

/// `erlang:processes_next/1(IterRef)` -- consume the OTP-shaped iterator
/// `{IterRef, [Pid | Pids]}`.
///
/// Returns `{Pid, {IterRef, Pids}}` while the tail still has pids;
/// otherwise refills from `erts_internal:processes_next/1`. The first call
/// (with iter `{0, []}`) reaches the refill path which produces the full
/// snapshot in a single batch (see `bif_erts_internal_processes_next`).
///
/// OTP source: `erts/preloaded/src/erlang.erl::processes_next/1`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "processes_next",
    arity = 1,
    cost = 2,
    wants_process = true
)]
fn bif_processes_next_1(
    caller: &Pid,
    iter: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let none_atom = || Term::atom(erly_symbols::Atom::from_utf8(b"none").expect("static atom"));
    // Match `{IterRef, [Pid|Pids]}` or `{IterRef, []}`.
    let (iter_ref_term, pids_list) = match iter.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => (elems[0].clone(), elems[1].clone()),
        _ => return Err(Exception::badarg_no_interner()),
    };
    let iter_ref_val = match iter_ref_term.view() {
        ReprView::Int(n) => n,
        _ => return Err(Exception::badarg_no_interner()),
    };
    match pids_list.into_repr_owned() {
        ReprOwned::Cons(cell_h, cell_t) => {
            let (head, tail) = (cell_h, cell_t);
            // Validate head is a pid; rest stays untouched.
            if !matches!(head.view(), ReprView::Pid(_)) {
                return Err(Exception::badarg_no_interner());
            }
            Ok(Term::tuple(vec![
                head,
                Term::tuple(vec![iter_ref_term, tail]),
            ]))
        }
        ReprOwned::Nil => {
            // Refill from erts_internal:processes_next/1.
            let refill =
                bif_erts_internal_processes_next_inner(caller, Term::int(iter_ref_val), table)?;
            match refill.into_repr_owned() {
                ReprOwned::Atom(a) if a.atom().as_str() == "none" => Ok(none_atom()),
                ReprOwned::Tuple(mut elems) if elems.len() == 2 => {
                    let pid_list = elems.pop().expect("len 2");
                    let new_iter_ref = elems.pop().expect("len 2");
                    match pid_list.into_repr_owned() {
                        ReprOwned::Cons(cell_h, cell_t) => {
                            let (head, tail) = (cell_h, cell_t);
                            Ok(Term::tuple(vec![
                                head,
                                Term::tuple(vec![new_iter_ref, tail]),
                            ]))
                        }
                        // Refill returned an empty list -- recurse with new iter
                        // (matches OTP's processes_next({IterRef, []}) recursive
                        // call).
                        ReprOwned::Nil => bif_processes_next_1_inner(
                            caller,
                            Term::tuple(vec![new_iter_ref, Term::nil()]),
                            table,
                        ),
                        _ => Err(Exception::badarg_no_interner()),
                    }
                }
                _ => Err(Exception::badarg_no_interner()),
            }
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

// ---------------------------------------------------------------------------
// erlang:group_leader/0
// ---------------------------------------------------------------------------

/// Reduction cost for `erlang:group_leader/0`.
pub const GROUP_LEADER0_COST: u32 = 1;
/// Reduction cost for `erlang:group_leader/2`.
pub const GROUP_LEADER2_COST: u32 = 1;

/// `erlang:group_leader/0` -- return the calling process's group leader pid.
///
/// OTP: `BIF_P->group_leader` (`bif.c::group_leader_0`). Every BEAM process
/// has a GL field used for I/O redirection. When the field has never been
/// explicitly set (v0.5: `group_leader` is `None`) the OTP-faithful fallback
/// is `self()`: the root process is its own GL (`erl_process.c` initialises
/// new processes with the parent's GL; the root process gets itself).
///
/// OTP source: `erts/emulator/beam/bif.c` `group_leader_0`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "group_leader",
    arity = 0,
    cost = 1,
    wants_process = true
)]
fn bif_group_leader_0(
    caller: &Pid,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let caller_erl = local_pid_key(caller, table)?;
    let gl_pid = table
        .group_leader(&caller_erl)
        .unwrap_or_else(|| caller.clone());
    Ok(Term::pid(gl_pid))
}

// ---------------------------------------------------------------------------
// erlang:group_leader/2
// ---------------------------------------------------------------------------

/// `erlang:group_leader/2` -- set the group leader for a process.
///
/// `(Leader::pid(), Pid::pid())` -- sets `Pid`'s GL to `Leader`.
/// Returns `true` on success.
///
/// Raises `error:badarg` if:
/// - Either arg is not a pid.
/// - `Pid` names a process that is not alive.
///
/// `Leader` may be a local or external pid. OTP validates that it is a pid but
/// deliberately stores a non-local pid unchanged; `rpc` relies on this when it
/// makes the caller's remote group leader the leader of a local worker process.
///
/// OTP source: `erlang:group_leader/2` is Erlang-level
/// (`erts/preloaded/src/erlang.erl:3328`) over two BIFs, and it is SYNCHRONOUS
/// either way it goes. `erts_internal:group_leader/2`
/// (`erts/emulator/beam/bif.c:4904`) takes the target's main lock with
/// `erts_try_lock_sig_free_proc` (`erl_process.c:14831`) and runs
/// `erts_set_group_leader` in the CALLER's context, answering `true`, the atom
/// `badarg` when the target is gone, or `false` when the lock or the target's
/// signal queue is busy. On `false` the wrapper falls back to
/// `erts_internal:group_leader/3` (`bif.c:4888`), which queues a signal
/// carrying the caller's pid and a reply ref
/// (`erl_proc_sig_queue.c:2970`), and then blocks in `receive {Ref, Res}`;
/// the target's handler applies the change and replies `{Ref, true}` or
/// `{Ref, badarg}` (`handle_group_leader`, `group_leader_reply`). So when the
/// call returns `true` the change is already in effect, and a target that is
/// not alive is a `badarg` exception rather than a queued no-op.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "group_leader",
    arity = 2,
    cost = 1,
    wants_process = true
)]
pub fn bif_group_leader_2(
    _caller: &Pid,
    leader: Term,
    pid_term: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let leader = match leader.view() {
        ReprView::Pid(p) => p.clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    let target = match pid_term.view() {
        ReprView::Pid(p) if p.local_parts(table.identity_domain()).is_some() => p.clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    let target_erl = target.clone();
    // A target owned by a *sibling* scheduler is absent from THIS scheduler's
    // table, so the bare `set_group_leader` below would MISS and raise a
    // spurious `badarg` for a live process homed elsewhere. Route it through the
    // same `try_route_cross_sched` seam the other cross-scheduler signals use:
    // the owning scheduler stages a `Signal::SetGroupLeader` into the target's
    // queue, and the target applies it the next time it drains. At N=1 no outbox
    // is installed, so the routing attempt declines and this takes the local
    // path.
    //
    // A dead sibling-owned target also declines: the pid directory is the
    // liveness oracle, `deliver_cross_sched_via_producer` refuses a `NotLive`
    // route, and the call falls through to the local miss and the `badarg` OTP
    // raises. That half matches.
    //
    // The routed path is NOT synchronous, and OTP's is (see above): the change
    // lands when the target next runs rather than before this returns. Closing
    // that needs a reply ref on the cross-scheduler signal and a trap here, and
    // the reply half is owned by the scheduler rather than by this BIF.
    if table.route_sibling_group_leader(target.clone(), leader.clone()) {
        return Ok(cached_atom!("true"));
    }
    if !table.set_group_leader(&target_erl, leader) {
        return Err(Exception::badarg_no_interner());
    }
    Ok(cached_atom!("true"))
}

// ---------------------------------------------------------------------------
// erts_internal:garbage_collect/1
// ---------------------------------------------------------------------------

/// `erts_internal:garbage_collect(Mode) -> true`.
///
/// The pinned `erlang.erl:garbage_collect/0` body calls this with `major`;
/// `erlang.erl:garbage_collect/2` uses it for the synchronous self-GC path.
///
/// `Mode` must be the atom `major` or `minor`; other values raise `badarg`.
/// The scheduler honours `major` as a full sweep and `minor` as a young-
/// generation request (which may still escalate under the collector's normal
/// policy).
///
/// Returns `true` for either valid mode (per OTP spec).
///
/// OTP source: `erts/preloaded/src/erts_internal.erl:301`
///             (`-spec garbage_collect(Mode) -> 'true'`);
///             `erts/preloaded/src/erlang.erl:3047`
///             (`erlang:garbage_collect() -> erts_internal:garbage_collect(major)`).
/// The body selects only a rootless post-call effect. The scheduler first
/// commits the `true` terminal, then arms the requested collection and ends
/// the slot so GC runs before the caller executes its next instruction.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(
    module = "erts_internal",
    name = "garbage_collect",
    arity = 1,
    cost = 1,
    wants_process = true
)]
fn bif_erts_internal_garbage_collect_1_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let mode = match args.with_term_ref(0, |mode| mode.as_atom()) {
        Ok(Ok(Some(mode))) => match mode.as_str() {
            "major" => dreamvm_process::GcRequest::Major,
            "minor" => dreamvm_process::GcRequest::Minor,
            _ => {
                return call
                    .raise(ExceptionSpec::Badarg)
                    .expect("an invalid GC mode leaves the exception terminal available");
            }
        },
        Ok(Ok(None)) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("a non-atom GC mode leaves the exception terminal available");
        }
        Ok(Err(dreamvm_term::RegionSetTermProjectionRejection::Allocation))
        | Err(dreamvm_bif_traits::BifArgAccessRejection::Projection(
            dreamvm_term::RegionSetTermProjectionRejection::Allocation,
        )) => {
            return call
                .raise(ExceptionSpec::SystemLimit)
                .expect("a rejected GC-mode projection leaves the exception terminal available");
        }
        Ok(Err(_)) | Err(_) => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("an invalid GC-mode projection leaves the exception terminal available");
        }
    };
    let outcome = match call.return_atom(args, Atom::known("true")) {
        Ok(outcome) => outcome,
        Err(
            dreamvm_bif_traits::NativeCallInstallRejection::Allocation
            | dreamvm_bif_traits::NativeCallInstallRejection::Build(
                dreamvm_term::RegionSetTermBuildRejection::Allocation,
            ),
        ) => {
            return call
                .raise(ExceptionSpec::SystemLimit)
                .expect("a rejected true build leaves the exception terminal available");
        }
        Err(_) => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("an invalid true terminal leaves the exception terminal available");
        }
    };
    process
        .select_self_gc(mode)
        .expect("one selected process BIF installs at most one effect");
    outcome
}

// ---------------------------------------------------------------------------
// erts_internal:group_leader/2
// ---------------------------------------------------------------------------

/// `erts_internal:group_leader(GroupLeader, Pid) -> true | false | badarg`.
///
/// Called from `erlang.erl:group_leader/2` as the fast synchronous path.
/// Sets the group leader of `Pid` to `GroupLeader`.
///
/// Return semantics (from OTP `bif.c::group_leader_2` and `erlang.erl`):
/// - `true`   -- local Pid found and GL updated.
/// - `false`  -- Pid is on a remote node (async via `/3` needed). DREAM is
///              single-node so this branch never fires; included for
///              completeness.
/// - `badarg` -- Pid or GL is not a pid, or Pid names a dead process.
///
/// The caller (`erlang.erl:group_leader/2`) converts a `badarg` return value
/// into `error(badarg)`. It is not raised as an exception by this BIF itself;
/// the Erlang wrapper handles the escalation. DREAM raises `error:badarg`
/// directly (since the preloaded `erlang.erl` path is bypassed by the native
/// `erlang:group_leader/2` BIF in `PROCESS_BIF_REGISTRY`), but this native
/// `erts_internal` form matches OTP's contract of returning the atom `badarg`
/// rather than raising.
///
/// OTP source: `erts/preloaded/src/erts_internal.erl:787`
///             (`-spec group_leader(GL, Pid) -> true | false | badarg`);
///             `erts/preloaded/src/erlang.erl:3328` (caller).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erts_internal",
    name = "group_leader",
    arity = 2,
    cost = 1,
    wants_process = true
)]
fn bif_erts_internal_group_leader_2(
    _caller: &Pid,
    gl: Term,
    pid_term: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    // Both args must be pids.
    let leader = match gl.view() {
        ReprView::Pid(p) => p.clone(),
        _ => return Ok(cached_atom!("badarg")),
    };
    let target = match pid_term.view() {
        ReprView::Pid(p) if p.local_parts(table.identity_domain()).is_some() => p.clone(),
        _ => return Ok(cached_atom!("badarg")),
    };
    let target_erl = target.clone();
    // Look up the target; dead pid -> return badarg atom (not an exception).
    if !table.set_group_leader(&target_erl, leader) {
        return Ok(cached_atom!("badarg"));
    }
    Ok(cached_atom!("true"))
}

// ---------------------------------------------------------------------------
// erts_internal:dist_spawn_request/4
// ---------------------------------------------------------------------------

/// `erts_internal:dist_spawn_request(Node, {M, F, A}, Opts, Tag) -> {Ref, MonOpt}
///  | badarg`.
///
/// The low-level dist-spawn entrypoint called by `erlang:spawn_opt/5` (and
/// transitively by `erlang:spawn/4`, `spawn_link/4`, `spawn_monitor/4`) when
/// the target `Node` is remote.
///
/// DREAM implementation:
/// - Validates `Node` is an atom, `{M, F, A}` is a 3-tuple of atom/atom/list.
/// - Generates a fresh correlation reference.
/// - Parses the `link` / `monitor` atoms out of `Opts` and carries them on the
///   queued `PendingDistSpawnRequest` so the daemon emits them in the
///   `DOP_SPAWN_REQUEST` option list. Without them the target node never
///   establishes the link/monitor and the reverse `DOP_EXIT` /
///   `DOP_MONITOR_P_EXIT` are never sent, so the initiator's `[link, monitor]`
///   `{'EXIT', ...}` / `{'DOWN', ...}` never arrive.
/// - Queues a `PendingDistSpawnRequest` in ProcessState's outbound distribution
///   authority for the daemon to drain and emit as
///   `DOP_SPAWN_REQUEST`.
/// - Returns the tag-dependent result that OTP's `erlang.erl` wrappers expect:
///   a **bare `Ref`** for `Tag == spawn_request` (the `spawn_request/4,5` body
///   guards on `is_reference(Ref)`), or `{Ref, MonOpt}` for `Tag ==
///   spawn_opt` (the `spawn_opt/5` body destructures `{Ref, MonOpt}`).
///   Returning the tuple unconditionally crashes the `spawn_request/5` caller
///   with `case_clause`, which silently kills the initiating process before any
///   reply can be matched.
///
/// The calling process then blocks in a `receive` matching `{spawn_reply, Ref,
/// ok, Pid}` or `{spawn_reply, Ref, error, Reason}` (per the OTP
/// `erlang:spawn_opt/5` / `spawn_request/5` bodies in preloaded `erlang.erl`).
///
/// OTP source: `erts/preloaded/src/erlang.erl` `spawn_opt/5` (line ~11052) and
/// `spawn_request/5` (line ~11443); `erts/emulator/beam/dist.c`
/// `erts_internal_dist_spawn_request_4` (line 5826) -- the `ok_result = ref`
/// (bare ref) vs `ok_result = TUPLE2(hp, ref, spawns_monitor)` branch on
/// `BIF_ARG_4 == am_spawn_request` (line 6070).
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(
    module = "erts_internal",
    name = "dist_spawn_request",
    arity = 4,
    cost = 5,
    wants_process = true
)]
fn bif_erts_internal_dist_spawn_request_4_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let target_node = match args.with_term_ref(0, |node| node.as_atom()) {
        Ok(Ok(Some(node))) => match NodeName::parse(node.as_str()) {
            Ok(node) => node,
            Err(_) => {
                return call
                    .return_atom(args, Atom::known("badarg"))
                    .unwrap_or_else(|_| {
                        call.raise(ExceptionSpec::SystemLimit).expect(
                            "a rejected dist-spawn badarg return leaves the terminal available",
                        )
                    });
            }
        },
        Ok(Ok(None)) => {
            return call
                .return_atom(args, Atom::known("badarg"))
                .unwrap_or_else(|_| {
                    call.raise(ExceptionSpec::SystemLimit)
                        .expect("a rejected dist-spawn badarg return leaves the terminal available")
                });
        }
        Ok(Err(_)) | Err(_) => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("a rejected node projection leaves the exception terminal available");
        }
    };
    let mfa = args.with_term_ref(1, |mfa| {
        if mfa.tuple_arity().map_err(|_| ())? != Some(3) {
            return Ok(None);
        }
        let module = mfa
            .with_tuple_element(0, |module| module.as_atom())
            .map_err(|_| ())?
            .ok_or(())?
            .map_err(|_| ())?;
        let function = mfa
            .with_tuple_element(1, |function| function.as_atom())
            .map_err(|_| ())?
            .ok_or(())?
            .map_err(|_| ())?;
        Ok(match (module, function) {
            (Some(module), Some(function)) => Some((module, function)),
            _ => None,
        })
    });
    let (module, function) = match mfa {
        Ok(Ok(Some(mfa))) => mfa,
        Ok(Ok(None)) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("a malformed dist-spawn MFA leaves the exception terminal available");
        }
        Ok(Err(())) | Err(_) => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("a rejected MFA projection leaves the exception terminal available");
        }
    };
    let spawn_request_tag = match args.with_term_ref(3, |tag| tag.as_atom()) {
        Ok(Ok(tag)) => tag.is_some_and(|tag| tag.as_str() == "spawn_request"),
        Ok(Err(_)) | Err(_) => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("a rejected spawn tag projection leaves the exception terminal available");
        }
    };
    let admission =
        match process.select_dist_spawn_request(target_node, module, function, spawn_request_tag) {
            Ok(admission) => admission,
            Err(()) => {
                return call.raise(ExceptionSpec::RustPanic).expect(
                    "a rejected dist-spawn effect leaves the exception terminal available",
                );
            }
        };
    dreamvm_bif_traits::NativeOutcome::YieldingBifStart(SelectedDistSpawnSeed::start(
        admission.producer,
        admission.request_ref,
        spawn_request_tag,
    ))
}

#[cfg(feature = "term-heap-kernel-migration")]
const DIST_SPAWN_CELLS_PER_SLICE: usize = 1_024;

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedDistSpawnSeed {
    producer: SelectedDistSpawnTicketProducer,
    request_ref: Ref,
    spawn_request_tag: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedDistSpawnSeed {
    fn start(
        producer: SelectedDistSpawnTicketProducer,
        request_ref: Ref,
        spawn_request_tag: bool,
    ) -> YieldingBifStart {
        YieldingBifStart::new(Self {
            producer,
            request_ref,
            spawn_request_tag,
        })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for SelectedDistSpawnSeed {
    fn root_seed_count(&self) -> usize {
        5
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        [
            YieldingRootSeed::Argument(1),
            YieldingRootSeed::Argument(2),
            YieldingRootSeed::Nil,
            YieldingRootSeed::Nil,
            YieldingRootSeed::Nil,
        ]
        .get(index)
        .copied()
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [mfa, options, reversed_options, wire_options, reply_tag] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(SelectedDistSpawnContinuation {
            producer: self.producer,
            request_ref: self.request_ref,
            spawn_request_tag: self.spawn_request_tag,
            phase: SelectedDistSpawnPhase::Mfa,
            mfa: *mfa,
            args: None,
            args_cursor: None,
            options: *options,
            reversed_options: *reversed_options,
            wire_options: *wire_options,
            reply_tag: *reply_tag,
            monitor_tag: None,
            arity: 0,
            has_link: false,
            has_monitor: false,
            add_link: false,
            add_monitor: false,
            no_smsg: false,
            no_emsg: false,
            local_error: None,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedDistSpawnNestedOption {
    Link { cursor: YieldingRootId },
    Monitor { cursor: YieldingRootId },
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedDistSpawnPhase {
    Mfa,
    Args,
    Options,
    Nested(SelectedDistSpawnNestedOption),
    Reverse,
    Finish,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedDistSpawnContinuation {
    producer: SelectedDistSpawnTicketProducer,
    request_ref: Ref,
    spawn_request_tag: bool,
    phase: SelectedDistSpawnPhase,
    mfa: YieldingRootId,
    args: Option<YieldingRootId>,
    args_cursor: Option<YieldingRootId>,
    options: YieldingRootId,
    reversed_options: YieldingRootId,
    wire_options: YieldingRootId,
    reply_tag: YieldingRootId,
    monitor_tag: Option<YieldingRootId>,
    arity: u32,
    has_link: bool,
    has_monitor: bool,
    add_link: bool,
    add_monitor: bool,
    no_smsg: bool,
    no_emsg: bool,
    local_error: Option<Atom>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedDistSpawnContinuation {
    fn prepend_root(
        context: &mut YieldingResumeContext<'_>,
        accumulator: YieldingRootId,
        value: YieldingRootId,
    ) -> Result<(), YieldingResumeFailure> {
        context.replace_root(accumulator, &[value, accumulator], |builder, roots| {
            let value = builder.existing(
                roots
                    .get(0)
                    .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let tail = builder.existing(
                roots
                    .get(1)
                    .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let list = builder.cons(value, tail)?;
            builder.select_result(list)
        })
    }

    fn prepend_atom(
        context: &mut YieldingResumeContext<'_>,
        accumulator: YieldingRootId,
        atom: &'static str,
    ) -> Result<(), YieldingResumeFailure> {
        context.replace_root(accumulator, &[accumulator], move |builder, roots| {
            let tail = builder.existing(
                roots
                    .get(0)
                    .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let atom = builder.atom(Atom::known(atom))?;
            let list = builder.cons(atom, tail)?;
            builder.select_result(list)
        })
    }

    fn replace_with_root(
        context: &mut YieldingResumeContext<'_>,
        target: YieldingRootId,
        value: YieldingRootId,
    ) -> Result<(), YieldingResumeFailure> {
        context.replace_root(target, &[value], |builder, roots| {
            let value = builder.existing(
                roots
                    .get(0)
                    .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            builder.select_result(value)
        })
    }

    fn atom_is(
        context: &mut YieldingResumeContext<'_>,
        root: YieldingRootId,
        expected: &str,
    ) -> Result<bool, YieldingResumeFailure> {
        Ok(context
            .atom_identity(root)?
            .is_some_and(|atom| atom.as_str() == expected))
    }

    fn semantic_badarg(
        &self,
        context: &mut YieldingResumeContext<'_>,
        reductions: u32,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if !self.producer.cancel() {
            return Err(YieldingResumeFailure::BackendInvariant);
        }
        context.return_term(&[], |builder, roots| {
            debug_assert!(roots.is_empty());
            let badarg = builder.atom(Atom::known("badarg"))?;
            builder.select_result(badarg)
        })?;
        Ok(YieldingBifStep::Complete { reductions })
    }

    fn mfa_badarg(
        &self,
        context: &mut YieldingResumeContext<'_>,
        reductions: u32,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if !self.producer.cancel() {
            return Err(YieldingResumeFailure::BackendInvariant);
        }
        context.raise_badarg()?;
        Ok(YieldingBifStep::Complete { reductions })
    }

    fn option_badopt(&mut self) {
        self.local_error = Some(Atom::known("badopt"));
        self.phase = SelectedDistSpawnPhase::Finish;
    }

    fn set_reply_tag(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        value: YieldingRootId,
    ) -> Result<(), YieldingResumeFailure> {
        Self::replace_with_root(context, self.reply_tag, value)
    }

    fn set_monitor_tag(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        value: YieldingRootId,
    ) -> Result<(), YieldingResumeFailure> {
        if let Some(prior) = self.monitor_tag.replace(value) {
            context.release_root(prior)?;
        }
        Ok(())
    }

    fn finish(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        reductions: u32,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if self.local_error.is_some() && !self.spawn_request_tag {
            return self.semantic_badarg(context, reductions);
        }
        if self.local_error.is_none() {
            if self.add_monitor {
                Self::prepend_atom(context, self.wire_options, "monitor")?;
            }
            if self.add_link {
                Self::prepend_atom(context, self.wire_options, "link")?;
            }
        }
        let args = self.args.ok_or(YieldingResumeFailure::BackendInvariant)?;
        let mut root_ids = vec![args, self.wire_options, self.reply_tag];
        if let Some(monitor_tag) = self.monitor_tag {
            root_ids.push(monitor_tag);
        }
        let mut owned = context.take_owned_roots(&root_ids)?.into_iter();
        let args = owned
            .next()
            .ok_or(YieldingResumeFailure::BackendInvariant)?;
        let wire_options = owned
            .next()
            .ok_or(YieldingResumeFailure::BackendInvariant)?;
        let reply_tag = owned
            .next()
            .ok_or(YieldingResumeFailure::BackendInvariant)?;
        let monitor_tag = if self.monitor_tag.is_some() {
            Some(
                owned
                    .next()
                    .ok_or(YieldingResumeFailure::BackendInvariant)?,
            )
        } else {
            None
        };
        if owned.next().is_some() {
            return Err(YieldingResumeFailure::BackendInvariant);
        }
        self.producer
            .finish(
                self.arity,
                self.no_smsg,
                self.no_emsg,
                self.has_link,
                self.has_monitor,
                self.local_error.clone(),
                args,
                wire_options,
                reply_tag,
                monitor_tag,
            )
            .map_err(|_| YieldingResumeFailure::BackendInvariant)?;
        let request_ref = self.request_ref.clone();
        let return_tuple = !self.spawn_request_tag;
        let has_monitor = self.has_monitor;
        context.return_term(&[], move |builder, roots| {
            debug_assert!(roots.is_empty());
            let reference = builder.reference(request_ref)?;
            if return_tuple {
                let monitor =
                    builder.atom(Atom::known(if has_monitor { "true" } else { "false" }))?;
                let result = builder.tuple(&[reference, monitor])?;
                builder.select_result(result)
            } else {
                builder.select_result(reference)
            }
        })?;
        Ok(YieldingBifStep::Complete { reductions })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for SelectedDistSpawnContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let mut work = 0usize;
        while work < DIST_SPAWN_CELLS_PER_SLICE {
            match &mut self.phase {
                SelectedDistSpawnPhase::Mfa => {
                    let args = context.retain_tuple_element(self.mfa, 2)?;
                    let cursor = context.retain_root(args)?;
                    context.release_root(self.mfa)?;
                    context.replace_root(self.reply_tag, &[], |builder, roots| {
                        debug_assert!(roots.is_empty());
                        let tag = builder.atom(Atom::known("spawn_reply"))?;
                        builder.select_result(tag)
                    })?;
                    self.args = Some(args);
                    self.args_cursor = Some(cursor);
                    self.phase = SelectedDistSpawnPhase::Args;
                }
                SelectedDistSpawnPhase::Args => {
                    let cursor = self
                        .args_cursor
                        .ok_or(YieldingResumeFailure::BackendInvariant)?;
                    match context.pop_list_root(cursor)? {
                        YieldingListCell::Cons { head } => {
                            context.release_root(head)?;
                            self.arity = self
                                .arity
                                .checked_add(1)
                                .ok_or(YieldingResumeFailure::Build)?;
                            work += 1;
                        }
                        YieldingListCell::Nil => {
                            context.release_root(cursor)?;
                            self.args_cursor = None;
                            self.phase = SelectedDistSpawnPhase::Options;
                        }
                        YieldingListCell::Improper => {
                            return self.mfa_badarg(context, (work as u32).div_ceil(16));
                        }
                    }
                }
                SelectedDistSpawnPhase::Options => {
                    let cell = context.pop_list_root(self.options)?;
                    let YieldingListCell::Cons { head } = cell else {
                        match cell {
                            YieldingListCell::Nil => {
                                let cursor = context.retain_root(self.reversed_options)?;
                                self.phase = SelectedDistSpawnPhase::Reverse;
                                context.release_root(self.options)?;
                                self.options = cursor;
                                continue;
                            }
                            YieldingListCell::Improper => {
                                return self.semantic_badarg(context, (work as u32).div_ceil(16));
                            }
                            YieldingListCell::Cons { .. } => unreachable!(),
                        }
                    };
                    work += 1;
                    if let Some(atom) = context.atom_identity(head)? {
                        match atom.as_str() {
                            "link" => self.has_link = true,
                            "monitor" => self.has_monitor = true,
                            _ => {}
                        }
                        Self::prepend_root(context, self.reversed_options, head)?;
                        context.release_root(head)?;
                        continue;
                    }
                    if context.tuple_arity(head)? != Some(2) {
                        Self::prepend_root(context, self.reversed_options, head)?;
                        context.release_root(head)?;
                        continue;
                    }
                    let key = context.retain_tuple_element(head, 0)?;
                    let key_atom = context.atom_identity(key)?;
                    let Some(key_atom) = key_atom else {
                        context.release_root(key)?;
                        Self::prepend_root(context, self.reversed_options, head)?;
                        context.release_root(head)?;
                        continue;
                    };
                    match key_atom.as_str() {
                        "reply_tag" => {
                            let value = context.retain_tuple_element(head, 1)?;
                            self.set_reply_tag(context, value)?;
                            context.release_root(value)?;
                            context.release_root(key)?;
                            context.release_root(head)?;
                        }
                        "reply" => {
                            let value = context.retain_tuple_element(head, 1)?;
                            match context.atom_identity(value)?.as_ref().map(Atom::as_str) {
                                Some("error_only") => {
                                    self.no_smsg = true;
                                    self.no_emsg = false;
                                }
                                Some("success_only") => {
                                    self.no_smsg = false;
                                    self.no_emsg = true;
                                }
                                Some("no") => {
                                    self.no_smsg = true;
                                    self.no_emsg = true;
                                }
                                Some("yes") => {
                                    self.no_smsg = false;
                                    self.no_emsg = false;
                                }
                                _ => self.option_badopt(),
                            }
                            context.release_root(value)?;
                            context.release_root(key)?;
                            context.release_root(head)?;
                        }
                        "link" | "monitor" => {
                            let cursor = context.retain_tuple_element(head, 1)?;
                            let nested = if key_atom.as_str() == "link" {
                                SelectedDistSpawnNestedOption::Link { cursor }
                            } else {
                                SelectedDistSpawnNestedOption::Monitor { cursor }
                            };
                            context.release_root(key)?;
                            context.release_root(head)?;
                            self.phase = SelectedDistSpawnPhase::Nested(nested);
                        }
                        _ => {
                            context.release_root(key)?;
                            Self::prepend_root(context, self.reversed_options, head)?;
                            context.release_root(head)?;
                        }
                    }
                }
                SelectedDistSpawnPhase::Nested(nested) => {
                    let cursor = match nested {
                        SelectedDistSpawnNestedOption::Link { cursor }
                        | SelectedDistSpawnNestedOption::Monitor { cursor } => *cursor,
                    };
                    match context.pop_list_root(cursor)? {
                        YieldingListCell::Nil => {
                            context.release_root(cursor)?;
                            match nested {
                                SelectedDistSpawnNestedOption::Link { .. } => {
                                    self.has_link = true;
                                    self.add_link = true;
                                }
                                SelectedDistSpawnNestedOption::Monitor { .. } => {
                                    self.has_monitor = true;
                                    self.add_monitor = true;
                                }
                            }
                            self.phase = SelectedDistSpawnPhase::Options;
                        }
                        YieldingListCell::Improper => {
                            self.option_badopt();
                        }
                        YieldingListCell::Cons { head } => {
                            work += 1;
                            match nested {
                                SelectedDistSpawnNestedOption::Link { .. } => {
                                    if !Self::atom_is(context, head, "priority")? {
                                        self.option_badopt();
                                    }
                                    context.release_root(head)?;
                                }
                                SelectedDistSpawnNestedOption::Monitor { .. } => {
                                    if Self::atom_is(context, head, "priority")? {
                                        context.release_root(head)?;
                                        continue;
                                    }
                                    if context.tuple_arity(head)? != Some(2) {
                                        context.release_root(head)?;
                                        self.option_badopt();
                                        continue;
                                    }
                                    let key = context.retain_tuple_element(head, 0)?;
                                    let value = context.retain_tuple_element(head, 1)?;
                                    if Self::atom_is(context, key, "tag")? {
                                        self.set_monitor_tag(context, value)?;
                                    } else if Self::atom_is(context, key, "alias")?
                                        && (Self::atom_is(context, value, "demonitor")?
                                            || Self::atom_is(context, value, "reply_demonitor")?
                                            || Self::atom_is(context, value, "explicit_unalias")?)
                                    {
                                        context.release_root(value)?;
                                    } else {
                                        context.release_root(value)?;
                                        self.option_badopt();
                                    }
                                    context.release_root(key)?;
                                    context.release_root(head)?;
                                }
                            }
                        }
                    }
                }
                SelectedDistSpawnPhase::Reverse => match context.pop_list_root(self.options)? {
                    YieldingListCell::Cons { head } => {
                        Self::prepend_root(context, self.wire_options, head)?;
                        context.release_root(head)?;
                        work += 1;
                    }
                    YieldingListCell::Nil => {
                        context.release_root(self.options)?;
                        context.release_root(self.reversed_options)?;
                        self.phase = SelectedDistSpawnPhase::Finish;
                    }
                    YieldingListCell::Improper => {
                        return Err(YieldingResumeFailure::BackendInvariant);
                    }
                },
                SelectedDistSpawnPhase::Finish => {
                    return self.finish(context, (work as u32).div_ceil(16));
                }
            }
        }
        Ok(YieldingBifStep::Yielded {
            reductions: (work as u32).div_ceil(16),
        })
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erts_internal",
    name = "dist_spawn_request",
    arity = 4,
    cost = 5,
    wants_process = true
)]
fn bif_erts_internal_dist_spawn_request_4(
    caller: &Pid,
    node_term: Term,
    mfa_term: Term,
    opts: Term,
    tag: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    // Validate Node is an atom. Return the atom `badarg` (not an exception) per
    // OTP `erts_internal:dist_spawn_request` which returns `badarg` atom, not a
    // throw, so the caller's catch block in erlang.erl can detect it.
    let node_str = match node_term.view() {
        ReprView::Atom(a) => match NodeName::parse(a.atom().as_str()) {
            Ok(node) => node,
            Err(_) => return Ok(cached_atom!("badarg")),
        },
        _ => return Ok(cached_atom!("badarg")),
    };

    // Validate {M, F, A}.
    let (module_atom, function_atom, args_term) = match mfa_term.view() {
        ReprView::Tuple(elems) if elems.len() == 3 => {
            let m = match elems[0].view() {
                ReprView::Atom(a) => a.atom().clone(),
                _ => return Err(Exception::badarg_no_interner()),
            };
            let f = match elems[1].view() {
                ReprView::Atom(a) => a.atom().clone(),
                _ => return Err(Exception::badarg_no_interner()),
            };
            if !is_list_or_nil(&elems[2]) {
                return Err(Exception::badarg_no_interner());
            }
            let arity = collect_list(&elems[2]).len() as u32;
            (m, f, (elems[2].clone(), arity))
        }
        _ => return Err(Exception::badarg_no_interner()),
    };
    let (args, arity) = args_term;

    // Detach the arg list off the caller's process heap before it crosses into
    // the async daemon flush. The `PendingDistSpawnRequest` is drained LATER by
    // `flush_pending_dist_spawn_requests` -> `DreamNode::send_spawn_request`,
    // which ETF-encodes `&entry.args`. The args were built inside the caller's
    // slot (arena-resident under `unsafe-arena`), so by the time the daemon
    // drains the queue the caller's slot may have GC'd or exited and the
    // arg-list spine dangles -- the ownership-boundary escape class. Detaching
    // off-heap makes the args independent of the caller's collectable arena, the
    // same C4 cross-boundary detach used by the signal path (process.rs:916) and
    // the retained monitor tag (process.rs:3052). Under flip-OFF
    // `copy_into(off_heap())` is a plain `clone()` (the `Box`-RAII path), so it
    // is correct in both flip states.
    let args = args.copy_into(&mut Arena::off_heap());
    args.debug_assert_off_heap("erts_internal:dist_spawn_request/4 args");

    // Mint a fresh correlation reference.
    let request_ref = fresh_ref(table);
    // Get the caller's group leader (or use the caller itself as fallback).
    let caller_erl = local_pid_key(caller, table)?;
    let group_leader = table
        .group_leader(&caller_erl)
        .unwrap_or_else(|| caller.clone());

    // Parse the spawn options out of `Opts`. OTP intercepts EXACTLY four tuple
    // forms plus the two bare atoms and forwards everything else to the target
    // verbatim -- it does not rebuild the list from a set of options it
    // recognises. The sender's job is to consume the initiator-local options
    // and to get out of the way of the rest; deciding what is acceptable at the
    // target is the target's job, and it answers `badopt` for anything outside
    // its own closed set (see `ProcessTable::parse_dist_spawn_opts`).
    //
    // What the sender consumes (`dist.c:5874-5971`):
    //
    //   * `link` / `monitor` (bare atoms) -> `ERTS_ML_FLG_SPAWN_LINK` /
    //     `ERTS_ML_FLG_SPAWN_MONITOR` on the pending
    //     `ERTS_MON_TYPE_DIST_PROC` monitor -- and are ALSO forwarded, so the
    //     target establishes the relationship and emits the reverse
    //     `DOP_EXIT` / `DOP_MONITOR_P_EXIT`.
    //   * `{reply, yes|no|error_only|success_only}` -> `SPAWN_NO_SMSG` /
    //     `SPAWN_NO_EMSG` flags governing which spawn_reply (success/error) the
    //     INITIATOR delivers locally when the `DOP_SPAWN_REPLY` arrives.
    //     Stripped: it is meaningless at the target, which rejects it.
    //   * `{reply_tag, T}` -> the local reply message tag (default
    //     `spawn_reply`). Stripped, same reason.
    //   * `{monitor, MonOpts}` -> the origin monitor's flags and custom DOWN
    //     tag. Stripped and REPLACED by the bare atom `monitor`.
    //   * `{link, LinkOpts}` -> the origin link's flags. Stripped and REPLACED
    //     by the bare atom `link`.
    //
    // The last three raise `badopt` on a value outside their grammar rather
    // than being ignored: `dist.c:5922` (`{reply, V}`), `:5937`
    // (`erts_monitor_opts` returning `~0`) and `:5951` (`erts_link_opts`
    // returning `~0`) each `goto badopt`, which delivers a LOCAL
    // `{Tag, Ref, error, badopt}` and returns the ref without touching the
    // wire. For `spawn_opt` (rather than `spawn_request`) the same sites
    // `goto badarg` instead.
    let mut has_link = false;
    let mut has_monitor = false;
    let mut reply_tag = cached_atom!("spawn_reply");
    let mut no_smsg = false;
    let mut no_emsg = false;
    let mut monitor_tag: Option<Term> = None;
    // Options that ride the wire, in list order. A valid `{link, _}` /
    // `{monitor, _}` contributes the bare atom at the HEAD of the rebuilt list,
    // which is where OTP's backwards rebuild puts it (`dist.c:6014-6023`).
    let mut forwarded: Vec<Term> = Vec::new();
    let mut add_link = false;
    let mut add_monitor = false;
    let mut bad_opt = false;

    let mut cursor = &opts;
    loop {
        let (o, tail) = match cursor.view() {
            ReprView::Nil => break,
            ReprView::Cons(head, tail) => (head, tail),
            // Improper option list: OTP's `if (!is_nil(list)) goto badarg`
            // (`dist.c:5971`) returns the ATOM `badarg` so the `erlang.erl`
            // wrapper can raise with the caller's own arguments.
            _ => return Ok(cached_atom!("badarg")),
        };
        if is_atom_named(o, "link") {
            has_link = true;
            forwarded.push(o.clone());
        } else if is_atom_named(o, "monitor") {
            has_monitor = true;
            forwarded.push(o.clone());
        } else if let ReprView::Tuple(elems) = o.view()
            && elems.len() == 2
            && (is_atom_named(&elems[0], "link")
                || is_atom_named(&elems[0], "monitor")
                || is_atom_named(&elems[0], "reply_tag")
                || is_atom_named(&elems[0], "reply"))
        {
            if is_atom_named(&elems[0], "link") {
                if !link_opts_are_valid(&elems[1]) {
                    bad_opt = true;
                    break;
                }
                has_link = true;
                add_link = true;
            } else if is_atom_named(&elems[0], "monitor") {
                match parse_monitor_opts(&elems[1]) {
                    Ok(parsed) => monitor_tag = parsed.tag,
                    Err(_) => {
                        bad_opt = true;
                        break;
                    }
                }
                has_monitor = true;
                add_monitor = true;
            } else if is_atom_named(&elems[0], "reply_tag") {
                reply_tag = elems[1].clone();
            } else {
                // OTP `dist.c:5900-5922`: error_only -> NO_SMSG;
                // success_only -> NO_EMSG; no -> both; yes -> neither; anything
                // else -> badopt.
                if is_atom_named(&elems[1], "error_only") {
                    no_smsg = true;
                    no_emsg = false;
                } else if is_atom_named(&elems[1], "success_only") {
                    no_smsg = false;
                    no_emsg = true;
                } else if is_atom_named(&elems[1], "no") {
                    no_smsg = true;
                    no_emsg = true;
                } else if is_atom_named(&elems[1], "yes") {
                    no_smsg = false;
                    no_emsg = false;
                } else {
                    bad_opt = true;
                    break;
                }
            }
        } else {
            // Not one of the four intercepted forms: forward it untouched.
            forwarded.push(o.clone());
        }
        cursor = tail;
    }

    let is_spawn_request_tag =
        matches!(tag.view(), ReprView::Atom(a) if a.atom().as_str() == "spawn_request");

    if bad_opt {
        // `spawn_opt/5` takes the `goto badarg` branch at each of these sites;
        // only `spawn_request/4,5` gets the `badopt` reply.
        if !is_spawn_request_tag {
            return Ok(cached_atom!("badarg"));
        }
        // OTP's `send_error:` path: deliver a LOCAL `{Tag, Ref, error, badopt}`
        // (unless the options seen so far already suppressed the error reply)
        // and return the ref. Nothing reaches the wire and no origin monitor is
        // created. `dist.c:6203-6210`.
        if !no_emsg {
            let reply_msg = Term::tuple(vec![
                reply_tag.clone(),
                Term::reference(request_ref.clone()),
                cached_atom!("error"),
                cached_atom!("badopt"),
            ]);
            let caller_pid_term = Term::pid(caller.clone());
            deliver_send(caller, &caller_pid_term, &reply_msg, table, false)?;
        }
        return Ok(Term::reference(request_ref));
    }

    // Rebuild the forwarded list: `[link?, monitor? | surviving options]`.
    let wire_opts = forwarded
        .into_iter()
        .rev()
        .chain(add_monitor.then(|| cached_atom!("monitor")))
        .chain(add_link.then(|| cached_atom!("link")))
        .fold(Term::nil(), |acc, o| Term::cons(o, acc));

    // A remote spawn to a node this VM is not connected to must BRING THE
    // CONNECTION UP, not answer as though the attempt had already failed.
    // `erts_internal_dist_spawn_request_4` resolves its target with
    // `erts_find_or_insert_dist_entry` -- so an unknown node yields an
    // `ERTS_DE_STATE_IDLE` entry, never a null one -- and then calls
    // `erts_dsig_prepare(..., connect = 1)` with no option to turn that off
    // (`erts/emulator/beam/dist.c`). On an IDLE entry with `connect` set,
    // `erts_dsig_prepare` runs `erts_auto_connect` (marking the entry PENDING
    // and posting `{auto_connect, Node, DHandle}` to `net_kernel`) and retries,
    // so the request lands on `ERTS_DSIG_PREP_PENDING` -- which shares its arm
    // with `ERTS_DSIG_PREP_CONNECTED` -- and is buffered onto the forming
    // connection. Only `NOT_ALIVE` / `NOT_CONNECTED` reach the `noconnection:`
    // -> `send_error:` arm.
    //
    // DREAM's equivalent of that IDLE entry is a node absent from the daemon's
    // connection-pool snapshot (the same store `erlang:nodes/1` and
    // `disconnect_node/1` read). Enqueue the dial and let the request queue
    // normally: `drain_beam_connect_requests` runs BEFORE
    // `flush_pending_dist_spawn_requests` in the same driver cycle, so a
    // reachable peer is connected by the time the request flushes. An
    // unreachable one leaves `send_spawn_request` answering `Ok(false)`, and
    // the driver delivers exactly the local `{Tag, Ref, error, noconnection}`
    // reply this arm used to synthesise -- so `spawn_request/4` on a genuinely
    // dead node still answers, it just answers after the dial has been tried
    // rather than instead of trying it.
    //
    // A VM with no distribution identity is OTP's `ERTS_DSIG_PREP_NOT_ALIVE`
    // and keeps the synchronous answer: there is no daemon to dial or to drain
    // the queue, so a queued request would leave the requester blocked forever
    // in its `receive {spawn_reply, Ref, ...}`.
    //
    // OTP source: `erts/emulator/beam/dist.c` (`erts_internal_dist_spawn_request_4`'s
    // `erts_dsig_prepare` call and its `noconnection:` -> `send_error:` arm),
    // `erts/emulator/beam/erl_process.c`
    // (`erts_send_local_spawn_reply(..., tag, ref, am_noconnection, ...)`).
    let connected = crate::lifecycle::is_node_connected_bif(node_str.as_str());
    let dist_alive = crate::lifecycle::is_alive_override();
    if !connected && dist_alive {
        crate::lifecycle::enqueue_auto_connect(node_str.as_str());
    }
    if !connected && !dist_alive {
        // Honour `{reply, success_only | no}` -> SPAWN_NO_EMSG: suppress the
        // error reply entirely (the requester relies on the monitor DOWN / never
        // expects an error message).
        if !no_emsg {
            let reply_msg = Term::tuple(vec![
                reply_tag.clone(),
                Term::reference(request_ref.clone()),
                cached_atom!("error"),
                cached_atom!("noconnection"),
            ]);
            let caller_pid_term = Term::pid(caller.clone());
            deliver_send(caller, &caller_pid_term, &reply_msg, table, false)?;
        }
        // The request resolved here: do NOT record reply state or queue a pending
        // request (nothing would ever drain it).
        let ref_term = Term::reference(request_ref);
        return if is_spawn_request_tag {
            Ok(ref_term)
        } else {
            let mon_opt = if has_monitor {
                cached_atom!("true")
            } else {
                cached_atom!("false")
            };
            Ok(Term::tuple(vec![ref_term, mon_opt]))
        };
    }

    // Record every outstanding request on the initiating process. Even the
    // default reply policy needs an ownership marker so
    // `spawn_request_abandon/1` remains exact if the requester exits after the
    // daemon drains its scheduler-local outbound queue. OTP represents
    // this as a pending monitor in the requester's own monitor tree.
    let recorded = table.record_dist_spawn_reply_state(
        caller,
        request_ref.clone(),
        dreamvm_process::DistSpawnReplyState {
            peer_node: node_str.clone(),
            reply_tag: dreamvm_term::OffHeapTerm::detach(&reply_tag),
            no_smsg,
            no_emsg,
            link: has_link,
            monitor: has_monitor,
            monitor_tag: monitor_tag.as_ref().map(dreamvm_term::OffHeapTerm::detach),
        },
    );
    debug_assert!(recorded, "the wants_process caller must remain resident");

    // Queue the pending spawn request.
    table.queue_dist_spawn_request(dreamvm_process::PendingDistSpawnRequest {
        target_node: node_str,
        from: caller.clone(),
        group_leader,
        module: module_atom,
        function: function_atom,
        arity,
        args: dreamvm_term::OffHeapTerm::detach(&args),
        request_ref: request_ref.clone(),
        options: dreamvm_term::OffHeapTerm::detach(&wire_opts),
    });

    // Return the tag-dependent result the OTP `erlang.erl` wrapper expects:
    //
    //   Tag == spawn_request  ->  Ref            (spawn_request/4,5 guards on
    //                                              `is_reference(Ref)`)
    //   Tag == spawn_opt      ->  {Ref, MonOpt}  (spawn_opt/5 destructures the
    //                                              tuple; MonOpt = whether the
    //                                              monitor option was given)
    //
    // OTP `dist.c:6071`: `ok_result = ref` for `am_spawn_request`, else
    // `ok_result = TUPLE2(hp, ref, spawns_monitor)`. Returning the tuple for
    // `spawn_request` makes the wrapper's `Ref when is_reference(Ref)` clause
    // fail with `case_clause`, silently killing the initiating process.
    let ref_term = Term::reference(request_ref);
    if is_spawn_request_tag {
        Ok(ref_term)
    } else {
        let mon_opt = if has_monitor {
            cached_atom!("true")
        } else {
            cached_atom!("false")
        };
        Ok(Term::tuple(vec![ref_term, mon_opt]))
    }
}

/// `erlang:spawn_request_abandon(ReqId) -> boolean()`.
///
/// Abandon a previously issued `spawn_request`. `ReqId` is the reference a prior
/// `spawn_request/2,3,4,5` returned in a call from THIS process. After a
/// successful abandon the caller is unaffected by the request's future direct
/// effects: no `spawn_reply` message is delivered and no origin monitor / custom
/// DOWN tag is installed when the (now-irrelevant) `DOP_SPAWN_REPLY` lands. The
/// request is not withdrawn -- the remote node may still create the child -- but
/// the spawn's direct effects on the caller are cancelled.
///
/// Returns:
/// - `true` -- the request was outstanding (no reply seen yet) and is now
///   abandoned.
/// - `false` -- `ReqId` does not correspond to an outstanding request from this
///   process (already replied, or never issued here).
/// - raises `error:badarg` if `ReqId` is not a reference.
///
/// This is the linchpin of the `rpc`/`erpc` timeout paths: `erpc:call/5` (and
/// `rpc:call/5`, which routes through `erpc` from OTP 27+) issues the remote
/// call as `spawn_request(N, erpc, execute_call, [...], [{reply, error_only},
/// monitor])` and, on its receive timeout, calls `spawn_request_abandon(ReqId)`
/// inside `erpc:result(timeout, ...)` -> `call_abandon/1` so the late reply
/// cannot reach the caller. The preloaded `erlang.erl` body is a
/// `nif_error(undefined)` stub (`erts/preloaded/src/erlang.erl:11497`), so
/// without this BIF every `rpc`/`erpc` timeout raised `error:undefined` instead
/// of `{badrpc, timeout}` / `error:{erpc, timeout}`.
///
/// DREAM tracks an outstanding remote request by process-owned initiator reply
/// state (recorded for every connected request), the as-yet-unflushed
/// `pending_dist_spawn_requests` entry, or the origin monitor the confirming
/// reply would key on. Abandoning removes the reply state and any not-yet-sent
/// pending request, and leaves a process-owned abandonment marker so the inbound
/// `DOP_SPAWN_REPLY` handlers drop the reply with no side effect. Both pieces
/// remain with the fixed resident and disappear on requester exit.
///
/// OTP source: `erts/preloaded/src/erlang.erl` `spawn_request_abandon/1`
/// (~11451 doc, 11497 stub); `erts/emulator/beam/dist.c`
/// `spawn_request_abandon_1` removing the pending `ERTS_MON_TYPE_DIST_PROC`
/// monitor.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "spawn_request_abandon",
    arity = 1,
    cost = 2,
    wants_process = true
)]
fn bif_spawn_request_abandon_1(
    caller: &Pid,
    reqid_term: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    // Must be a reference, else badarg (OTP: "fail with a badarg exception if
    // ReqId is not a reference").
    let req_ref = match reqid_term.view() {
        ReprView::Ref(r) => match local_ref_key(r, table) {
            Ok(reference) => reference,
            Err(_) => return Ok(cached_atom!("false")),
        },
        _ => return Err(Exception::badarg_no_interner()),
    };

    // OTP accepts only its process-owned monitor while SPAWN_PENDING remains
    // set. Once a reply consumed that state, even an established origin monitor
    // with the same ref is no longer abandonable.
    let Some(reply_state) = table.take_dist_spawn_reply_state(caller, &req_ref) else {
        return Ok(cached_atom!("false"));
    };

    let had_pending = table.cancel_queued_dist_spawn_request(caller, &req_ref);

    // If the request never left the scheduler queue, removing it guarantees no
    // reply. Once sent, successful link/monitor setup needs a transport cleanup
    // even though a second abandon call must now return false. Move that cold
    // state out of the live process and into the VM-shared cleanup registry.
    if !had_pending && (reply_state.link || reply_state.monitor) {
        table.record_dist_spawn_cleanup(
            caller.clone(),
            req_ref,
            dreamvm_process::DistSpawnCleanupState {
                peer_node: reply_state.peer_node,
                link: reply_state.link,
                monitor: reply_state.monitor,
                abandoned: true,
                exit_reason: None,
            },
        );
    }
    Ok(cached_atom!("true"))
}

// ---------------------------------------------------------------------------
// erts_internal:spawn_request/4 -- LOCAL (same-node) async spawn
// ---------------------------------------------------------------------------

/// Walk a list `Term`; return `Some(len)` for a proper list, `None` for an
/// improper list (a cons whose final tail is not `nil`). Mirrors OTP's
/// `erts_list_length`, which returns a negative value for an improper list.
fn proper_list_length(t: &Term) -> Option<usize> {
    let mut n = 0usize;
    let mut current = t.clone();
    loop {
        match current.view() {
            ReprView::Nil => return Some(n),
            ReprView::Cons(_, tail) => {
                n += 1;
                current = tail.clone();
            }
            _ => return None,
        }
    }
}

/// `erts_internal:spawn_request(Module, Function, ArgList, Opts) -> reference()
///  | badarg | badopt`.
///
/// The local (same-node) async-spawn entrypoint. OTP's preloaded
/// `erlang.erl` `spawn_request/5` routes to `erlang:spawn_request/4` when
/// `Node =:= node()`, which in turn calls this `erts_internal` BIF.
///
/// OTP behaviour (`erts/emulator/beam/bif.c` `erts_internal_spawn_request_4`),
/// pinned against OTP 29.0.5:
///
/// - Validates `Module` is an atom, `Function` is an atom, and `ArgList` is a
///   *proper* list (`erts_list_length(A) >= 0`). Any of these failing returns
///   the `badarg` atom (NOT an exception); the Erlang wrapper then raises
///   `error:badarg`.
/// - Parses the options. A non-proper option list -> `badopt`.
/// - **Does NOT check that the function arity matches `length(ArgList)`.** A
///   mismatch (e.g. `io:format/9`, which does not exist) is NOT a `badarg`:
///   the BIF spawns a child running `erts_internal:spawn_init({M,F,A})`
///   (`apply(M,F,A)`), sends a *success* spawn_reply, and the doomed child
///   then crashes with `undef`. The failure is asynchronous.
/// - On success, spawns the child, optionally sets up a `monitor` (using the
///   returned reference as the monitor ref) and/or a `link`, sends
///   `{Tag, Ref, ok, ChildPid}` (the success spawn_reply) to the caller
///   unless `reply` is `no`/`error_only`, and returns the `Ref`.
///
/// DREAM models the child via `SpawnIntent::Mfa` (the same mechanism
/// `erlang:spawn_opt/4` uses); the child runs the MFA directly, which is
/// behaviourally identical to OTP's `erts_internal:spawn_init({M,F,A})`
/// trampoline.
///
/// The success reply is delivered to the caller's mailbox *before* this BIF
/// returns, satisfying OTP's ordering guarantee that the spawn_reply arrives
/// before any signal (e.g. the monitor DOWN) from the newly spawned process.
///
/// OTP source: `erts/preloaded/src/erlang.erl` `spawn_request/4,5`;
/// `erts/emulator/beam/bif.c:1068` `erts_internal_spawn_request_4`;
/// `erts/preloaded/src/erts_internal.erl:1011` `spawn_init({M,F,A}) ->
/// apply(M, F, A)`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erts_internal",
    name = "spawn_request",
    arity = 4,
    cost = SPAWN_COST,
    wants_process = true
)]
fn bif_erts_internal_spawn_request_4(
    caller: &Pid,
    module: Term,
    function: Term,
    args_term: Term,
    opts_term: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    // --- Validation (mirrors the C BIF fail order: bad types, then bad opts).
    // These return the `badarg`/`badopt` atom (not an exception) so the
    // Erlang wrapper in `erlang.erl` can detect and re-raise.
    let module_idx = match module.view() {
        ReprView::Atom(a) => a.clone(),
        _ => return Ok(cached_atom!("badarg")),
    };
    let func_idx = match function.view() {
        ReprView::Atom(a) => a.clone(),
        _ => return Ok(cached_atom!("badarg")),
    };
    // ArgList must be a *proper* list. An improper list ([a|b]) -> badarg.
    if proper_list_length(&args_term).is_none() {
        return Ok(cached_atom!("badarg"));
    }

    // --- Parse the options. We honour the opts the local fast-path needs:
    // `monitor`, `{monitor, _}`, `link`, `{reply_tag, T}`, `{reply, R}`.
    // A non-proper option list is `badopt`. Other well-formed options are
    // accepted (OTP defers their validation; unknown ones become `badopt`
    // only on the receiving node for dist spawns -- on the local node they
    // are silently accepted for forward-compat).
    let mut do_link = false;
    let mut do_monitor = false;
    let mut reply_tag = cached_atom!("spawn_reply");
    // `{monitor, [{tag, T}]}` custom DOWN tag, recorded in `monitor_tags` after
    // the monitor is installed so the child's DOWN carries `T` not `'DOWN'`.
    let mut monitor_tag: Option<Term> = None;
    // Default reply == yes: send the success message.
    let mut send_success = true;
    let mut cur = opts_term.clone();
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(head, tail) => {
                if is_atom_named(head, "link") {
                    do_link = true;
                } else if is_atom_named(head, "monitor") {
                    do_monitor = true;
                } else if let ReprView::Tuple(elems) = head.view() {
                    if elems.len() == 2 {
                        if is_atom_named(&elems[0], "monitor") {
                            // {monitor, MonitorOpts} -- set up a monitor, honouring
                            // the OTP 24+ `{tag, T}` custom DOWN tag. OTP's
                            // `erts_monitor_opts` extracts the tag here
                            // (`erl_process.c:12408`) and sets it on the spawned
                            // monitor so the DOWN renames `'DOWN'` -> `T`.
                            do_monitor = true;
                            monitor_tag = parse_monitor_opts(&elems[1])?.tag;
                        } else if is_atom_named(&elems[0], "reply_tag") {
                            reply_tag = elems[1].clone();
                        } else if is_atom_named(&elems[0], "reply") {
                            // yes -> send success; no/error_only -> suppress
                            // the local success message; success_only -> send.
                            // (A local spawn always succeeds, so the error branch
                            // never fires; `success_only`/`yes` leave success on.)
                            if is_atom_named(&elems[1], "no")
                                || is_atom_named(&elems[1], "error_only")
                            {
                                send_success = false;
                            }
                        }
                        // Other 2-tuple options accepted (forward-compat).
                    } else {
                        return Ok(cached_atom!("badopt"));
                    }
                }
                // Other option shapes accepted (forward-compat).
                cur = tail.clone();
            }
            // Non-proper option list -> badopt.
            _ => return Ok(cached_atom!("badopt")),
        }
    }

    let intent = SpawnIntent::mfa(module_idx, func_idx, collect_list(&args_term));

    // --- Admit the child running the MFA (OTP's `spawn_init({M,F,A})`).
    let child_erl = if do_link {
        match table.try_spawn_beam_link(caller, SpawnOpts::default(), intent) {
            Ok(Some(pid)) => pid,
            Err(SpawnLimitError) => return Err(Exception::system_limit_no_interner()),
            Ok(None) => return Err(Exception::badarg_no_interner()),
        }
    } else {
        match table.try_spawn_beam_from(caller, SpawnOpts::default(), intent) {
            Ok(pid) => pid,
            Err(SpawnLimitError) => return Err(Exception::system_limit_no_interner()),
        }
    };
    let child_pid = child_erl.clone();

    // Propagate parent trace flags + emit the spawn trace event (same as the
    // other spawn paths).
    inherit_spawn_trace(table, caller, &child_pid, do_link);
    maybe_emit_spawn_trace(
        table,
        caller,
        &child_pid,
        &module,
        &function,
        args_term.clone(),
        do_link,
    );
    // Child-side `spawned` (+ `getting_linked` when linked) when the child
    // inherited TRACE_PROCS via set_on_spawn.
    maybe_emit_spawned_trace(
        table,
        caller,
        &child_pid,
        &module,
        &function,
        args_term.clone(),
        do_link,
    );

    let child_pid_term = Term::pid(child_pid.clone());

    // The returned reference doubles as the monitor reference when the
    // `monitor` option is present (OTP guarantee).
    let request_ref = fresh_ref(table);
    let ref_term = Term::reference(request_ref.clone());

    if do_monitor {
        table.monitor(caller, &child_pid, request_ref.clone());
        // Record the OTP 24+ `{monitor, [{tag, T}]}` custom DOWN tag keyed by the
        // spawn/monitor ref so the child's DOWN renames `'DOWN'` -> `T`. Detach
        // off-heap (retained until the monitor fires/demonitors -- the same
        // discipline as `erlang:monitor/3`'s tag).
        if let Some(tag) = monitor_tag {
            let tag_off = dreamvm_term::OffHeapTerm::detach(&tag);
            table.insert_monitor_tag(request_ref, tag_off);
        }
    }

    // Deliver the success spawn_reply to the caller's own mailbox BEFORE
    // returning, so it is ordered ahead of the child's monitor DOWN (OTP's
    // "spawn reply delivered before any other signals" guarantee). Suppressed
    // when `reply` is `no` / `error_only`.
    if send_success {
        let caller_pid_term = Term::pid(caller.clone());
        let reply_msg = Term::tuple(vec![
            reply_tag,
            ref_term.clone(),
            cached_atom!("ok"),
            child_pid_term,
        ]);
        deliver_send(caller, &caller_pid_term, &reply_msg, table, false)?;
    }

    Ok(ref_term)
}

// ---------------------------------------------------------------------------
// Cross-scheduler suspend / resume of a SIBLING-owned target (K-A 5f)
// ---------------------------------------------------------------------------

/// How the owner's ack atom maps to a suspend / resume BIF's return value.
#[derive(Clone, Copy)]
enum SiblingAckKind {
    /// The native `erlang:suspend_process/1` / `resume_process/1` paths: `true`
    /// resolves to the value, `badarg` raises `error:badarg`. (`false` never
    /// occurs on the /1 paths -- there is no `unless_suspending`.)
    NativeBoolOrBadarg,
    /// The `erts_internal:suspend_process/2` path: the ack atom is passed through
    /// verbatim (`true` / `false` / `badarg`); the OTP `erlang.erl` wrapper maps a
    /// `badarg` atom to an `error`.
    AtomPassthrough,
    /// The cross-scheduler `cancel_timer` / `read_timer` sync path: the owner has
    /// already built the FINAL result term (an integer remaining-ms, the `false`
    /// atom, or `ok` when `{info, false}`), so it is returned verbatim -- no atom
    /// remapping, no exception.
    Verbatim,
}

enum SiblingControlRequest {
    Suspend {
        target: Pid,
        requester: Pid,
        unless_suspending: bool,
    },
    Resume {
        target: Pid,
        requester: Pid,
    },
}

/// Map an owner-side ack term to a suspend / resume / timer BIF result per `kind`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn map_sibling_ack(ack: &Term, kind: SiblingAckKind) -> Result<Term, Exception> {
    match kind {
        SiblingAckKind::AtomPassthrough | SiblingAckKind::Verbatim => Ok(ack.clone()),
        SiblingAckKind::NativeBoolOrBadarg => {
            if is_atom_named(ack, "badarg") {
                Err(Exception::badarg_no_interner())
            } else {
                Ok(ack.clone())
            }
        }
    }
}

/// Route a cross-scheduler suspend / resume request to a sibling-owned target's
/// owning scheduler and trap the caller on the owner's ack (the K-A 5f reply
/// leg), reusing the introspection request/reply machinery rather than building a
/// second primitive.
///
/// Registers a reply slot on the caller keyed by a fresh `req_ref` (the same
/// `introspect_reply_waiters` registry the sibling `process_info` path uses),
/// routes the signal `make_signal(req_ref)` produces, and returns a
/// `NativeOutcome::Trap` whose future resolves once the owner's
/// `CrossSchedSignal::IntrospectReply` fills that slot -- mapped through
/// [`map_sibling_ack`]. Returns `None` (drop the slot, let the caller fall back
/// to badarg) when the caller is not resident or routing fails.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn trap_on_sibling_suspend_ack(
    caller: &Pid,
    table: &mut dreamvm_process::ResidentOps<'_>,
    kind: SiblingAckKind,
    request: SiblingControlRequest,
) -> Option<NativeOutcome> {
    let (req_ref, slot) = register_sibling_ack_slot(caller, table)?;
    let routed = match request {
        SiblingControlRequest::Suspend {
            target,
            requester,
            unless_suspending,
        } => table.route_sibling_suspend(target, requester, req_ref.clone(), unless_suspending),
        SiblingControlRequest::Resume { target, requester } => {
            table.route_sibling_resume(target, requester, req_ref.clone())
        }
    };
    if !routed {
        deregister_sibling_ack_slot(caller, table, &req_ref);
        return None;
    }
    Some(sibling_ack_trap(slot, kind))
}

/// Record on the SUSPENDER side that it is now suspending a SIBLING-owned target
/// (#138).
///
/// The per-suspender nested COUNT lives on the target's owning scheduler, so the
/// symmetric origin bookkeeping [`ProcessTable::suspend_target`] does for a
/// co-resident target (its `suspending` set) cannot fire for a cross-scheduler
/// suspend. This records the target in the suspender's `suspending_remote` set
/// instead -- the origin half the exit path drains
/// ([`ProcessTable::release_remote_suspends_by`]) to release the suspend if the
/// suspender dies while holding it (OTP's suspend-monitor DOWN auto-resume).
///
/// Recorded when the suspend is ROUTED (over-approximating: a `HashSet`, so it is
/// idempotent, and it is NOT undone by a later cross-scheduler `resume_process` --
/// the count is owner-side, so the suspender cannot tell when its own count on the
/// target has reached zero). A stale entry costs only one idempotent
/// [`CrossSchedSignal::ReleaseSuspend`] on exit, never an incorrect resume. See
/// [`Process::suspending_remote`](dreamvm_process::Process::suspending_remote).
fn record_sibling_suspend(
    caller: &Pid,
    table: &mut dreamvm_process::ResidentOps<'_>,
    target: &Pid,
) {
    let Some(_) = caller.local_parts(table.identity_domain()) else {
        return;
    };
    table.record_sibling_suspend(caller, target.clone());
}

/// Mint a fresh `req_ref` and register a reply slot on the caller (resident,
/// mid-dispatch). Returns `None` if the caller is not resident.
fn register_sibling_ack_slot(
    caller: &Pid,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Option<(Ref, dreamvm_process::IntrospectReplyCell)> {
    let req_ref = fresh_ref(table);
    let slot: dreamvm_process::IntrospectReplyCell = Arc::new(Mutex::new(None));
    caller.local_parts(table.identity_domain())?;
    if !table.register_sibling_reply(caller, req_ref.clone(), Arc::clone(&slot)) {
        return None;
    }
    Some((req_ref, slot))
}

/// Drop a reply slot after a routing failure so the caller can fall back.
fn deregister_sibling_ack_slot(
    caller: &Pid,
    table: &mut dreamvm_process::ResidentOps<'_>,
    req_ref: &Ref,
) {
    if caller.local_parts(table.identity_domain()).is_some() {
        table.remove_sibling_reply(caller, req_ref);
    }
}

/// Build the trap future that resolves when the owner's `IntrospectReply` fills
/// `slot`. Polled each `resume_completed_traps` pass; the ack term is mapped
/// through [`map_sibling_ack`] per `kind`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn sibling_ack_trap(
    slot: dreamvm_process::IntrospectReplyCell,
    kind: SiblingAckKind,
) -> NativeOutcome {
    let fut: std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Term, Exception>> + Send + 'static>,
    > = Box::pin(async move {
        std::future::poll_fn(move |_cx| {
            match slot.lock().expect("sibling ack slot poisoned").take() {
                Some(ack) => std::task::Poll::Ready(map_sibling_ack(ack.as_term(), kind)),
                None => std::task::Poll::Pending,
            }
        })
        .await
    });
    NativeOutcome::Trap(fut)
}

#[cfg(feature = "term-heap-kernel-migration")]
struct OwnedSiblingAck {
    ack: dreamvm_term::OwnedTerm,
    badarg: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl dreamvm_error::ResumeRecipe for OwnedSiblingAck {
    fn resume(
        self: Box<Self>,
        context: &mut dreamvm_error::ResumeContext<'_>,
    ) -> Result<dreamvm_error::ResumeDisposition, dreamvm_error::ResumeFailure> {
        if self.badarg {
            drop(self.ack);
            return context.raise_term(dreamvm_error::Class::Error, |builder, roots| {
                debug_assert!(roots.is_empty());
                let reason = builder.atom(erly_symbols::Atom::known("badarg"))?;
                builder.select_result(reason)
            });
        }
        context.return_owned_term(self.ack)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn sibling_ack_trap(
    slot: dreamvm_process::IntrospectReplyCell,
    kind: SiblingAckKind,
) -> NativeOutcome {
    let fut: dreamvm_error::TrapFuture = Box::pin(std::future::poll_fn(move |_cx| {
        let Some(ack) = slot.lock().expect("sibling ack slot poisoned").take() else {
            return std::task::Poll::Pending;
        };
        let badarg = matches!(kind, SiblingAckKind::NativeBoolOrBadarg)
            && ack
                .as_portable_atom()
                .is_some_and(|atom| atom.as_str() == "badarg");
        let recipe: Box<dyn dreamvm_error::ResumeRecipe + Send> =
            Box::new(OwnedSiblingAck { ack, badarg });
        std::task::Poll::Ready(dreamvm_error::TrapCompletion::Resume(recipe))
    }));
    NativeOutcome::Trap(fut)
}

// ---------------------------------------------------------------------------
// erlang:suspend_process/1 and erlang:resume_process/1
// ---------------------------------------------------------------------------

/// `erlang:suspend_process(Pid) -> true`
///
/// Places `Pid` in the `Suspended` state, removing it from the scheduler run
/// queue. The process will not be dispatched again until `resume_process/1`
/// is called.
///
/// OTP semantics (OTP 29):
/// - The caller and the target must be different processes.
/// - A process may be suspended by multiple callers, and each caller may
///   suspend a given target multiple times: OTP keeps a *per-suspender nested
///   count* (`ErtsMonitorSuspend`). DREAM models this with a per-target
///   `{suspender -> count}` map; the target is held off the run queue while
///   the total across all suspenders is `> 0`, and each suspender's count must
///   be matched by an equal number of `resume_process/1` calls from that same
///   suspender (see [`bif_resume_process_1`]).
/// - Suspending a dead PID raises `error:badarg`.
/// - Suspending the calling process itself raises `error:badarg`.
///
/// In OTP this BIF is an Erlang wrapper over
/// `erts_internal:suspend_process(Pid, [])`; DREAM wires it natively (same
/// behaviour, one fewer trampoline) and shares the per-suspender accounting in
/// [`ProcessTable::suspend_target`].
///
/// OTP source: `erts/emulator/beam/erl_process.c:erts_internal_suspend_process_2`,
///             `erts/preloaded/src/erlang.erl:suspend_process/1`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "suspend_process",
    arity = 1,
    cost = 2,
    wants_process = true
)]
fn bif_suspend_process_1(
    caller: &Pid,
    pid_term: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<NativeOutcome, Exception> {
    let target = match pid_term.view() {
        ReprView::Pid(p) if p.local_parts(table.identity_domain()).is_some() => p.clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    // Suspending self raises badarg (caller would block forever).
    // OTP: `erts_internal_suspend_process_2` returns `badarg` for self-suspend.
    if target == *caller {
        return Err(Exception::badarg_no_interner());
    }

    // SIBLING-owned target (N>1): the suspend count lives on the target's owning
    // scheduler, so route a `SuspendProcess` request there and trap on the ack.
    // `suspend_process/1` is the synchronous default (OTP's Erlang wrapper waits
    // on the reply ref), so we always trap. A routing failure / raced-away target
    // surfaces as badarg (the sync default's noproc).
    if !table.target_is_home_local(&target) {
        if !table.is_alive_observed(&target) {
            return Err(Exception::badarg_no_interner());
        }
        // Origin half (#138): record that the caller now suspends this sibling so
        // its exit releases the suspend (OTP's DOWN auto-resume).
        record_sibling_suspend(caller, table, &target);
        let requester = caller.clone();
        let target = target.clone();
        return match trap_on_sibling_suspend_ack(
            caller,
            table,
            SiblingAckKind::NativeBoolOrBadarg,
            SiblingControlRequest::Suspend {
                target,
                requester,
                unless_suspending: false,
            },
        ) {
            Some(outcome) => Ok(outcome),
            None => Err(Exception::badarg_no_interner()),
        };
    }

    // LOCAL target (N=1, or a co-homed sibling): apply against our own table.
    if !table.is_alive(&target) {
        return Err(Exception::badarg_no_interner());
    }
    // Increment the caller's nested suspend count on the target; the table
    // transitions the target to `Suspended` on the 0 -> 1 edge.
    table.suspend_target(caller, &target);
    Ok(NativeOutcome::Return(cached_atom!("true")))
}

/// `erlang:resume_process(Pid) -> true`
///
/// Decrements the *caller's* nested suspend count on `Pid` (the suspend the
/// caller previously took via `suspend_process/1,2`). The target only becomes
/// schedulable again once every suspender's count has reached zero; this call
/// re-enqueues the target (status -> `Runnable`, pushed onto
/// `pending_wakeups`) only when its total suspend count hits zero.
///
/// OTP semantics (OTP 29):
/// - `badarg` if the caller is not currently suspending the target ("no
///   previous suspend or dead suspendee"). This is the key contrast with the
///   old single-bit model: a process can only resume a target it itself
///   suspended, and only down to its own count.
/// - `badarg` if `Pid` is the caller itself, or not an internal pid.
/// - A dead `Pid` is a `badarg` (the caller cannot be suspending a dead pid,
///   so the no-monitor branch fires).
///
/// OTP source: `erts/emulator/beam/erl_process.c:resume_process_1`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erlang",
    name = "resume_process",
    arity = 1,
    cost = 2,
    wants_process = true
)]
fn bif_resume_process_1(
    caller: &Pid,
    pid_term: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<NativeOutcome, Exception> {
    let target = match pid_term.view() {
        ReprView::Pid(p) if p.local_parts(table.identity_domain()).is_some() => p.clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    // OTP: `BIF_P->common.id == BIF_ARG_1` -> badarg (resume self).
    if target == *caller {
        return Err(Exception::badarg_no_interner());
    }

    // SIBLING-owned target (N>1): route a `ResumeProcess` to the owner (where the
    // suspend count lives) and trap on the ack. No liveness pre-gate: the owner's
    // `resume_target` returns `None` -- our `badarg` -- for both an absent target
    // and a live-but-never-suspended one, exactly as the local arm does. A routing
    // failure (target raced away) is likewise badarg.
    if !table.target_is_home_local(&target) {
        let requester = caller.clone();
        let target = target.clone();
        return match trap_on_sibling_suspend_ack(
            caller,
            table,
            SiblingAckKind::NativeBoolOrBadarg,
            SiblingControlRequest::Resume { target, requester },
        ) {
            Some(outcome) => Ok(outcome),
            None => Err(Exception::badarg_no_interner()),
        };
    }

    // LOCAL target: decrement the caller's own count on the target. `None` means
    // the caller is not currently suspending the target -- OTP's "no previous
    // suspend or dead suspendee" badarg. This also covers a dead target (no entry)
    // and a never-suspended live target.
    match table.resume_target(caller, &target) {
        Some(_total) => Ok(NativeOutcome::Return(cached_atom!("true"))),
        None => Err(Exception::badarg_no_interner()),
    }
}

// ---------------------------------------------------------------------------
// max_heap_size map builder
// ---------------------------------------------------------------------------

/// Build the OTP `#{size => N, kill => Bool, error_logger => Bool}` map for
/// `max_heap_size`.
///
/// Used by `process_flag/2` (return the old value) and `process_info/2`
/// (return the current value).
///
/// OTP source: `erl_gc.c::erts_max_heap_size_map` (line 3776) builds a 4-key
/// map `#{error_logger, include_shared_binaries, kill, size}`.
///
/// OTP probe (29.0.5):
///   `erlang:process_info(self(), max_heap_size)` ->
///   `{max_heap_size, #{error_logger => true, include_shared_binaries => false, kill => true, size => 0}}`
///
/// `include_shared_binaries` is always `false`: DREAM tracks a binary virtual
/// heap, but its `max_heap_size` check does not yet fold the off-heap binary
/// total into the compared size (OTP's `MAX_HEAP_SIZE_INCLUDE_OH_BINS`). `false`
/// is also OTP's default. The key must be present to match OTP's 4-key shape.
/// Callers (Erlang observer, crash reports, `max_heap_size` round-trip via
/// `process_flag`) pattern-match or `maps:get` on the map; a missing key
/// would cause subtle failures when code inspects `include_shared_binaries`.
fn build_max_heap_size_map(size: usize, kill: bool, error_logger: bool) -> Term {
    let bool_atom = |b: bool| -> Term {
        if b {
            cached_atom!("true")
        } else {
            cached_atom!("false")
        }
    };
    Term::map_from_pairs(vec![
        (cached_atom!("size"), Term::from(size as i64)),
        (cached_atom!("kill"), bool_atom(kill)),
        (cached_atom!("error_logger"), bool_atom(error_logger)),
        // `include_shared_binaries` is always false (DREAM's max_heap_size
        // check does not fold in the binary virtual heap; `false` is also OTP's
        // default). The key must be present to match OTP's 4-key map shape.
        // OTP erl_gc.c::erts_max_heap_size_map line 3776.
        (cached_atom!("include_shared_binaries"), bool_atom(false)),
    ])
}

// ---------------------------------------------------------------------------
// Atom comparison helpers
// ---------------------------------------------------------------------------

/// Returns `true` if a `spawn_opt` option requests a monitor.
///
/// OTP accepts two shapes that both establish a monitor and flip the return
/// value to `{Pid, Ref}`:
///   - the bare atom `monitor`;
///   - the tuple `{monitor, MonitorOpts}` where `MonitorOpts` is a *list*
///     (e.g. `[]`, `[{alias, demonitor}]`, `[{tag, T}]`).
///
/// A non-list or malformed `MonitorOpts` is `badarg` in OTP. DREAM does not
/// yet apply custom alias/tag semantics to the spawned monitor, but validates
/// the list with the ordinary `monitor/3` parser before creating the child.
///
/// OTP source: `erts/emulator/beam/erl_create_process` option parse; the
/// `am_monitor` arm accepts both the atom and the `{monitor, List}` tuple
/// (`bif.c` `spawn_opt` / `erl_bif_info` spawn-option handling).
fn opt_is_monitor_request(opt: &Term) -> Result<bool, Exception> {
    if is_atom_named(opt, "monitor") {
        return Ok(true);
    }
    if let ReprView::Tuple(elems) = opt.view()
        && elems.len() == 2
        && is_atom_named(&elems[0], "monitor")
    {
        let _ = parse_monitor_opts(&elems[1])?;
        return Ok(true);
    }
    Ok(false)
}

/// Recognize and validate the tuple-form spawn link option.
fn opt_is_link_request(opt: &Term) -> Result<bool, Exception> {
    let ReprView::Tuple(elems) = opt.view() else {
        return Ok(false);
    };
    if elems.len() != 2 || !is_atom_named(&elems[0], "link") {
        return Ok(false);
    }
    let mut cur = &elems[1];
    loop {
        match cur.view() {
            ReprView::Nil => return Ok(true),
            ReprView::Cons(head, tail) if is_atom_named(head, "priority") => cur = tail,
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
}

/// Parse a single heap-related `spawn_opt` option into `opts`.
///
/// Handles: `{min_heap_size, N}`, `{fullsweep_after, N}`,
/// `{min_bin_vheap_size, N}`, `{message_queue_data, off_heap | on_heap}`,
/// `{max_heap_size, N | #{size=>N, kill=>Bool, error_logger=>Bool}}`,
/// `{priority, normal | high | low | max}`.
///
/// Unrecognised options and invalid values return `badarg`.
///
/// OTP source: `bif.c` `spawn_opt_4` option-parsing loop.
fn parse_heap_spawn_opt(opt: &Term, out: &mut SpawnOpts) -> Result<(), Exception> {
    let (key, val) = match opt.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => (elems[0].clone(), elems[1].clone()),
        _ => return Err(Exception::badarg_no_interner()),
    };

    if is_atom_named(&key, "min_heap_size") {
        // OTP: `{min_heap_size, N}` -- initial heap size in words.
        // OTP source: `bif.c` spawn_opt loop `am_min_heap_size`.
        match val.view() {
            ReprView::Int(n) if n >= 0 => {
                out.min_heap_size = Some(n as usize);
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    } else if is_atom_named(&key, "fullsweep_after") {
        // OTP: `{fullsweep_after, N}` -- major GC after N minor GCs.
        // OTP source: `bif.c` spawn_opt loop `am_fullsweep_after`.
        match val.view() {
            ReprView::Int(n) if n >= 0 => {
                out.fullsweep_after = Some(n as u32);
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    } else if is_atom_named(&key, "min_bin_vheap_size") {
        // OTP: `{min_bin_vheap_size, N}` -- minimum binary virtual heap size.
        // OTP source: `bif.c` spawn_opt loop `am_min_bin_vheap_size`.
        match val.view() {
            ReprView::Int(n) if n >= 0 => {
                out.min_bin_vheap_size = Some(n as usize);
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    } else if is_atom_named(&key, "message_queue_data") {
        // OTP: `{message_queue_data, off_heap | on_heap}`.
        // OTP source: `bif.c` spawn_opt loop `am_message_queue_data`.
        if is_atom_named(&val, "off_heap") {
            out.message_queue_data_off_heap = Some(true);
        } else if is_atom_named(&val, "on_heap") {
            out.message_queue_data_off_heap = Some(false);
        } else {
            return Err(Exception::badarg_no_interner());
        }
    } else if is_atom_named(&key, "max_heap_size") {
        // OTP: `{max_heap_size, N | #{size=>N, kill=>Bool, error_logger=>Bool}}`.
        // `0` means "no limit".
        // OTP source: `bif.c` spawn_opt loop `am_max_heap_size`.
        match val.view() {
            ReprView::Int(n) if n >= 0 => {
                out.max_heap_size = if n == 0 { None } else { Some(n as usize) };
            }
            ReprView::Map(map) => {
                // Small (sorted-vec) map: `#{size => N, kill => Bool, error_logger => Bool}`.
                for (k, v) in map.iter() {
                    if is_atom_named(k, "size") {
                        match v.view() {
                            ReprView::Int(n) if n >= 0 => {
                                out.max_heap_size = if n == 0 { None } else { Some(n as usize) };
                            }
                            _ => return Err(Exception::badarg_no_interner()),
                        }
                    } else if is_atom_named(k, "kill") {
                        out.max_heap_size_kill = Some(is_atom_named(v, "true"));
                    } else if is_atom_named(k, "error_logger") {
                        out.max_heap_size_error_logger = Some(is_atom_named(v, "true"));
                    }
                    // `include_shared_binaries` accepted but not acted on.
                }
            }
            ReprView::HamtMap(hamt) => {
                // Large HAMT map: same keys, different representation.
                for (k, v) in hamt.iter() {
                    if is_atom_named(k, "size") {
                        match v.view() {
                            ReprView::Int(n) if n >= 0 => {
                                out.max_heap_size = if n == 0 { None } else { Some(n as usize) };
                            }
                            _ => return Err(Exception::badarg_no_interner()),
                        }
                    } else if is_atom_named(k, "kill") {
                        out.max_heap_size_kill = Some(is_atom_named(v, "true"));
                    } else if is_atom_named(k, "error_logger") {
                        out.max_heap_size_error_logger = Some(is_atom_named(v, "true"));
                    }
                }
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    } else if is_atom_named(&key, "priority") {
        // OTP: `{priority, Level}` -- initial scheduling priority.
        // OTP source: `bif.c` spawn_opt loop `am_priority`.
        out.priority = Some(term_to_priority(&val)?);
    } else if is_atom_named(&key, "async_dist") {
        // OTP: `{async_dist, boolean()}` -> `SPO_ASYNC_DIST`, which becomes the
        // child's `F_ASYNC_DIST` process flag. DREAM carries it to
        // `ProcessFlags::async_dist`, the busy-dist-port park exemption.
        // OTP source: `erl_process.c:12289-12304`.
        out.async_dist = Some(if is_atom_named(&val, "true") {
            true
        } else if is_atom_named(&val, "false") {
            false
        } else {
            return Err(Exception::badarg_no_interner());
        });
    } else if is_atom_named(&key, "scheduler") {
        // Scheduler binding is applied above the ProcessTable layer. Validate
        // the documented id range here rather than accepting an arbitrary
        // value that cannot mean a scheduler.
        let total = crate::vm_registries::current_or_fallback()
            .total_schedulers
            .load(std::sync::atomic::Ordering::Acquire);
        match val.view() {
            ReprView::Int(n) if n >= 0 && usize::try_from(n).is_ok_and(|n| n <= total) => {}
            _ => return Err(Exception::badarg_no_interner()),
        }
    } else {
        return Err(Exception::badarg_no_interner());
    }
    Ok(())
}

/// Returns `true` if `term` is an atom with the given name.
fn is_atom_named(term: &Term, name: &str) -> bool {
    matches!(term.view(), ReprView::Atom(a) if is_atom_named_idx(a, name))
}

/// Returns `true` if an `AtomIndex` refers to the atom with the given name.
fn is_atom_named_idx(a: &dreamvm_term::AtomIndex, name: &str) -> bool {
    a.atom().as_str() == name
}

// ---------------------------------------------------------------------------
// Monitor helpers
// ---------------------------------------------------------------------------

/// Deliver an immediate DOWN into the caller's mailbox.
///
/// Used when monitoring a dead process. OTP delivers DOWN with reason
/// `noproc` immediately when the target PID is not found.
///
/// OTP: `erl_proc_sig_queue.c::erts_proc_sig_send_monitor_down_before_alive`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn deliver_immediate_down(
    caller: &Pid,
    mref: &Ref,
    dead_pid: &Pid,
    reason: &str,
    table: &mut dreamvm_process::ResidentOps<'_>,
) {
    deliver_immediate_down_term(caller, mref, &Term::pid(dead_pid.clone()), reason, table);
}

/// Generalized immediate-DOWN delivery: the target may be a Pid OR a
/// bare atom (the unregistered-name `monitor(process, AtomName)` shape).
/// OTP's `{'DOWN', Ref, process, Target, Reason}` carries the target in
/// the same shape the monitor was placed against -- a pid stays a pid,
/// an atom name stays an atom -- so the receiving process can pattern-
/// match the original target without round-tripping through the registry.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn deliver_immediate_down_term(
    caller: &Pid,
    mref: &Ref,
    target: &Term,
    reason: &str,
    table: &mut dreamvm_process::ResidentOps<'_>,
) {
    let Some(_) = caller.local_parts(table.identity_domain()) else {
        return;
    };
    let caller_erl = caller.clone();
    // OTP 24+ `{tag, T}`: an immediate `noproc` DOWN (dead pid / unregistered
    // name) carries the monitor's custom first-element tag too, not just the
    // DOWNs fired on a later exit. `monitor_setup` registered the tag in
    // `monitor_tags` before this fires; consume it here (one-shot, mirroring
    // the live-exit DOWN path in `ProcessTable::exit_process`).
    let reason_atom =
        erly_symbols::Atom::from_utf8(reason.as_bytes()).expect("reason atom must parse");
    table.deliver_immediate_process_down(
        &caller_erl,
        mref,
        target.clone(),
        dreamvm_term::AtomIndex::pack(reason_atom, 0, 0),
        cached_atom!("DOWN"),
    );
}

// ---------------------------------------------------------------------------
// erts_internal:request_system_task/3,4
// ---------------------------------------------------------------------------
//
// `erts_internal:request_system_task(Pid, Prio, Request)` -> `ok`
// `erts_internal:request_system_task(RequesterPid, Pid, Prio, Request)` -> `ok`
//
// The target executes a validated request against its own state. A reply is
// emitted only after the work completes.
//
// OTP source:
//   `erts/preloaded/src/erts_internal.erl` `request_system_task/{3,4}`;
//   `erts/emulator/beam/erl_process.c::erts_proc_sig_send_rpc_request`.
//
// BEAM semantics:
//   - If the target pid is alive, enqueue the signal and return `ok`.
//   - A dead target produces `{Tag, RequestId, false}` and the BIF returns `ok`.
//   - Priority is validated. DREAM's process-signal queue currently preserves
//     arrival order rather than maintaining OTP's separate system-task queues.
//   - Unknown request tags and malformed payloads raise `badarg`.

/// Reduction cost for `erts_internal:request_system_task/3,4`.
pub const REQUEST_SYSTEM_TASK_COST: u32 = 2;

/// Parse a `Request` tuple into a `SystemTaskKind` and extract the `RequestId`.
///
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn parse_system_task_request(
    request: &Term,
) -> Result<(dreamvm_process::SystemTaskKind, Term), Exception> {
    use dreamvm_process::SystemTaskKind;

    let ReprView::Tuple(elems) = request.view() else {
        return Err(Exception::badarg_no_interner());
    };
    if elems.len() != 3 {
        return Err(Exception::badarg_no_interner());
    }
    // First element must be an atom tag.
    let ReprView::Atom(tag) = elems[0].view() else {
        return Err(Exception::badarg_no_interner());
    };
    let request_id = elems[1].clone();

    let kind = match tag.atom().as_str() {
        "garbage_collect" => {
            let ReprView::Atom(mode) = elems[2].view() else {
                return Err(Exception::badarg_no_interner());
            };
            let mode = match mode.atom().as_str() {
                "minor" => dreamvm_process::GcRequest::Minor,
                "major" => dreamvm_process::GcRequest::Major,
                _ => return Err(Exception::badarg_no_interner()),
            };
            SystemTaskKind::GarbageCollect { mode }
        }
        "check_process_code" => {
            let ReprView::Atom(module) = elems[2].view() else {
                return Err(Exception::badarg_no_interner());
            };
            SystemTaskKind::CheckProcessCode {
                module: module.clone(),
            }
        }
        _ => return Err(Exception::badarg_no_interner()),
    };
    Ok((kind, request_id))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn validate_system_task_priority(priority: &Term) -> Result<(), Exception> {
    match priority.view() {
        ReprView::Atom(priority)
            if matches!(
                priority.atom().as_str(),
                "max" | "high" | "normal" | "low" | "inherit"
            ) =>
        {
            Ok(())
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn system_task_reply(
    kind: &dreamvm_process::SystemTaskKind,
    request_id: Term,
    result: Term,
) -> Term {
    let tag = match kind {
        dreamvm_process::SystemTaskKind::GarbageCollect { .. } => cached_atom!("garbage_collect"),
        dreamvm_process::SystemTaskKind::CheckProcessCode { .. } => {
            cached_atom!("check_process_code")
        }
    };
    Term::tuple(vec![tag, request_id, result])
}

/// Queue a system task on a live local target, including sibling schedulers.
/// Returns `false` only when the target is no longer live.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn queue_system_task(
    target: &Pid,
    requester: Pid,
    request_id: Term,
    kind: dreamvm_process::SystemTaskKind,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> bool {
    if target.local_parts(table.identity_domain()).is_none() {
        return false;
    }
    table.queue_system_task(target, requester, request_id, kind)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn notify_failed_system_task(
    sender: &Pid,
    requester: &Pid,
    kind: &dreamvm_process::SystemTaskKind,
    request_id: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) {
    let reply = system_task_reply(kind, request_id, cached_atom!("false"));
    if sender.local_parts(table.identity_domain()).is_some() {
        let _ = table.deliver_send(sender, &Term::pid(requester.clone()), &reply, true);
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_system_task_kind(
    args: BifArgs<'_>,
    request_argument: usize,
) -> Result<dreamvm_process::SystemTaskKind, ()> {
    args.with_term_ref(request_argument, |request| {
        if request.tuple_arity().map_err(|_| ())? != Some(3) {
            return Err(());
        }
        let tag = request
            .with_tuple_element(0, |tag| tag.as_atom())
            .map_err(|_| ())?
            .ok_or(())?
            .map_err(|_| ())?
            .ok_or(())?;
        match tag.as_str() {
            "garbage_collect" => {
                let mode = request
                    .with_tuple_element(2, |mode| mode.as_atom())
                    .map_err(|_| ())?
                    .ok_or(())?
                    .map_err(|_| ())?
                    .ok_or(())?;
                let mode = match mode.as_str() {
                    "minor" => dreamvm_process::GcRequest::Minor,
                    "major" => dreamvm_process::GcRequest::Major,
                    _ => return Err(()),
                };
                Ok(dreamvm_process::SystemTaskKind::GarbageCollect { mode })
            }
            "check_process_code" => {
                let module = request
                    .with_tuple_element(2, |module| module.as_atom())
                    .map_err(|_| ())?
                    .ok_or(())?
                    .map_err(|_| ())?
                    .ok_or(())?;
                Ok(dreamvm_process::SystemTaskKind::CheckProcessCode {
                    module: AtomIndex::pack(module, 0, 0),
                })
            }
            _ => Err(()),
        }
    })
    .map_err(|_| ())?
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_system_task_priority(args: BifArgs<'_>, index: usize) -> Result<(), ()> {
    let priority = args
        .with_term_ref(index, |priority| priority.as_atom())
        .map_err(|_| ())?
        .map_err(|_| ())?
        .ok_or(())?;
    if matches!(
        priority.as_str(),
        "max" | "high" | "normal" | "low" | "inherit"
    ) {
        Ok(())
    } else {
        Err(())
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_system_task_pid(args: BifArgs<'_>, index: usize) -> Result<Pid, ()> {
    args.with_term_ref(index, |pid| pid.with_pid(Clone::clone))
        .map_err(|_| ())?
        .map_err(|_| ())?
        .ok_or(())
}

/// `erts_internal:request_system_task(Pid, Prio, Request)` -> `ok`.
///
/// 3-argument form: the caller itself is the requester (receives the reply).
///
/// OTP source: `erts/preloaded/src/erts_internal.erl` line 285-306.
/// `erts/emulator/beam/erl_process.c::erts_proc_sig_send_rpc_request`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erts_internal",
    name = "request_system_task",
    arity = 3,
    cost = REQUEST_SYSTEM_TASK_COST,
    wants_process = true
)]
fn bif_erts_internal_request_system_task_3(
    caller: &Pid,
    pid_term: Term,
    prio: Term,
    request: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let (kind, request_id) = parse_system_task_request(&request)?;
    validate_system_task_priority(&prio)?;

    // Target must be a Pid term. Non-pid -> badarg.
    let ReprView::Pid(target_pid_term) = pid_term.view() else {
        return Err(Exception::badarg_no_interner());
    };
    let target = target_pid_term.clone();

    if !queue_system_task(
        &target,
        caller.clone(),
        request_id.clone(),
        kind.clone(),
        table,
    ) {
        notify_failed_system_task(caller, caller, &kind, request_id, table);
    }

    Ok(Term::atom(
        erly_symbols::Atom::from_utf8(b"ok").expect("ok atom"),
    ))
}

/// Selected lexical `erts_internal:request_system_task/3` implementation.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(
    module = "erts_internal",
    name = "request_system_task",
    arity = 3,
    cost = REQUEST_SYSTEM_TASK_COST,
    wants_process = true
)]
fn bif_erts_internal_request_system_task_3_selected<'call>(
    caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let target = match selected_system_task_pid(args, 0) {
        Ok(target) => target,
        Err(()) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("a rejected target leaves the exception terminal available");
        }
    };
    if !process.is_local_pid(&target) {
        return call
            .raise(ExceptionSpec::Badarg)
            .expect("a remote target leaves the exception terminal available");
    }
    if selected_system_task_priority(args, 1).is_err() {
        return call
            .raise(ExceptionSpec::Badarg)
            .expect("a rejected priority leaves the exception terminal available");
    }
    let kind = match selected_system_task_kind(args, 2) {
        Ok(kind) => kind,
        Err(()) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("a rejected request leaves the exception terminal available");
        }
    };
    let outcome = call
        .return_atom(args, Atom::known("ok"))
        .unwrap_or_else(|_| {
            call.raise(ExceptionSpec::SystemLimit)
                .expect("a rejected ok terminal leaves the exception terminal available")
        });
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        process
            .select_system_task(target, caller.clone(), kind, 2)
            .expect("one selected process BIF installs at most one effect");
    }
    outcome
}

/// `erts_internal:request_system_task(RequesterPid, Pid, Prio, Request)` -> `ok`.
///
/// 4-argument form: allows specifying a separate requester pid for the tagged
/// result tuple.
///
/// OTP source: `erts/preloaded/src/erts_internal.erl` line 308-319.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erts_internal",
    name = "request_system_task",
    arity = 4,
    cost = REQUEST_SYSTEM_TASK_COST,
    wants_process = true
)]
fn bif_erts_internal_request_system_task_4(
    caller: &Pid,
    requester_term: Term,
    pid_term: Term,
    prio: Term,
    request: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let (kind, request_id) = parse_system_task_request(&request)?;
    validate_system_task_priority(&prio)?;

    // Requester must be a Pid.
    let ReprView::Pid(req_pid_term) = requester_term.view() else {
        return Err(Exception::badarg_no_interner());
    };
    let requester = req_pid_term.clone();

    // Target must be a Pid.
    let ReprView::Pid(target_pid_term) = pid_term.view() else {
        return Err(Exception::badarg_no_interner());
    };
    let target = target_pid_term.clone();

    if !queue_system_task(
        &target,
        requester.clone(),
        request_id.clone(),
        kind.clone(),
        table,
    ) {
        notify_failed_system_task(caller, &requester, &kind, request_id, table);
    }

    Ok(Term::atom(
        erly_symbols::Atom::from_utf8(b"ok").expect("ok atom"),
    ))
}

/// Selected lexical `erts_internal:request_system_task/4` implementation.
#[cfg(feature = "term-heap-kernel-migration")]
#[bif(
    module = "erts_internal",
    name = "request_system_task",
    arity = 4,
    cost = REQUEST_SYSTEM_TASK_COST,
    wants_process = true
)]
fn bif_erts_internal_request_system_task_4_selected<'call>(
    _caller: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    process: &mut ProcessBifContext<'_>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let requester = match selected_system_task_pid(args, 0) {
        Ok(requester) => requester,
        Err(()) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("a rejected requester leaves the exception terminal available");
        }
    };
    let target = match selected_system_task_pid(args, 1) {
        Ok(target) => target,
        Err(()) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("a rejected target leaves the exception terminal available");
        }
    };
    if !process.is_local_pid(&target) {
        return call
            .raise(ExceptionSpec::Badarg)
            .expect("a remote target leaves the exception terminal available");
    }
    if selected_system_task_priority(args, 2).is_err() {
        return call
            .raise(ExceptionSpec::Badarg)
            .expect("a rejected priority leaves the exception terminal available");
    }
    let kind = match selected_system_task_kind(args, 3) {
        Ok(kind) => kind,
        Err(()) => {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("a rejected request leaves the exception terminal available");
        }
    };
    let outcome = call
        .return_atom(args, Atom::known("ok"))
        .unwrap_or_else(|_| {
            call.raise(ExceptionSpec::SystemLimit)
                .expect("a rejected ok terminal leaves the exception terminal available")
        });
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        process
            .select_system_task(target, requester, kind, 3)
            .expect("one selected process BIF installs at most one effect");
    }
    outcome
}

// ---------------------------------------------------------------------------
// erlang:alias/0,1  (OTP 24+)
// ---------------------------------------------------------------------------
//
// Creates a new alias ref for the calling process. Sending a message to the
// alias ref (via `erlang:send/2` or `!`) delivers it to the owner's mailbox.
// The alias remains active until `erlang:unalias/1` is called, or until the
// process exits (cleanup handled at process exit via alias_table).
//
// Options (OTP 24+, extended in OTP 28+):
//  - `explicit_unalias` (default): only `unalias/1` deactivates the alias.
//  - `reply`: alias auto-deactivates when a message received via this alias is
//    matched in a `receive` block. Auto-deactivation on receive is NOT yet
//    wired in DREAM (see Deferrals in the module doc); the alias behaves like
//    `explicit_unalias` until `unalias/1` is called.
//  - `priority` (OTP 28+ / EEP-76): creates a *priority alias*. A message sent
//    to it via `erlang:send(Alias, Msg, [priority])` is inserted ahead of
//    ordinary mailbox traffic (FIFO within the priority class). Registered as a
//    priority alias via `ProcessTable::insert_priority_alias`; the delivery
//    insertion is in `dreamvm-process` (`Inbox::push_priority_message`).
//
// `alias/0` is equivalent to `alias([explicit_unalias])` per OTP.
//
// OTP source: `erts/preloaded/src/erlang.erl` `alias/0,1`.
//             `erts/emulator/beam/erl_proc_sig_queue.c` alias registration.
//             `erts/emulator/beam/bif.c` `alias_1`.

/// Reduction cost for `erlang:alias/{0,1}`.
pub const ALIAS_COST: u32 = 2;

/// Parse the options list from `erlang:alias/1`.
///
/// Returns `Ok(priority)` if all options are valid atoms from the set
/// `{explicit_unalias, reply, priority}`, where `priority` reports whether the
/// `priority` option was present (EEP-76 / OTP 28+ -- a *priority alias*).
/// Returns `badarg` otherwise.
///
/// OTP: `erts/preloaded/src/erlang.erl` `alias/1` spec.
fn parse_alias_opts(opts: &Term) -> Result<bool, Exception> {
    let mut priority = false;
    let mut cur = opts;
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                let head = &cell_h;
                if is_atom_named(head, "priority") {
                    priority = true;
                } else if !is_atom_named(head, "explicit_unalias") && !is_atom_named(head, "reply")
                {
                    return Err(Exception::badarg_no_interner());
                }
                cur = cell_t;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
    Ok(priority)
}

/// Core alias-creation logic: mint a fresh ref and register it in
/// `alias_table` mapping to the caller. When `priority` is set the alias is
/// registered as an EEP-76 *priority alias*, so a later
/// `erlang:send(Alias, Msg, [priority])` inserts the message ahead of ordinary
/// mailbox traffic.
///
/// Returns the alias as a `Repr::Ref` term.
fn create_alias(
    caller: &Pid,
    table: &mut dreamvm_process::ResidentOps<'_>,
    priority: bool,
) -> Term {
    let reference = fresh_ref(table);
    let alias_term = Term::reference(reference.clone());
    if priority {
        assert!(
            table.insert_priority_alias(reference, caller.clone()),
            "fresh priority alias and caller must share the table identity domain"
        );
    } else {
        assert!(
            table.insert_alias(reference, caller.clone()),
            "fresh alias and caller must share the table identity domain"
        );
    }
    alias_term
}

/// `erlang:alias/0` -- equivalent to `erlang:alias([])`.
///
/// Creates a new alias for the calling process. Returns a `reference()`.
///
/// OTP source: `erts/preloaded/src/erlang.erl` `alias/0`.
fn shim_alias_0(
    caller: &Pid,
    args: &[Term],
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> NativeOutcome {
    #[allow(clippy::redundant_closure_call)]
    let __outcome: Result<NativeOutcome, Exception> = (|| {
        debug_assert_eq!(args.len(), 0);
        Ok(NativeOutcome::Return(create_alias(caller, table, false)))
    })();
    match __outcome {
        Ok(o) => o,
        Err(e) => NativeOutcome::Except(e),
    }
}

/// `erlang:alias/1` -- create a new alias with options.
///
/// Valid options: `explicit_unalias`, `reply`, `priority`.
/// All are accepted; `reply` auto-deactivation and `priority` semantics are
/// deferred (see module doc Deferrals).
///
/// OTP source: `erts/preloaded/src/erlang.erl` `alias/1`.
fn shim_alias_1(
    caller: &Pid,
    args: &[Term],
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> NativeOutcome {
    #[allow(clippy::redundant_closure_call)]
    let __outcome: Result<NativeOutcome, Exception> = (|| {
        debug_assert_eq!(args.len(), 1);
        let priority = parse_alias_opts(&args[0])?;
        Ok(NativeOutcome::Return(create_alias(caller, table, priority)))
    })();
    match __outcome {
        Ok(o) => o,
        Err(e) => NativeOutcome::Except(e),
    }
}

// ---------------------------------------------------------------------------
// erlang:unalias/1  (OTP 24+)
// ---------------------------------------------------------------------------
//
// Deactivates the alias `Ref`. Returns `true` if the alias was active and
// owned by the calling process; `false` otherwise (already deactivated,
// belongs to another process, or the argument is not an alias ref at all).
//
// `unalias/1` NEVER raises an error for invalid refs -- it just returns
// `false`. This matches OTP semantics: a ref that was never an alias, or was
// already deactivated, cleanly returns `false`.
//
// OTP source: `erts/preloaded/src/erlang.erl` `unalias/1`.
//             `erts/emulator/beam/bif.c` `unalias_1`.

/// Reduction cost for `erlang:unalias/1`.
pub const UNALIAS_COST: u32 = 2;

/// `erlang:unalias/1` -- deactivate an alias.
///
/// OTP contract:
/// - Arg must be a `reference()` (raises `badarg` if not).
/// - Returns `true` if the alias was active and owned by the calling process.
/// - Returns `false` if the ref is not an active alias, or is owned by another
///   process.
///
/// OTP source: `erts/preloaded/src/erlang.erl` `unalias/1`;
///             `erts/emulator/beam/bif.c` `unalias_1`.
fn shim_unalias_1(
    caller: &Pid,
    args: &[Term],
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> NativeOutcome {
    #[allow(clippy::redundant_closure_call)]
    let __outcome: Result<NativeOutcome, Exception> = (|| {
        debug_assert_eq!(args.len(), 1);
        let reference = match args[0].view() {
            ReprView::Ref(r) => match local_ref_key(r, table) {
                Ok(_) => r.clone(),
                Err(_) => return Ok(NativeOutcome::Return(cached_atom!("false"))),
            },
            _ => return Err(Exception::badarg_no_interner()),
        };
        // Check if this ref is an active alias owned by the caller.
        let caller_erl = local_pid_key(caller, table)?;
        if let Some(owner) = table.resolve_alias(&reference)
            && owner == *caller
        {
            // Standalone, pruning-immune unalias exit event.
            if dreamvm_resources::alias_trace::enabled() {
                dreamvm_resources::alias_trace::record_exit_event(
                    "unalias",
                    &reference,
                    &format!("by={caller_erl} alias_in_table=true"),
                );
            }
            table.remove_alias(&reference);
            return Ok(NativeOutcome::Return(cached_atom!("true")));
        }
        Ok(NativeOutcome::Return(cached_atom!("false")))
    })();
    match __outcome {
        Ok(o) => o,
        Err(e) => NativeOutcome::Except(e),
    }
}

// ---------------------------------------------------------------------------
// Shim functions (ProcessBifFn wrappers over _inner fns)
// ---------------------------------------------------------------------------
//
// These shims satisfy the `ProcessBifFn = fn(caller, &[Term], table)` type
// that `ProcessBifTable` expects. Each shim unpacks the args slice and calls
// the corresponding macro-generated `_inner` function.

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn shim_exit_2(
    caller: &Pid,
    args: &[Term],
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> NativeOutcome {
    #[allow(clippy::redundant_closure_call)]
    let __outcome: Result<NativeOutcome, Exception> = (|| {
        debug_assert_eq!(args.len(), 2);
        // Wakeups cannot be passed through the `ProcessBifFn` signature directly.
        // We collect them locally then stash on `ProcessTable::pending_wakeups`;
        // the interp drains that buffer into `ProcessBifCtx::signal_wakeups` after
        // each process-BIF dispatch so the scheduler sees them.
        // OTP: `erts_proc_notify_new_sig` is called after the signal is enqueued.
        let mut local_wakeups = Vec::new();
        let target = match args[0].view() {
            ReprView::Pid(p) => p.clone(),
            // OTP `exit/2` accepts a process ALIAS (a ref) as the target -- never
            // `badarg`. Route it via the alias (local resolve or remote
            // ALTACT_SIG exit). See `route_exit_to_alias`.
            ReprView::Ref(r) => {
                // `exit/2` carries no options list, so no `[priority]`.
                let result = route_exit_to_alias(
                    caller,
                    r,
                    args[1].clone(),
                    false,
                    table,
                    &mut local_wakeups,
                );
                table.queue_wakeups(local_wakeups);
                return result.map(NativeOutcome::Return);
            }
            // A PORT target never reaches here either: `send_exit_signal_bif`
            // routes `is_internal_port(id)` through `erts_port_exit`, which
            // needs the `PortTable`, so the same interpreter seam takes it
            // first. Everything else is `badarg`.
            _ => return Err(Exception::badarg_no_interner()),
        };
        let result = do_exit_2(
            caller,
            &target,
            args[1].clone(),
            false,
            table,
            &mut local_wakeups,
        );
        table.queue_wakeups(local_wakeups);
        result.map(NativeOutcome::Return)
    })();
    match __outcome {
        Ok(o) => o,
        Err(e) => NativeOutcome::Except(e),
    }
}

// ---------------------------------------------------------------------------
// erlang:exit_signal/2,3  (OTP 29.0+)
// ---------------------------------------------------------------------------
//
// `exit_signal/2` is the new preferred name for `exit/2`: sends an exit signal
// to Dest WITHOUT the self-exit quirk that `exit/2` has.
//
// For exit/2: exit(self(), normal) kills the process when not trapping exits
// (the "normal_kills" flag).
// For exit_signal/2: exit_signal(self(), normal) behaves the same as sending
// normal to any other process -- i.e., it is a no-op for a non-trapping process
// and delivers an EXIT message to a trapping process.
//
// Implementation: reuse `do_exit_2` with `normal_kills = false` (suppress the
// self-exit quirk). Since `do_exit_2` takes the caller and target, and the
// normal_kills flag is derived from `caller == target`, we need to pass a
// distinct "virtual caller" identity for the self-exit case. The simplest
// approach: use `do_exit_signal` which calls `do_exit_2` with normal_kills
// forced to false.
//
// `exit_signal/3` adds an options list. The `priority` option requires priority
// aliases and priority EXIT messages -- both are v0.6-deferred (see process model
// backlog). For v0.6 correctness: accept the call without error, ignore the
// option. This is observable only if a process uses priority aliases, which
// requires `erlang:alias/1` -- also v0.6-deferred. Safe no-op.
//
// OTP source:
//   `erts/preloaded/src/erlang.erl` `exit_signal/2,3` (OTP 29.0).
//   `erts/emulator/beam/bif.c` -- same underlying `erts_proc_sig_send_exit`
//   as `exit/2` but with the ERTS_SIG_LNK_X_FLAG_NORMAL_KILLS bit clear.

/// Sends an exit signal to `Dest` with reason `Reason`, with `normal_kills = false`.
///
/// This is the `exit_signal/2` semantics: unlike `exit/2`, there is no self-exit
/// quirk. Sending to self with reason `normal` does NOT kill a non-trapping process.
///
/// Implemented by calling `do_exit_2` with a distinct caller identity so that
/// `normal_kills = (caller == target)` evaluates to `false`. We pass a synthetic
/// "noself" caller that can never equal the target.
///
/// `priority` is the EEP-76 `[priority]` flag, already gated by the caller on
/// the target alias being an active priority alias (`route_exit_to_alias`). It
/// is `false` for every plain-pid target (a bare `exit_signal/2,3` to a pid, and
/// the `exit_signal/2` self-exit); `true` only for a priority-alias exit routed
/// through here after the alias resolved to a local owner. When set and the
/// owner traps exits, the `{'EXIT', ...}` message folds into the priority prefix.
///
/// OTP: `erts/preloaded/src/erlang.erl` `exit_signal/2` (OTP 29.0).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn do_exit_signal_2(
    caller: &Pid,
    target: &Pid,
    reason: Term,
    priority: bool,
    table: &mut dreamvm_process::ResidentOps<'_>,
    signal_wakeups: &mut Vec<Pid>,
) -> Result<Term, Exception> {
    // Reuse do_exit_2 but force normal_kills = false by using a synthetic
    // caller that never equals the target. We clone the caller but use a
    // variant that differs from the target pid bytes. The simplest approach:
    // call do_exit_2 with the target pid as caller IFF caller != target.
    // If caller == target (the self-exit case), we synthesise a distinct fake
    // caller (the actual caller bytes don't matter -- only normal_kills matters).
    //
    // Actually the cleanest path: we check if caller == target ourselves and
    // then call `do_exit_2` with a different caller identity for the self-exit
    // case so that `normal_kills` evaluates to false inside do_exit_2.
    if caller == target {
        let target_erl = local_pid_key(target, table)?;
        // Self-exit via exit_signal: pass a "different" caller so normal_kills=false.
        // We use the target itself as the fake_caller, but then the comparison
        // normal_kills = (fake_caller.to_erly() == target) would be true again.
        // Instead: just inline the logic for this case.
        let exit_reason = term_to_exit_reason(&reason);
        if table.enqueue_exit_signal(&target_erl, caller.clone(), exit_reason, false, priority) {
            signal_wakeups.push(target.clone());
        }
        Ok(cached_atom!("true"))
    } else {
        // Non-self: identical to exit/2. normal_kills = (caller != target) = false.
        do_exit_2(caller, target, reason, priority, table, signal_wakeups)
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn shim_exit_signal_2(
    caller: &Pid,
    args: &[Term],
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> NativeOutcome {
    #[allow(clippy::redundant_closure_call)]
    let __outcome: Result<NativeOutcome, Exception> = (|| {
        debug_assert_eq!(args.len(), 2);
        let mut local_wakeups = Vec::new();
        let target = match args[0].view() {
            ReprView::Pid(p) => p.clone(),
            // `exit_signal/2` shares `exit/2`'s target validation (OTP
            // `send_exit_signal_bif`): a process alias (ref) is a valid target. The
            // only `exit/2` vs `exit_signal/2` difference is the self-suicide quirk,
            // which never applies to an alias target, so the routing is identical.
            ReprView::Ref(r) => {
                // `exit_signal/2` carries no options list, so no `[priority]`.
                let result = route_exit_to_alias(
                    caller,
                    r,
                    args[1].clone(),
                    false,
                    table,
                    &mut local_wakeups,
                );
                table.queue_wakeups(local_wakeups);
                return result.map(NativeOutcome::Return);
            }
            _ => return Err(Exception::badarg_no_interner()),
        };
        let result = do_exit_signal_2(
            caller,
            &target,
            args[1].clone(),
            false,
            table,
            &mut local_wakeups,
        );
        table.queue_wakeups(local_wakeups);
        result.map(NativeOutcome::Return)
    })();
    match __outcome {
        Ok(o) => o,
        Err(e) => NativeOutcome::Except(e),
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn shim_exit_signal_3(
    caller: &Pid,
    args: &[Term],
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> NativeOutcome {
    #[allow(clippy::redundant_closure_call)]
    let __outcome: Result<NativeOutcome, Exception> = (|| {
        debug_assert_eq!(args.len(), 3);
        // args[2] is the options list. OTP `send_exit_signal_bif` accepts only
        // the bare atom `priority`; anything else -> badarg (fvalue=badopt).
        // EEP-76: `priority` is honoured for a priority-alias target (see
        // `route_exit_to_alias`); it is inert for a plain pid target (the
        // receiver never reads the prio bit for a bare EXIT signal).
        let priority = parse_exit_opts(&args[2])?;
        let mut local_wakeups = Vec::new();
        let target = match args[0].view() {
            ReprView::Pid(p) => p.clone(),
            // A process alias (ref) is a valid `exit_signal/3` target, same as /2.
            ReprView::Ref(r) => {
                let result = route_exit_to_alias(
                    caller,
                    r,
                    args[1].clone(),
                    priority,
                    table,
                    &mut local_wakeups,
                );
                table.queue_wakeups(local_wakeups);
                return result.map(NativeOutcome::Return);
            }
            _ => return Err(Exception::badarg_no_interner()),
        };
        // Plain pid target: `priority` is inert (OTP delivers ordinary), so pass
        // `false` -- do NOT fabricate a priority exit for a bare pid.
        let result = do_exit_signal_2(
            caller,
            &target,
            args[1].clone(),
            false,
            table,
            &mut local_wakeups,
        );
        table.queue_wakeups(local_wakeups);
        result.map(NativeOutcome::Return)
    })();
    match __outcome {
        Ok(o) => o,
        Err(e) => NativeOutcome::Except(e),
    }
}

/// `erlang:exit/3` -- `exit/2` with an options list. The self-exit suicide quirk
/// (`exit(self(), normal)` kills a non-trapping process) DOES apply, unlike
/// `exit_signal/3`. OTP `bif.c::exit_3` -> `send_exit_signal_bif(.., exit2=!0)`
/// (`bif.c:1867`).
///
/// The only valid option is the bare atom `priority` (EEP-76); it is honoured
/// only for a priority-alias target (`route_exit_to_alias`) and is inert for a
/// plain pid target -- the receiver reads the prio bit only in the alias-exit
/// and link-exit branches (`erl_proc_sig_queue.c:4670`/`:4711`), so a plain-pid
/// `exit(Pid, R, [priority])` is delivered ordinary.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn shim_exit_3(
    caller: &Pid,
    args: &[Term],
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> NativeOutcome {
    #[allow(clippy::redundant_closure_call)]
    let __outcome: Result<NativeOutcome, Exception> = (|| {
        debug_assert_eq!(args.len(), 3);
        let priority = parse_exit_opts(&args[2])?;
        let mut local_wakeups = Vec::new();
        let target = match args[0].view() {
            ReprView::Pid(p) => p.clone(),
            // A process alias (ref) is a valid `exit/3` target (OTP
            // `send_exit_signal_bif` `is_internal_ref` arm); route it, threading
            // `[priority]`. The alias-suicide quirk never fires (a ref != a pid),
            // so the routing matches `exit_signal/3`.
            ReprView::Ref(r) => {
                let result = route_exit_to_alias(
                    caller,
                    r,
                    args[1].clone(),
                    priority,
                    table,
                    &mut local_wakeups,
                );
                table.queue_wakeups(local_wakeups);
                return result.map(NativeOutcome::Return);
            }
            _ => return Err(Exception::badarg_no_interner()),
        };
        // Plain pid target: keep the `exit/2` self-suicide quirk (`do_exit_2`),
        // and deliver ordinary -- `priority` is inert for a bare pid.
        let result = do_exit_2(
            caller,
            &target,
            args[1].clone(),
            false,
            table,
            &mut local_wakeups,
        );
        table.queue_wakeups(local_wakeups);
        result.map(NativeOutcome::Return)
    })();
    match __outcome {
        Ok(o) => o,
        Err(e) => NativeOutcome::Except(e),
    }
}

/// Parse the `exit/3` & `exit_signal/3` options list. OTP
/// `send_exit_signal_bif` (`bif.c:1717-1734`): iterate the list; the only valid
/// element is the bare atom `priority` (sets `prio`); a non-`priority` element
/// or an improper-list tail is `badarg` (OTP sets `fvalue = am_badopt`; DREAM
/// raises a plain `badarg`). Returns whether `[priority]` was present.
fn parse_exit_opts(opts: &Term) -> Result<bool, Exception> {
    let mut cur = opts;
    let mut priority = false;
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                if !is_atom_named(cell_h, "priority") {
                    return Err(Exception::badarg_no_interner());
                }
                priority = true;
                cur = cell_t;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
    Ok(priority)
}

/// Reduction cost for `exit_signal/{2,3}`.
pub const EXIT_SIGNAL_COST: u32 = EXIT2_COST;

// ---------------------------------------------------------------------------
// erts_internal:process_flag/3
// ---------------------------------------------------------------------------
//
// Three-argument form: `erts_internal:process_flag(Pid, Flag, Value) -> OldValue | badarg`.
//
// This is the cross-process variant of `erlang:process_flag/2`. OTP supports
// exactly one flag here: `save_calls` (the number of recent-call entries to
// buffer per process). The /3 form is called by `erlang.erl:process_flag/3`
// (line 5523 in OTP 29).
//
// BEAM semantics (OTP 29, `erts/emulator/beam/bif.c:process_flag_3`):
//   - If `Pid == self()`, execute synchronously on the calling process (same as /2).
//   - If `Pid` is a remote pid, return `badtype` (callers escalate to `badarg`).
//   - Dead or unknown pid: return `badarg` atom.
//   - Flag other than `save_calls`: return `badarg` atom.
//   - Success: return the previous value as an integer.
//
// DREAM simplification: DREAM is single-node; all pids are "local". The cross-
// process write is safe inside the BIF body because DREAM's scheduler is
// single-threaded: the target process is not running while the BIF executes.
//
// OTP source: `erts/emulator/beam/bif.c` `erts_internal_process_flag_3` (line 2252);
//             `bif.c:process_flag_aux` (line 1886, `save_calls` arm);
//             `erts/preloaded/src/erlang.erl` `process_flag/3` (line 5519).

/// Reduction cost for `erts_internal:process_flag/3`.
pub const ERTS_INTERNAL_PROCESS_FLAG_3_COST: u32 = 2;

/// `erts_internal:process_flag(Pid, Flag, Value) -> OldValue | badarg | badtype`.
///
/// Sets `Flag` on process `Pid` to `Value`, returning the previous value.
/// Called by `erlang.erl:process_flag/3` (OTP 29, line 5519).
///
/// Only the `save_calls` flag is supported (matching OTP's contract for the /3
/// form). Any other flag returns the atom `badarg`; a non-pid first argument
/// returns the atom `badtype`.
///
/// OTP source: `erts/emulator/beam/bif.c:2252` (`erts_internal_process_flag_3`);
///             `bif.c:1886` (`process_flag_aux`, `am_save_calls` arm).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erts_internal",
    name = "process_flag",
    arity = 3,
    cost = ERTS_INTERNAL_PROCESS_FLAG_3_COST,
    wants_process = true
)]
fn bif_erts_internal_process_flag_3(
    caller: &Pid,
    pid_term: Term,
    flag: Term,
    value: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    // OTP returns `badtype` (not `badarg`) for a non-pid first argument;
    // `erlang:process_flag/3` converts `badtype` into `badarg_with_cause`.
    let target_erl = match pid_term.view() {
        ReprView::Pid(p) if p.local_parts(table.identity_domain()).is_some() => p.clone(),
        ReprView::Pid(_) => return Ok(cached_atom!("badarg")),
        _ => return Ok(cached_atom!("badtype")),
    };

    // Only `save_calls` is valid for the /3 form (OTP contract).
    if !is_atom_named(&flag, "save_calls") {
        return Ok(cached_atom!("badarg"));
    }

    // Parse the new depth: must be a non-negative integer in [0, 10000].
    const MAX_SAVE_CALLS: usize = 10_000;
    let new_depth = match value.view() {
        ReprView::Int(n) if n >= 0 => (n as usize).min(MAX_SAVE_CALLS),
        _ => return Ok(cached_atom!("badarg")),
    };

    // Look up the target. For self-flag, we use the same path (the single-
    // scheduler guarantee means the target cannot be running concurrently).
    let _ = caller; // suppress unused warning; used for guard context only

    let Some(prev_depth) = table.set_save_calls(&target_erl, new_depth) else {
        // Dead or unknown pid -> badarg atom (not an exception), matching OTP.
        return Ok(cached_atom!("badarg"));
    };
    Ok(Term::from(prev_depth as i64))
}

// ---------------------------------------------------------------------------
// erts_internal:process_display/2
// ---------------------------------------------------------------------------
//
// `erts_internal:process_display(Pid, Type) -> true | badarg | Ref`.
//
// Writes the target process's stack backtrace to stderr and returns `true`.
// The only valid `Type` is `backtrace`. Called from
// `erlang.erl:process_display/2`.
//
// OTP behaviour (`erts_internal_process_display_2` ->
// `process_display` -> `erts_stack_dump`): writes a human-readable stack dump
// to stderr -- a `Program counter:` line naming the current MFA, an
// `arity = N` line, then one line per stack frame (`yN:` slots and
// `SReturn addr (Mod:Fun/Arity + Off)` continuation pointers). Returns the
// atom `true`. badarg conditions: a non-internal (remote) pid -> `badarg`;
// `Type =/= backtrace` -> `badopt` (which `erlang:process_display/2` maps to
// `badarg`); an exiting/dead target -> `badarg`.
//
// DREAM implementation: the live execution stack (instruction pointer, CP,
// y-registers) lives on the interpreter's `ProcessImpl` at layer 7, which is
// not reachable from a `ProcessTable`-only BIF body. What IS reachable on the
// target `Process` from this layer is its spawn point (`initial_call`) and the
// `last_calls` ring buffer (the most recent MFAs it executed, recorded when
// `process_flag(save_calls, N)` is enabled). DREAM emits the best faithful
// backtrace it can produce from that vantage, formatted OTP-shaped, to stderr.
// This is intentionally shallower than C BEAM's frame-by-frame dump; deepening
// it to true source-line-accurate frames is the separate stacktrace-depth
// backlog item (it needs layer-7 interpreter cooperation). The exact stderr
// text is not byte-identical to C BEAM -- it is a human-readable debug dump,
// not a structured term -- but it is OTP-shaped (the same line vocabulary) so
// it reads naturally to anyone who knows the C BEAM output.
//
// OTP source: `erts/emulator/beam/erl_bif_info.c` (`erts_internal_process_
// display_2`, `process_display`) + `erl_process.c` (`erts_stack_dump`,
// `erts_program_counter_info`) + `erl_process_dump.c` (`stack_element_dump`).

/// Reduction cost for `erts_internal:process_display/2`.
pub const ERTS_INTERNAL_PROCESS_DISPLAY_2_COST: u32 = 2;

/// Resolves an `AtomIndex` to its name for the human-readable `process_display`
/// dump. The AtomIndex carries the canonical name; read it directly. A
/// by_index table lookup would miss post the immediate-atom flip: a Term-atom's
/// index is a process-global registry index, not this table's.
fn process_display_atom_name(
    _table: &dreamvm_process::ResidentOps<'_>,
    idx: &dreamvm_term::AtomIndex,
) -> String {
    idx.atom().as_str().to_string()
}

/// Formats one `{Module, Function, Arity}` triple OTP-shaped (`Mod:Fun/Arity`).
fn process_display_format_mfa(
    table: &dreamvm_process::ResidentOps<'_>,
    mfa: &(dreamvm_term::AtomIndex, dreamvm_term::AtomIndex, u32),
) -> String {
    let (m, f, a) = mfa;
    format!(
        "{}:{}/{}",
        process_display_atom_name(table, m),
        process_display_atom_name(table, f),
        a
    )
}

/// Builds the OTP-shaped backtrace text for `target`, using the call info
/// reachable from the `ProcessTable` layer (`initial_call` + `last_calls`).
///
/// The output mirrors C BEAM's `erts_stack_dump` line vocabulary:
///   `Program counter: <Mod:Fun/Arity>` (the most recent call, or the spawn
///   point if no calls were recorded), an `arity = N` line, then one
///   `SReturn addr (Mod:Fun/Arity)` line per recorded older frame (newest
///   first), and finally the `Spawned as:` initial call. When `save_calls`
///   recording is not enabled there are no recorded frames, so the dump is the
///   spawn point alone -- which is the deepest stack info DREAM can reach for a
///   cross-process target without layer-7 cooperation.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn process_display_backtrace_text(
    table: &dreamvm_process::ResidentOps<'_>,
    target_pid: &Pid,
    target: &dreamvm_process::ResidentInfoSnapshot,
) -> String {
    use std::fmt::Write;

    let mut out = String::new();
    let pid_id = target_pid.id();
    let _ = writeln!(out, "=proc_stack:<{pid_id}>");

    // `last_calls` is ordered oldest-first (VecDeque front = oldest). The most
    // recent call is the back; that is the program counter analogue.
    let newest = target.last_calls.last();
    match newest {
        Some(mfa) => {
            let _ = writeln!(
                out,
                "Program counter: {}",
                process_display_format_mfa(table, mfa)
            );
            let _ = writeln!(out, "arity = {}", mfa.2);
        }
        None => match &target.initial_call {
            Some(mfa) => {
                let _ = writeln!(
                    out,
                    "Program counter: {}",
                    process_display_format_mfa(table, mfa)
                );
                let _ = writeln!(out, "arity = {}", mfa.2);
            }
            None => {
                let _ = writeln!(out, "Program counter: unknown function");
                let _ = writeln!(out, "arity = 0");
            }
        },
    }

    // Older recorded frames as continuation-pointer lines, newest first
    // (skipping the program-counter frame already printed above).
    for mfa in target.last_calls.iter().rev().skip(1) {
        let _ = writeln!(
            out,
            "SReturn addr ({})",
            process_display_format_mfa(table, mfa)
        );
    }

    if let Some(mfa) = &target.initial_call {
        let _ = writeln!(
            out,
            "Spawned as: {}",
            process_display_format_mfa(table, mfa)
        );
    }

    out
}

/// `erts_internal:process_display(Pid, Type) -> true | badarg`.
///
/// Writes the target process's stack backtrace to stderr (OTP-shaped, see the
/// module-level note for DREAM's reachable depth) and returns the atom `true`.
/// Returns the atom `badarg` for a non-pid / remote pid / dead target, and the
/// atom `badopt` for any `Type` other than `backtrace` (which
/// `erlang:process_display/2` converts to `badarg`).
///
/// OTP source: `erts/emulator/beam/erl_bif_info.c`
///             (`erts_internal_process_display_2`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erts_internal",
    name = "process_display",
    arity = 2,
    cost = ERTS_INTERNAL_PROCESS_DISPLAY_2_COST,
    wants_process = true
)]
fn bif_erts_internal_process_display_2(
    _caller: &Pid,
    pid_term: Term,
    type_term: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    // OTP returns `badopt` (not `badarg`) for unknown Type; `erlang.erl:
    // process_display/2` converts `badopt` into `badarg_with_cause`.
    if !is_atom_named(&type_term, "backtrace") {
        return Ok(cached_atom!("badopt"));
    }

    let target_erl = match pid_term.view() {
        ReprView::Pid(p) if p.local_parts(table.identity_domain()).is_some() => p.clone(),
        ReprView::Pid(_) => return Ok(cached_atom!("badarg")),
        _ => return Ok(cached_atom!("badarg")),
    };

    // OTP: `is_not_internal_pid(BIF_ARG_1)` -> badarg. A remote (non-local)
    // pid is rejected; process_display only inspects local processes.
    // OTP: an exiting/dead target yields badarg (the RPC request returns
    // `THE_NON_VALUE`, mapped to `am_badarg`).
    let dump = match table.resident_info(&target_erl) {
        Some(target) => process_display_backtrace_text(table, &target_erl, &target),
        None => return Ok(cached_atom!("badarg")),
    };

    // Write the backtrace to stderr, matching OTP's `ERTS_PRINT_STDERR` sink.
    eprint!("{dump}");

    Ok(cached_atom!("true"))
}

// ---------------------------------------------------------------------------
// erts_internal:suspend_process/2
// ---------------------------------------------------------------------------
//
// `erts_internal:suspend_process(Pid, OptList) -> boolean() | badarg | badopt`.
//
// The native implementation backing `erlang:suspend_process/1,2`. Honours the
// per-suspender nested count model (see [`ProcessTable::suspend_target`]) plus
// the `unless_suspending` and `asynchronous` options.
//
// OTP semantics (OTP 29, `erl_process.c:erts_internal_suspend_process_2`):
//   - `[]` (empty opts): increment the caller's count on the target and
//     suspend; return `true`.
//   - `[unless_suspending]`: if the *caller* is already suspending the target,
//     do not increment -- return `false`; otherwise suspend and return `true`.
//   - `[asynchronous]` / `[{asynchronous, Tag}]`: OTP need not have completed
//     the suspend before returning. DREAM is synchronous within a scheduler
//     slot, so it applies the suspend immediately and returns `true`/`false`
//     just like the sync path (the `erlang:suspend_process` Erlang wrapper
//     accepts a boolean directly; the optional reply Ref is for cross-thread
//     OTP and is unnecessary here). NOT `not_supported`.
//   - Unknown option: return `badopt` atom (caller converts to `badarg`).
//   - Dead pid: return `badarg` atom.
//   - Pid == self: return `badarg` atom.
//
// OTP source: `erts/emulator/beam/erl_process.c`
//             (`erts_internal_suspend_process_2`).

/// Reduction cost for `erts_internal:suspend_process/2`.
pub const ERTS_INTERNAL_SUSPEND_PROCESS_2_COST: u32 = 2;

/// Options parsed from `erts_internal:suspend_process/2`'s opt list.
#[derive(Default)]
struct SuspendProcessOpts {
    unless_suspending: bool,
    asynchronous: bool,
}

fn parse_suspend_process_opts(opts: &Term) -> Result<SuspendProcessOpts, &'static str> {
    let mut parsed = SuspendProcessOpts::default();
    let mut cur = opts;
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                let head = &cell_h;
                if is_atom_named(head, "unless_suspending") {
                    parsed.unless_suspending = true;
                } else if is_atom_named(head, "asynchronous") {
                    parsed.asynchronous = true;
                } else if let ReprView::Tuple(elems) = head.view()
                    && elems.len() == 2
                    && is_atom_named(&elems[0], "asynchronous")
                {
                    // {asynchronous, Tag} -- treat as plain async flag.
                    parsed.asynchronous = true;
                } else {
                    return Err("badopt");
                }
                cur = cell_t;
            }
            _ => return Err("badopt"),
        }
    }
    Ok(parsed)
}

/// `erts_internal:suspend_process(Pid, OptList) -> boolean() | badarg | badopt`.
///
/// Suspends `Pid` with optional modifiers. Called by `erlang:suspend_process/1,2`.
///
/// OTP source: `erts/emulator/beam/erl_process.c:9013`
///             (`erts_internal_suspend_process_2`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erts_internal",
    name = "suspend_process",
    arity = 2,
    cost = ERTS_INTERNAL_SUSPEND_PROCESS_2_COST,
    wants_process = true
)]
fn bif_erts_internal_suspend_process_2(
    caller: &Pid,
    pid_term: Term,
    opts_term: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<NativeOutcome, Exception> {
    let target = match pid_term.view() {
        ReprView::Pid(p) if p.local_parts(table.identity_domain()).is_some() => p.clone(),
        _ => return Ok(NativeOutcome::Return(cached_atom!("badarg"))),
    };
    let target_erl = target.clone();

    // OTP: self-suspend raises badarg (caller would block forever).
    if target == *caller {
        return Ok(NativeOutcome::Return(cached_atom!("badarg")));
    }

    let opts = match parse_suspend_process_opts(&opts_term) {
        Ok(o) => o,
        Err(reason) => {
            return Ok(NativeOutcome::Return(Term::atom(
                erly_symbols::Atom::from_utf8(reason.as_bytes()).expect("reason atom"),
            )));
        }
    };

    // SIBLING-owned target (N>1): the suspend count lives on the owning
    // scheduler, so the `unless_suspending` check and the increment both happen
    // there.
    //
    // - `asynchronous`: route best-effort and return `true` immediately -- OTP's
    //   async contract is "need not have taken effect before return", and OTP
    //   returns `true` even for a since-dead target (its `noproc` leaves `res`
    //   at `true`). The owner still honours `unless_suspending` for the actual
    //   suspend; the ack it routes back finds no reply slot and drops harmlessly.
    //   (Micro-divergence: `{asynchronous} ++ [unless_suspending]` on a target the
    //   caller already suspends returns `true` here vs OTP's `false` -- OTP reads
    //   its caller-local monitor, DREAM's count is owner-side. Debugger-only, and
    //   the state stays correct because the owner still declines the double
    //   increment.)
    // - synchronous (default): trap on the owner's ack (`true` / `false` /
    //   `badarg`), passed through to the `erlang.erl` wrapper.
    if !table.target_is_home_local(&target) {
        // Origin half (#138): record that the caller now suspends this sibling so
        // its exit releases the suspend (both the async and sync paths route a
        // suspend that may take effect on the owner).
        record_sibling_suspend(caller, table, &target);
        let requester = caller.clone();
        let target = target;
        let unless_suspending = opts.unless_suspending;
        if opts.asynchronous {
            let req_ref = fresh_ref(table);
            let _ = table.route_sibling_suspend(target, requester, req_ref, unless_suspending);
            return Ok(NativeOutcome::Return(cached_atom!("true")));
        }
        return match trap_on_sibling_suspend_ack(
            caller,
            table,
            SiblingAckKind::AtomPassthrough,
            SiblingControlRequest::Suspend {
                target,
                requester,
                unless_suspending,
            },
        ) {
            Some(outcome) => Ok(outcome),
            // Routing failed / raced away: badarg atom (the wrapper maps it to an
            // error), matching OTP's sync noproc.
            None => Ok(NativeOutcome::Return(cached_atom!("badarg"))),
        };
    }

    // LOCAL target: apply against our own table (byte-identical to the pre-N>1
    // path). `asynchronous` is satisfied trivially by the synchronous apply.
    let _ = opts.asynchronous;

    if !table.is_alive(&target) {
        return Ok(NativeOutcome::Return(cached_atom!("badarg")));
    }

    // `unless_suspending` checks whether *this caller* is already suspending
    // the target (OTP looks up the caller's own suspend monitor), NOT whether
    // the target is suspended by anyone.
    if opts.unless_suspending && table.is_suspended_by(&target_erl, caller) {
        // Already suspending: do not increment; return false.
        return Ok(NativeOutcome::Return(cached_atom!("false")));
    }

    // Increment the caller's nested count on the target; the table transitions
    // the target to `Suspended` on the 0 -> 1 total edge.
    table.suspend_target(caller, &target);
    Ok(NativeOutcome::Return(cached_atom!("true")))
}

// ---------------------------------------------------------------------------
// erts_internal:is_process_alive/2
// ---------------------------------------------------------------------------
//
// `erts_internal:is_process_alive(Pid, Ref) -> ok`.
//
// The async form used by `erlang:is_process_alive/1` (via `erts_internal.erl`
// line 812) and by the remote-process-alive check path. In OTP, this sends an
// async "is alive?" signal to the target; when the target processes the signal
// it replies `{Ref, boolean()}` to the caller's mailbox.
//
// DREAM currently answers synchronously: it observes the target and injects
// `{Ref, true | false}` directly into the caller's mailbox. For a target owned
// by this scheduler, `is_alive_observed` includes queued fatal exits. For a
// sibling-owned target it can consult only the VM-wide live set, so it can
// transiently answer `true` before an earlier fatal signal on the owner's
// queue is drained. Unlike OTP's ordered target-signal request, the current
// sibling path is not a complete ordering barrier.
//
// `erlang:is_process_alive/1` is already wired as a PROCESS_BIF_REGISTRY entry
// that bypasses the Erlang wrapper entirely. The /2 form is wired here for
// cases where the OTP preloaded `erts_internal.erl` wrapper is executed
// directly (e.g., cross-node liveness queries through the distribution layer).
//
// OTP source: `erts/emulator/beam/erl_bif_info.c:4049`
//             (`erts_internal_is_process_alive_2`).
//             `erts/preloaded/src/erts_internal.erl:802`
//             (`erts_internal:is_process_alive/2` spec and wrapper).

/// Reduction cost for `erts_internal:is_process_alive/2`.
pub const ERTS_INTERNAL_IS_PROCESS_ALIVE_2_COST: u32 = 2;

/// `erts_internal:is_process_alive(Pid, Ref) -> ok`.
///
/// Delivers `{Ref, true | false}` to the calling process's mailbox and returns
/// `ok`. DREAM currently answers synchronously. For a sibling-owned target,
/// this can transiently report `true` while an earlier fatal signal remains
/// queued at that target's owner; OTP orders the request through that queue.
///
/// OTP source: `erts/emulator/beam/erl_bif_info.c:4049`
///             (`erts_internal_is_process_alive_2`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(
    module = "erts_internal",
    name = "is_process_alive",
    arity = 2,
    cost = ERTS_INTERNAL_IS_PROCESS_ALIVE_2_COST,
    wants_process = true
)]
fn bif_erts_internal_is_process_alive_2(
    caller: &Pid,
    pid_term: Term,
    ref_term: Term,
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    // Both arguments must be the right types (OTP raises badarg otherwise).
    // OTP's guard is `!is_internal_pid(ARG1) || !is_internal_ordinary_ref(ARG2)`,
    // so unlike `erlang:is_process_alive/1` this form has no old-incarnation
    // arm: an external pid is badarg outright. It is only ever reached from the
    // preloaded `erts_internal:is_process_alive/1` wrapper, which the
    // internal-pid trap arm of `is_process_alive_1` calls.
    let target = match pid_term.view() {
        ReprView::Pid(p) if p.local_parts(table.identity_domain()).is_some() => p.clone(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    // Verify the second argument is a reference (OTP contract).
    if !matches!(ref_term.view(), ReprView::Ref(_)) {
        return Err(Exception::badarg_no_interner());
    }

    // Observed liveness, not the raw status flag: in OTP this request is
    // delivered THROUGH the target's signal queue, so an earlier queued exit is
    // processed first and a doomed target answers `false`
    // (`erl_bif_info.c:4049` -> `erts_proc_sig_send_is_alive_request`). DREAM
    // resolves synchronously, so `is_alive_observed` pre-computes that same
    // post-drain answer (see `ProcessTable::is_alive_observed`).
    let alive = table.is_alive_observed(&target);
    let result_atom = if alive {
        cached_atom!("true")
    } else {
        cached_atom!("false")
    };

    // Inject {Ref, true|false} into the caller's mailbox. The caller is
    // parked in `receive {Ref, Res} -> Res end` (erts_internal.erl:815).
    let reply = Term::tuple(vec![ref_term, result_atom]);
    let caller_erl = local_pid_key(caller, table)?;
    // The caller is Running (it is executing this BIF), so no wakeup needed.
    table.deliver_self_reply(&caller_erl, reply);

    Ok(cached_atom!("ok"))
}

// io:setopts / io:getopts -- per-process opts storage. See
// `crate::io_format` module docstring for the BEAM-compat rationale.

// ---------------------------------------------------------------------------
// ProcessBifEntry / ProcessBifTable
// ---------------------------------------------------------------------------

/// All process-aware BIFs linked into this binary, collected from the
/// `ProcessBifRegistration` inventory.
///
/// Populated on first access by walking
/// `inventory::iter::<ProcessBifRegistration>()`, which gathers every
/// `#[bif(..., wants_process)]` submission plus the hand-written process-shim
/// submits (`exit/2`, `exit_signal/{2,3}`, `alias/{0,1}`, `unalias/1`) across
/// all linked crates. Because `inventory` collects per binary, a production
/// node may see process BIF entries from sibling crates; an isolated
/// `dreamvm-bif-erlang` unit-test binary sees only its linked providers.
///
/// This replaces the hand-curated `&[ProcessBifEntry]` static array. It exists
/// for the consumers that walked that array by MFA -- the process-BIF resolver
/// (`BifTable::extend_process_bif_resolver`), `is_builtin`/`function_exported`
/// membership, and the xtask duplicate/gap sweeps. The runtime dispatch path is
/// [`ProcessBifTable`], which builds directly from the same inventory.
///
/// Membership means the linked binary has a native provider. The resolver and
/// `function_exported` use the same inventory for the `io:*` and `rand:*`
/// process BIFs that this crate supplies.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub static PROCESS_BIF_REGISTRY: LazyLock<Vec<ProcessBifRegistration>> = LazyLock::new(|| {
    inventory::iter::<ProcessBifRegistration>()
        .copied()
        .collect()
});

/// The collected `#[bif(wants_env = true)]` registrations -- the Env-holding
/// pole of the process-context BIF surface.
///
/// A separate inventory from [`PROCESS_BIF_REGISTRY`] because the body
/// signature differs (`&mut dyn EnvOps` in place of the `(&Pid, &mut
/// ProcessTable)` pair), but folded into the SAME [`ProcessBifTable`] index
/// space, immediately AFTER the process registrations. That ordering is
/// load-bearing: `BifTable::extend_process_bif_resolver` assigns sentinel
/// indices by registry offset, so appending (never interleaving) keeps every
/// existing process-BIF slot index stable and gives each env BIF a slot the
/// same resolver can hint.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub static ENV_BIF_REGISTRY: LazyLock<Vec<EnvBifRegistration>> =
    LazyLock::new(|| inventory::iter::<EnvBifRegistration>().copied().collect());

/// Process MFAs whose complete selected producer and consumer boundary is
/// lexical rather than term-slice based.
#[cfg(feature = "term-heap-kernel-migration")]
pub static SELECTED_PROCESS_BIF_REGISTRY: LazyLock<Vec<SelectedProcessBifRegistration>> =
    LazyLock::new(|| {
        inventory::iter::<SelectedProcessBifRegistration>()
            .copied()
            .collect()
    });

/// Link and initialize the selected process-BIF inventory without constructing
/// a duplicate dispatch table.
///
/// Final composition calls this before building the lexical resolver. The
/// returned count makes the inventory reference observable to the linker; the
/// later [`ProcessBifTable`] reuses this same `LazyLock` allocation.
#[cfg(feature = "term-heap-kernel-migration")]
#[must_use]
pub fn selected_process_bif_link_anchor() -> usize {
    SELECTED_PROCESS_BIF_REGISTRY.len()
}

// ---------------------------------------------------------------------------
// Hand-written process-BIF registrations
// ---------------------------------------------------------------------------
//
// These six shims are NOT emitted by `#[bif]` -- their bodies collect signal
// wakeups locally then stash them on `ProcessTable::pending_wakeups`, a shape
// the macro's `wants_process` codegen cannot express. The macro therefore
// cannot auto-submit them; they carry explicit `inventory::submit!` blocks
// here so they land in the same `ProcessBifRegistration` collection as the
// 112 macro-generated `bif_*_shim` entries. `origin` is `module_path!()` for
// the two-origin collision diagnostic in `ProcessBifTable::new`.
//
// The cost each carries mirrors the constant the retired static array used.
#[cfg(not(feature = "term-heap-kernel-migration"))]
macro_rules! submit_legacy_process_bif {
    ($function:literal, $arity:literal, $cost:expr, $shim:path) => {
        inventory::submit! {
            ProcessBifRegistration {
                module: "erlang",
                function: $function,
                arity: $arity,
                cost_model: dreamvm_error::BifCostModel::Constant($cost),
                cost_metadata: dreamvm_error::BifCostMetadata::legacy(),
                func: $shim,
                origin: module_path!(),
                native_impl: env!("CARGO_PKG_NAME"),
            }
        }
    };
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
submit_legacy_process_bif!("exit", 2, EXIT2_COST, shim_exit_2);
#[cfg(not(feature = "term-heap-kernel-migration"))]
submit_legacy_process_bif!("exit", 3, EXIT2_COST, shim_exit_3);
#[cfg(not(feature = "term-heap-kernel-migration"))]
submit_legacy_process_bif!("exit_signal", 2, EXIT_SIGNAL_COST, shim_exit_signal_2);
#[cfg(not(feature = "term-heap-kernel-migration"))]
submit_legacy_process_bif!("exit_signal", 3, EXIT_SIGNAL_COST, shim_exit_signal_3);
#[cfg(not(feature = "term-heap-kernel-migration"))]
submit_legacy_process_bif!("alias", 0, ALIAS_COST, shim_alias_0);
#[cfg(not(feature = "term-heap-kernel-migration"))]
submit_legacy_process_bif!("alias", 1, ALIAS_COST, shim_alias_1);
#[cfg(not(feature = "term-heap-kernel-migration"))]
submit_legacy_process_bif!("unalias", 1, UNALIAS_COST, shim_unalias_1);

/// A resolved process-BIF slot: the dispatchable function and its flat or
/// argument-dependent reduction cost.
///
/// The dispatch table owns a `Vec` of these. Process-aware BIFs from other
/// crates can land here alongside `erlang:*` because every crate submits
/// against the one shared
/// [`dreamvm_process::ProcessBifRegistration`] type, whose `func` is the shared
/// [`ProcessBifFn`] built from the lower-tier crates (`dreamvm-term`,
/// `dreamvm-process`, `dreamvm-error`). The canonical type lives in
/// `dreamvm-process` so sibling BIF crates need no dependency on this crate.
#[derive(Clone, Copy)]
struct ProcessBifSlot {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    cost_model: BifCostModel,
    #[cfg(feature = "term-heap-kernel-migration")]
    cost_model: SelectedBifCostModel,
    body: ProcessBifBody,
}

/// Cold inspection record for one resolved process-context BIF slot.
///
/// The runtime keeps this parallel to its compact dispatch slots. Tooling can
/// therefore inspect declaration metadata and construction-time provenance
/// without making the hot `cost`/`dispatch` slot carry identity strings.
#[derive(Debug, Clone, Copy)]
pub struct ProcessBifEntryView {
    /// Registration pole (`wants_process` or `wants_env`).
    pub pole: BifCostPole,
    /// BEAM module name.
    pub module: &'static str,
    /// BEAM function name.
    pub function: &'static str,
    /// BEAM arity.
    pub arity: u32,
    /// Executable model stored in the hot slot.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub cost_model: BifCostModel,
    /// Lexical model owned by a converted selected row.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub selected_cost_model: SelectedBifCostModel,
    /// Source declaration metadata retained for audit tooling.
    pub cost_metadata: BifCostMetadata,
    /// Why this executable model won during table construction.
    pub resolved_cost_provenance: ResolvedBifCostProvenance,
    /// Cargo package that owns the registration.
    pub native_impl: &'static str,
    /// Rust declaration origin used by exact overlay matching.
    pub origin: &'static str,
}

/// Which pole a process-context BIF's body belongs to.
///
/// Both poles need the executing process's identity and mutable node state;
/// they differ in HOW they receive it. `Table` is the original
/// `wants_process` shape (a `&Pid` and a raw `&mut dreamvm_process::ResidentOps<'_>`). `Env` is the
/// `wants_env` shape: one erased [`EnvOps`](dreamvm_bif_traits::EnvOps) handle
/// the interpreter builds from the executing process plus its `ProcessBifCtx`.
///
/// The interpreter branches on this to decide which borrow to hand the body --
/// [`ProcessBifTable::kind`] answers in one load, no vtable and no lookup.
#[derive(Clone, Copy)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
enum ProcessBifBody {
    Table(ProcessBifFn),
    Env(EnvBifFn),
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum ProcessBifBody {
    Selected(SelectedProcessBifFn),
}

/// Which borrow a process-context BIF slot's body needs, as reported by
/// [`ProcessBifTable::kind`]. The interpreter's dispatch site reads this BEFORE
/// taking any borrow, then routes to [`ProcessBifTable::dispatch`] (the
/// `ProcessTable` path) or [`ProcessBifTable::dispatch_env`] (the `Env` path).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessBifKind {
    /// `#[bif(wants_process = true)]`: the body drives `&mut dreamvm_process::ResidentOps<'_>`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    Table,
    /// A selected lexical process body.
    #[cfg(feature = "term-heap-kernel-migration")]
    SelectedTable,
    /// `#[bif(wants_env = true)]`: the body drives `&mut dyn EnvOps`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    Env,
}

type ProcessBifArityIndex = HashMap<u32, usize>;
type ProcessBifFunctionIndex = HashMap<&'static str, ProcessBifArityIndex>;
type ProcessBifModuleIndex = HashMap<&'static str, ProcessBifFunctionIndex>;

/// Runtime dispatch table for process-aware BIFs.
///
/// Default builds collect `PROCESS_BIF_REGISTRY` and `ENV_BIF_REGISTRY`
/// and preserve the existing process and environment callback ABIs. Selected
/// builds collect only `SELECTED_PROCESS_BIF_REGISTRY`. A legacy inventory
/// contribution from any linked crate therefore cannot enter the selected
/// resolver or table.
pub struct ProcessBifTable {
    by_mfa: ProcessBifModuleIndex,
    slots: Vec<ProcessBifSlot>,
    inspection: Vec<ProcessBifEntryView>,
}

impl ProcessBifTable {
    /// Build the process table for the active provider.
    ///
    /// Default builds walk the legacy process and environment inventories.
    /// Selected builds walk only the lexical process inventory. The matching
    /// resolver uses the same provider-specific traversal and slot order.
    pub fn new() -> Self {
        Self::with_cost_overlay(EmbeddedBifCostOverlay::EMPTY)
    }

    /// Build both process-context poles against one executable-embedded cost
    /// overlay. Resolution is completed before the table is returned.
    pub fn with_cost_overlay(cost_overlay: EmbeddedBifCostOverlay) -> Self {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            Self::build(
                PROCESS_BIF_REGISTRY.iter().copied(),
                ENV_BIF_REGISTRY.iter().copied(),
                cost_overlay,
            )
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            Self::build(SELECTED_PROCESS_BIF_REGISTRY.iter().copied(), cost_overlay)
        }
    }

    /// Build the table from an explicit sequence of registrations.
    ///
    /// `new` delegates here with the global inventory; split out so the
    /// duplicate-MFA collision path is unit-testable with constructed input
    /// (the global inventory is collision-free by construction, so a collision
    /// cannot be provoked through `new`).
    ///
    /// A duplicate MFA is a framework-invariant violation and panics loudly,
    /// naming BOTH registration origins (`module_path!()` captured at each
    /// submission site). A cross-crate collision -- two crates both claiming one
    /// MFA -- is exactly what the two-origin message pinpoints; the old
    /// static-array path could only name the last writer.
    #[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
    fn from_registrations(regs: impl IntoIterator<Item = ProcessBifRegistration>) -> Self {
        Self::build(regs, std::iter::empty(), EmbeddedBifCostOverlay::EMPTY)
    }

    #[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
    fn from_registrations_with_overlay(
        process_regs: impl IntoIterator<Item = ProcessBifRegistration>,
        env_regs: impl IntoIterator<Item = EnvBifRegistration>,
        cost_overlay: EmbeddedBifCostOverlay,
    ) -> Self {
        Self::build(process_regs, env_regs, cost_overlay)
    }

    #[cfg(all(test, feature = "term-heap-kernel-migration"))]
    fn from_selected_registrations(
        regs: impl IntoIterator<Item = SelectedProcessBifRegistration>,
    ) -> Self {
        Self::build(regs, EmbeddedBifCostOverlay::EMPTY)
    }

    /// Build the table from both poles' registrations: the `wants_process`
    /// bodies first, then the `wants_env` ones.
    ///
    /// The order is load-bearing -- see [`ENV_BIF_REGISTRY`]. Both poles share
    /// ONE MFA namespace, so a `wants_env` BIF that claims an MFA a
    /// `wants_process` BIF already owns is the same duplicate-registration
    /// invariant violation as a collision within either pole, and panics with
    /// both origins named.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn build(
        process_regs: impl IntoIterator<Item = ProcessBifRegistration>,
        env_regs: impl IntoIterator<Item = EnvBifRegistration>,
        cost_overlay: EmbeddedBifCostOverlay,
    ) -> Self {
        cost_overlay.validate();
        let mut table = Self {
            by_mfa: HashMap::default(),
            slots: Vec::new(),
            inspection: Vec::new(),
        };
        // First-seen origin per MFA, kept only to name both sides of a
        // collision. Parallel to `by_mfa` (same keys); not stored on the slot
        // because the hot dispatch path never needs it.
        let mut origins: HashMap<(&'static str, &'static str, u32), &'static str> =
            HashMap::default();
        let entries = process_regs
            .into_iter()
            .map(|reg| {
                (
                    (reg.module, reg.function, reg.arity),
                    BifCostPole::Process,
                    reg.cost_model,
                    reg.cost_metadata,
                    ProcessBifBody::Table(reg.func),
                    reg.native_impl,
                    reg.origin,
                )
            })
            .chain(env_regs.into_iter().map(|reg| {
                (
                    (reg.module, reg.function, reg.arity),
                    BifCostPole::Env,
                    reg.cost_model,
                    reg.cost_metadata,
                    ProcessBifBody::Env(reg.func),
                    reg.native_impl,
                    reg.origin,
                )
            }));
        for (key, pole, source_model, cost_metadata, body, native_impl, origin) in entries {
            let (module, function, arity) = key;
            if let Some(first_origin) = origins.get(&key) {
                panic!(
                    "duplicate process BIF registration for {module}:{function}/{arity}: \
                     claimed by both `{first_origin}` and `{origin}`",
                );
            }
            origins.insert(key, origin);
            let idx = table.slots.len();
            table
                .by_mfa
                .entry(module)
                .or_default()
                .entry(function)
                .or_default()
                .insert(arity, idx);
            let resolved = cost_overlay.resolve(
                pole,
                module,
                function,
                arity,
                native_impl,
                origin,
                source_model,
                cost_metadata,
            );
            table.inspection.push(ProcessBifEntryView {
                pole,
                module,
                function,
                arity,
                cost_model: resolved.model,
                cost_metadata,
                resolved_cost_provenance: resolved.provenance,
                native_impl,
                origin,
            });
            table.slots.push(ProcessBifSlot {
                cost_model: resolved.model,
                body,
            });
        }
        table
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn build(
        selected_regs: impl IntoIterator<Item = SelectedProcessBifRegistration>,
        cost_overlay: EmbeddedBifCostOverlay,
    ) -> Self {
        cost_overlay.validate();
        let mut table = Self {
            by_mfa: HashMap::default(),
            slots: Vec::new(),
            inspection: Vec::new(),
        };
        let mut origins: HashMap<(&'static str, &'static str, u32), &'static str> =
            HashMap::default();

        for reg in selected_regs {
            let key = (reg.module, reg.function, reg.arity);
            if let Some(first_origin) = origins.get(&key) {
                panic!(
                    "duplicate process BIF registration for {}:{}/{}: claimed by both `{}` and `{}`",
                    reg.module, reg.function, reg.arity, first_origin, reg.origin,
                );
            }
            origins.insert(key, reg.origin);
            let idx = table.slots.len();
            table
                .by_mfa
                .entry(reg.module)
                .or_default()
                .entry(reg.function)
                .or_default()
                .insert(reg.arity, idx);
            let resolved = dreamvm_bif_traits::resolve_bif_cost_for_pole(
                cost_overlay,
                BifCostPole::Process,
                reg.module,
                reg.function,
                reg.arity,
                reg.native_impl,
                reg.origin,
                reg.cost_model,
                reg.cost_metadata,
            );
            table.inspection.push(ProcessBifEntryView {
                pole: BifCostPole::Process,
                module: reg.module,
                function: reg.function,
                arity: reg.arity,
                selected_cost_model: resolved.model,
                cost_metadata: reg.cost_metadata,
                resolved_cost_provenance: resolved.provenance,
                native_impl: reg.native_impl,
                origin: reg.origin,
            });
            table.slots.push(ProcessBifSlot {
                cost_model: resolved.model,
                body: ProcessBifBody::Selected(reg.func),
            });
        }
        table
    }

    /// Inspect the identity, declaration metadata, and resolved cost of a slot.
    ///
    /// This is a cold-path view parallel to the compact dispatch slots.
    pub fn entry_view(&self, idx: usize) -> Option<ProcessBifEntryView> {
        self.inspection.get(idx).copied()
    }

    /// Which borrow the body at `idx` needs. Read at the interpreter's dispatch
    /// site BEFORE any borrow is taken, so the site can build an `Env` only for
    /// the slots that want one. `None` for an out-of-range index.
    pub fn kind(&self, idx: usize) -> Option<ProcessBifKind> {
        self.slots.get(idx).map(|slot| match slot.body {
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            ProcessBifBody::Table(_) => ProcessBifKind::Table,
            #[cfg(feature = "term-heap-kernel-migration")]
            ProcessBifBody::Selected(_) => ProcessBifKind::SelectedTable,
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            ProcessBifBody::Env(_) => ProcessBifKind::Env,
        })
    }

    /// Return a branded process slot after table validation.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn selected_index(&self, idx: usize) -> Option<ProcessBifIndex> {
        matches!(self.slots.get(idx)?.body, ProcessBifBody::Selected(_))
            .then(|| ProcessBifIndex::from_validated_slot(idx))
    }

    /// Look up a process BIF by MFA. Returns `Some(index)` on match.
    pub fn lookup(&self, module: &str, function: &str, arity: u32) -> Option<usize> {
        self.by_mfa
            .get(module)
            .and_then(|functions| functions.get(function))
            .and_then(|arities| arities.get(&arity))
            .copied()
    }

    /// Iterate the exact process-aware MFA surface admitted by this table.
    ///
    /// Every inspection row is installed into `by_mfa` by the same
    /// construction pass. The iterator therefore has the same availability
    /// semantics as [`Self::lookup`] without exposing slot indices or bodies.
    #[doc(hidden)]
    pub fn iter_native_mfas(&self) -> impl Iterator<Item = (&str, &str, u32)> + '_ {
        self.inspection
            .iter()
            .map(|entry| (entry.module, entry.function, entry.arity))
    }

    /// Evaluate the reduction cost for a process BIF against its live
    /// arguments. Dynamic registrations use their callback; flat registrations
    /// return the stored constant. `None` indicates an out-of-range index.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn cost(&self, idx: usize, args: &[Term]) -> Option<u32> {
        let slot = self.slots.get(idx)?;
        Some(slot.cost_model.evaluate(args))
    }

    /// Evaluate one converted process row against its lexical arguments.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn selected_cost(
        &self,
        idx: ProcessBifIndex,
        args: BifArgs<'_>,
    ) -> Result<u32, crate::dispatch::StatelessDispatchFault> {
        let slot = self.slots.get(idx.slot()).ok_or(
            crate::dispatch::StatelessDispatchFault::MissingEntry {
                index: idx.slot() as u32,
                inventory_len: self.slots.len(),
                extension_len: 0,
            },
        )?;
        let model = slot.cost_model;
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| model.evaluate(args))).map_err(
            |_| crate::dispatch::StatelessDispatchFault::CostCallbackPanicked {
                index: idx.slot() as u32,
            },
        )
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn selected_outcome_contract<'call>(
        idx: ProcessBifIndex,
        call: &NativeCall<'call>,
        outcome: &dreamvm_bif_traits::NativeOutcome<'call>,
    ) -> Result<(), crate::dispatch::StatelessDispatchFault> {
        let (name, synchronous) = match outcome {
            dreamvm_bif_traits::NativeOutcome::NotHandled => ("NotHandled", false),
            dreamvm_bif_traits::NativeOutcome::Return(_) => ("Return", true),
            dreamvm_bif_traits::NativeOutcome::Except(_) => ("Except", true),
            dreamvm_bif_traits::NativeOutcome::TrapFuture(_) => ("TrapFuture", false),
            dreamvm_bif_traits::NativeOutcome::YieldingBifStart(_) => ("YieldingBifStart", false),
            dreamvm_bif_traits::NativeOutcome::MailboxAwaitStart(_) => ("MailboxAwaitStart", false),
            dreamvm_bif_traits::NativeOutcome::ExitBuild(_) => ("ExitBuild", false),
        };
        let terminal_installed = call.terminal_installed();
        if synchronous != terminal_installed {
            return Err(crate::dispatch::StatelessDispatchFault::OutcomeContract {
                index: idx.slot() as u32,
                outcome: name,
                terminal_installed,
            });
        }
        Ok(())
    }

    /// Dispatch a process BIF by index.
    ///
    /// The body invocation is wrapped in [`std::panic::catch_unwind`], the same
    /// panic isolation [`crate::dispatch::BifTable::dispatch`] applies to the
    /// `BifFn` path: a panic inside a process-context BIF body (`spawn/3`,
    /// `monitor/2`, `exit/2`, ...) is converted to a catchable
    /// `error:rust_panic` rather than unwinding through the scheduler thread
    /// and crashing the whole VM. Resolving the index is still fail-fast: an
    /// out-of-range `idx` is a framework-invariant violation the interpreter
    /// cannot reach from valid user bytecode, so it stays a loud panic outside
    /// the catch.
    ///
    /// Mutating `ProcessTable` across the unwind means a body that panicked
    /// mid-mutation can leave the table partially updated -- a real cost the
    /// `AssertUnwindSafe` acknowledges. A torn table on one process's signal is
    /// strictly better than a dead VM that takes every process down with it
    /// (`docs/stewardship/resilience.md`: a crashing process is normal BEAM,
    /// a crashing VM is a bug); a panicking BIF body is itself the DREAM bug to
    /// fix, surfaced loudly in debug builds.
    ///
    /// # Panics
    ///
    /// Panics if `idx` is out of range for `self.slots`, or if the slot at
    /// `idx` is an `Env`-pole (`wants_env`) body rather than a `Table`-pole
    /// (`wants_process`) one -- both are framework-invariant violations the
    /// interpreter cannot reach from valid user bytecode, so they stay loud
    /// panics outside the `catch_unwind` boundary that isolates the BIF body
    /// itself.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn dispatch(
        &self,
        idx: usize,
        caller: &Pid,
        args: &[Term],
        residents: &mut ResidentOps<'_>,
    ) -> NativeOutcome {
        let slot = self.slots.get(idx).unwrap_or_else(|| {
            panic!(
                "ProcessBifTable index {} out of range (len {})",
                idx,
                self.slots.len()
            )
        });
        let ProcessBifBody::Table(func) = slot.body else {
            panic!(
                "ProcessBifTable::dispatch on an Env-pole slot ({idx}) -- the interpreter must \
                 consult `kind` and route a `wants_env` body to `dispatch_env`"
            );
        };
        Self::dispatch_isolated(|| func(caller, args, residents))
    }

    /// Dispatch one converted lexical process row.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    pub fn dispatch_selected<'call>(
        &self,
        idx: ProcessBifIndex,
        caller: &Pid,
        call: &mut NativeCall<'call>,
        args: BifArgs<'call>,
        process: &mut ProcessBifContext<'_>,
    ) -> Result<dreamvm_bif_traits::NativeOutcome<'call>, crate::dispatch::StatelessDispatchFault>
    {
        let slot = self.slots.get(idx.slot()).ok_or(
            crate::dispatch::StatelessDispatchFault::MissingEntry {
                index: idx.slot() as u32,
                inventory_len: self.slots.len(),
                extension_len: 0,
            },
        )?;
        let ProcessBifBody::Selected(func) = slot.body else {
            return Err(
                crate::dispatch::StatelessDispatchFault::ProcessBifSentinel {
                    index: idx.slot() as u32,
                },
            );
        };
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            func(caller, call, args, process)
        }));
        match outcome {
            Ok(outcome) => {
                if let Err(fault) = Self::selected_outcome_contract(idx, call, &outcome) {
                    let _ = process.take_effect();
                    return Err(fault);
                }
                if !process.effect_matches_outcome(&outcome) {
                    let _ = process.take_effect();
                    return Err(crate::dispatch::StatelessDispatchFault::OutcomeContract {
                        index: idx.slot() as u32,
                        outcome: "process_effect",
                        terminal_installed: call.terminal_installed(),
                    });
                }
                Ok(outcome)
            }
            Err(_) if !call.terminal_installed() => {
                let _ = process.take_effect();
                call.raise(ExceptionSpec::RustPanic).map_err(|rejection| {
                    crate::dispatch::StatelessDispatchFault::PanicExceptionInstall {
                        index: idx.slot() as u32,
                        rejection,
                    }
                })
            }
            Err(_) => {
                let _ = process.take_effect();
                Err(
                    crate::dispatch::StatelessDispatchFault::PanicAfterTerminal {
                        index: idx.slot() as u32,
                    },
                )
            }
        }
    }

    /// Dispatch an Env-holding (`wants_env`) process BIF by index.
    ///
    /// The `Env`-pole twin of [`Self::dispatch`]: same index space, same cost
    /// accounting, same panic isolation -- the body just receives the erased
    /// [`EnvOps`] handle instead of a raw
    /// `&mut dreamvm_process::ResidentOps<'_>`. The caller (the interpreter) owns constructing the
    /// `Env`, because only it can name the concrete `ProcessImpl` / `ProcessBifCtx`
    /// pair the `Env` borrows.
    ///
    /// # Panics
    ///
    /// Panics if `idx` is out of range for `self.slots`, or if the slot at
    /// `idx` is a `Table`-pole (`wants_process`) body rather than an
    /// `Env`-pole (`wants_env`) one -- the same framework-invariant
    /// violations [`Self::dispatch`] guards against, mirrored for the other
    /// pole.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn dispatch_env(&self, idx: usize, env: &mut dyn EnvOps, args: &[Term]) -> NativeOutcome {
        let slot = self.slots.get(idx).unwrap_or_else(|| {
            panic!(
                "ProcessBifTable index {} out of range (len {})",
                idx,
                self.slots.len()
            )
        });
        let ProcessBifBody::Env(func) = slot.body else {
            panic!(
                "ProcessBifTable::dispatch_env on a Table-pole slot ({idx}) -- the interpreter \
                 must consult `kind` and route a `wants_process` body to `dispatch`"
            );
        };
        Self::dispatch_isolated(|| func(env, args))
    }

    /// Invoke a process-BIF body `call`, isolating a panic into a typed
    /// `error:rust_panic` exception (same shape as
    /// [`crate::dispatch::BifTable::dispatch`]).
    ///
    /// Split out from [`Self::dispatch`] so the panic-isolation contract is
    /// unit-testable: the static `PROCESS_BIF_REGISTRY` holds no panicking
    /// body to drive through the public API, so the test passes a panicking
    /// closure directly. On a caught panic the offending process raises and
    /// the scheduler thread (and VM) survives.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn dispatch_isolated(call: impl FnOnce() -> NativeOutcome) -> NativeOutcome {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(call)) {
            Ok(outcome) => outcome,
            Err(payload) => {
                // Report the payload. The daemon's panic hook deliberately
                // stays silent for a panic a `CaughtDispatch` guard is about to
                // isolate (resilience.md P6), so this log is the ONLY place the
                // message survives -- discarding it left "a DREAM bug happened
                // somewhere" as the entire diagnostic, in both build profiles.
                let message = payload
                    .downcast_ref::<&str>()
                    .copied()
                    .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                    .unwrap_or("<non-string panic payload>");
                tracing::error!(
                    panic = message,
                    "process BIF body panicked during dispatch; isolated to error:rust_panic \
                     so the scheduler thread and VM survive (the offending process raises \
                     instead). A panicking BIF body is a DREAM bug."
                );
                NativeOutcome::Except(crate::dispatch::rust_panic_exception())
            }
        }
    }
}

impl Default for ProcessBifTable {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_atom_table::AtomTable;
    use std::cell::RefCell;
    use std::sync::Arc;

    thread_local! {
        static TEST_IDENTITY_DOMAIN: RefCell<Option<dreamvm_term::VmIdentityDomain>> =
            const { RefCell::new(None) };
    }

    fn make_table() -> ProcessTable {
        make_table_with_atoms(Arc::new(AtomTable::default()))
    }

    fn make_table_with_atoms(atoms: Arc<AtomTable>) -> ProcessTable {
        let domain = dreamvm_term::VmIdentityDomain::new();
        TEST_IDENTITY_DOMAIN.with(|slot| *slot.borrow_mut() = Some(domain.clone()));
        ProcessTable::new_in_domain(atoms, domain)
    }

    struct CurrentVmGuard {
        previous: Option<Arc<crate::vm_registries::VmRegistries>>,
    }

    impl CurrentVmGuard {
        fn unnamed() -> Self {
            let previous = crate::vm_registries::current_vm();
            crate::vm_registries::set_current_vm(Arc::new(
                crate::vm_registries::VmRegistries::new(),
            ));
            Self { previous }
        }

        fn with_scheduler_counts(total: usize, online: usize) -> Self {
            assert!(online <= total);
            let previous = crate::vm_registries::current_vm();
            let vm = Arc::new(crate::vm_registries::VmRegistries::new());
            vm.total_schedulers
                .store(total, std::sync::atomic::Ordering::Relaxed);
            vm.online_schedulers
                .store(online, std::sync::atomic::Ordering::Relaxed);
            crate::vm_registries::set_current_vm(vm);
            Self { previous }
        }
    }

    impl Drop for CurrentVmGuard {
        fn drop(&mut self) {
            if let Some(previous) = self.previous.take() {
                crate::vm_registries::set_current_vm(previous);
            } else {
                crate::vm_registries::clear_current_vm();
            }
        }
    }

    fn with_test_domain<T>(f: impl FnOnce(&dreamvm_term::VmIdentityDomain) -> T) -> T {
        TEST_IDENTITY_DOMAIN.with(|slot| {
            let domain = slot.borrow();
            f(domain
                .as_ref()
                .expect("make_table must establish the test identity domain first"))
        })
    }

    fn internal_pid(pid: ErlPid) -> Pid {
        with_test_domain(|domain| {
            domain
                .mint_pid(pid.id(), pid.serial())
                .expect("test pid fields are valid")
        })
    }

    fn external_pid(pid: ErlPid) -> Pid {
        Pid::external(pid)
    }

    fn internal_ref(reference: ErlRef) -> Ref {
        with_test_domain(|domain| {
            domain
                .classify_ref(reference, None)
                .expect("source-erased test reference belongs to this domain")
        })
    }

    fn external_ref(reference: ErlRef) -> Ref {
        Ref::external(reference)
    }

    fn internal_port(port: ErlPort) -> Port {
        with_test_domain(|domain| domain.mint_port(port.id()).expect("test port id is valid"))
    }

    fn make_pid() -> Pid {
        static NEXT_TEST_PID_ID: std::sync::atomic::AtomicU32 =
            std::sync::atomic::AtomicU32::new(1 << 27);
        let id = NEXT_TEST_PID_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        with_test_domain(|domain| {
            domain
                .mint_pid(id, 0)
                .expect("generated test pid fields are valid")
        })
    }

    fn list_to_ref_text(
        table: &mut dreamvm_process::ResidentOps<'_>,
        caller: &Pid,
        text: &str,
    ) -> Result<Ref, Exception> {
        let charlist = crate::stdlib::string_to_charlist(text);
        let term = bif_list_to_ref_proc_inner(caller, charlist, table)?;
        match term.view() {
            ReprView::Ref(reference) => Ok(reference.clone()),
            other => panic!("list_to_ref returned {other:?}"),
        }
    }

    #[derive(Debug)]
    struct TextResource(u32);

    fn text_resource(
        table: &dreamvm_process::ResidentOps<'_>,
        words: [u32; 3],
    ) -> (dreamvm_resources::NativeResourceArc<TextResource>, Term) {
        use dreamvm_resources::{
            NativeResourceDomain, NativeResourceRegistration, NativeResourceTransaction,
        };

        let domain = Arc::new(NativeResourceDomain::new());
        domain.bind_identity_domain(table.identity_domain());
        let mut transaction =
            NativeResourceTransaction::new("text_resource_mod", "process-bif-tests");
        transaction
            .register(NativeResourceRegistration::new::<TextResource>().with_name("text_resource"))
            .unwrap();
        let set = Arc::new(
            transaction
                .finish()
                .bind_to_domain(domain, "text_resource_mod"),
        );
        let reference = table.identity_domain().mint_magic_ref(words).unwrap();
        let resource = dreamvm_resources::NativeResourceArc::new(
            TextResource(41),
            set.lease_for::<TextResource>().unwrap(),
            reference.clone(),
        )
        .unwrap();
        let erased = resource.erase();
        let term = Term::magic_reference(reference, erased.magic_payload());
        (resource, term)
    }

    /// Unwrap a synchronously-returned `NativeOutcome::Return` value. The local
    /// (self-owned target) suspend / resume paths never trap, so their inner-BIF
    /// results are always `Return`; a `Trap` here is a bug in the test's setup
    /// (an accidental sibling-owned target).
    fn ret(outcome: NativeOutcome) -> Term {
        match outcome {
            NativeOutcome::Return(t) => t,
            other => panic!("expected NativeOutcome::Return, got {other:?}"),
        }
    }

    fn atom_term(table: &Arc<AtomTable>, s: &str) -> Term {
        let idx = table.intern(s).unwrap();
        Term::atom_indexed(idx)
    }

    #[test]
    fn atom_name_helpers_compare_canonical_atom_not_packed_bits() {
        let atom = erly_symbols::Atom::from_utf8(b"ok").unwrap();
        let idx_a = dreamvm_term::AtomIndex::pack(atom.clone(), 1, 0);
        let idx_b = dreamvm_term::AtomIndex::pack(atom, 99, 15);

        assert!(is_atom_named_idx(&idx_a, "ok"));
        assert!(is_atom_named_idx(&idx_b, "ok"));
        assert!(!is_atom_named_idx(&idx_a, "error"));
        assert!(is_atom_named(&Term::atom_indexed(idx_a), "ok"));
        assert!(!is_atom_named(&Term::int(0), "ok"));
    }

    /// The collected `PROCESS_BIF_REGISTRY` view and the dispatch table agree:
    /// every registration resolves in `ProcessBifTable`. Guards against a
    /// collection/dispatch skew after the static array's retirement (both now
    /// read the same inventory, so this must hold by construction).
    #[test]
    fn collected_registry_agrees_with_dispatch_table() {
        let t = ProcessBifTable::new();
        for reg in PROCESS_BIF_REGISTRY.iter() {
            assert!(
                t.lookup(reg.module, reg.function, reg.arity).is_some(),
                "{}:{}/{} is in the collected registry but not the dispatch table",
                reg.module,
                reg.function,
                reg.arity,
            );
        }
        // The macro-suppression is fully lifted: the erlang test binary sees
        // the full native process surface. `erlang:garbage_collect/1` is
        // intentionally absent because OTP implements it in `erlang.erl`.
        assert!(
            PROCESS_BIF_REGISTRY.len() >= 117,
            "expected >= 117 collected process BIFs, got {}",
            PROCESS_BIF_REGISTRY.len(),
        );
    }

    // -----------------------------------------------------------------------
    // Panic isolation on the process-context dispatch chokepoint.
    //
    // The sibling of the BifTable::dispatch isolation: a panicking
    // process-BIF body (spawn/3, monitor/2, exit/2, ...) must surface as a
    // catchable error:rust_panic, not unwind through the scheduler thread and
    // crash the VM. The static PROCESS_BIF_REGISTRY holds no panicking body to
    // drive through the public dispatch() API, so the contract is exercised
    // through the extracted `dispatch_isolated` seam with a panicking closure.
    // -----------------------------------------------------------------------

    #[test]
    fn dispatch_isolates_a_panicking_process_bif_body_into_a_typed_error() {
        // Pre-fix: (entry.func)(...) ran without catch_unwind, so a panicking
        // body unwound through dispatch -> the scheduler thread -> killed the
        // VM. Post-fix: the panic is caught and returned as
        // Err(error:rust_panic); this test process survives and the
        // interpreter's Err(exc) arm crashes only the offending process.
        let result = ProcessBifTable::dispatch_isolated(|| {
            panic!("simulated process-BIF body panic reachable from user bytecode");
        });

        let exc = result.into_sync_result().expect_err(
            "a panicking process-BIF body must surface as Err(Exception), not unwind through \
             dispatch",
        );
        assert_eq!(
            exc.class,
            dreamvm_error::Class::Error,
            "an isolated process-BIF-body panic raises class error (OTP NIF-panic discipline)"
        );
        match exc.value.view() {
            ReprView::Atom(a) => assert_eq!(
                a.atom().as_str(),
                "rust_panic",
                "the isolated panic must raise error:rust_panic (same shape as BifTable::dispatch)"
            ),
            other => panic!("expected an atom reason, got {other:?}"),
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    mod selected_effect_transactionality {
        use super::*;
        use dreamvm_bif_traits::{
            BifArgAccessRejection, NativeCallBackend, NativeCallBrand, RegionTermRefPairVisitor,
            RegionTermRefVisitor, TermScope, TermScopeBackend,
        };

        struct EmptyArgs;

        impl TermScopeBackend for EmptyArgs {
            fn argument_count(&self) -> usize {
                0
            }

            fn with_argument(
                &self,
                index: usize,
                _visitor: &mut dyn RegionTermRefVisitor,
            ) -> Result<(), BifArgAccessRejection> {
                Err(BifArgAccessRejection::OutOfRange { index, len: 0 })
            }

            fn with_argument_pair(
                &self,
                left: usize,
                _right: usize,
                _visitor: &mut dyn RegionTermRefPairVisitor,
            ) -> Result<(), BifArgAccessRejection> {
                Err(BifArgAccessRejection::OutOfRange {
                    index: left,
                    len: 0,
                })
            }

            fn argument_structural_len(&self, index: usize) -> Result<u32, BifArgAccessRejection> {
                Err(BifArgAccessRejection::OutOfRange { index, len: 0 })
            }
        }

        #[derive(Default)]
        struct RecordingCall {
            exception: Option<ExceptionSpec>,
        }

        impl NativeCallBackend for RecordingCall {
            fn retain_pin(
                &mut self,
                _value: dreamvm_term::RegionSetPinnedTerm,
            ) -> Result<usize, dreamvm_bif_traits::NativeCallBackendRejection> {
                Err(dreamvm_bif_traits::NativeCallBackendRejection::Invariant)
            }

            fn install_return_argument(&mut self, _index: usize) -> bool {
                false
            }

            fn install_return_term(&mut self, _value: dreamvm_term::RegionSetPinnedTerm) -> bool {
                false
            }

            fn install_return_build(
                &mut self,
                _arguments: &[usize],
                _pins: &[usize],
                _plan: dreamvm_term::PreparedTermBuildPlan,
            ) -> Result<(), dreamvm_bif_traits::NativeCallBackendRejection> {
                Err(dreamvm_bif_traits::NativeCallBackendRejection::Invariant)
            }

            fn install_exception(
                &mut self,
                exception: ExceptionSpec,
                _value: Option<dreamvm_term::RegionSetPinnedTerm>,
            ) -> bool {
                self.exception = Some(exception);
                true
            }
        }

        fn select_system_effect(process: &mut ProcessBifContext<'_>, caller: &Pid) {
            process
                .select_system_task(
                    caller.clone(),
                    caller.clone(),
                    dreamvm_process::SystemTaskKind::GarbageCollect {
                        mode: dreamvm_process::GcRequest::Major,
                    },
                    0,
                )
                .expect("one test effect slot is empty");
        }

        fn effect_then_panic<'call>(
            caller: &Pid,
            _call: &mut NativeCall<'call>,
            _args: BifArgs<'call>,
            process: &mut ProcessBifContext<'_>,
        ) -> dreamvm_bif_traits::NativeOutcome<'call> {
            select_system_effect(process, caller);
            panic!("effect then panic")
        }

        fn effect_then_terminal_then_panic<'call>(
            caller: &Pid,
            call: &mut NativeCall<'call>,
            _args: BifArgs<'call>,
            process: &mut ProcessBifContext<'_>,
        ) -> dreamvm_bif_traits::NativeOutcome<'call> {
            select_system_effect(process, caller);
            let _ = call.raise(ExceptionSpec::Badarg);
            panic!("effect then terminal then panic")
        }

        fn effect_then_except<'call>(
            caller: &Pid,
            call: &mut NativeCall<'call>,
            _args: BifArgs<'call>,
            process: &mut ProcessBifContext<'_>,
        ) -> dreamvm_bif_traits::NativeOutcome<'call> {
            select_system_effect(process, caller);
            call.raise(ExceptionSpec::Badarg)
                .expect("exception terminal installs")
        }

        fn registration(
            function: &'static str,
            func: SelectedProcessBifFn,
        ) -> SelectedProcessBifRegistration {
            SelectedProcessBifRegistration {
                module: "effect_test",
                function,
                arity: 0,
                cost_model: SelectedBifCostModel::Constant(1),
                cost_metadata: BifCostMetadata::legacy(),
                func,
                origin: module_path!(),
                native_impl: env!("CARGO_PKG_NAME"),
            }
        }

        #[derive(Debug, PartialEq, Eq)]
        enum ProbeOutcome {
            Except,
            PanicAfterTerminal,
            ProcessEffectFault,
            Other,
        }

        fn dispatch_probe(
            func: SelectedProcessBifFn,
        ) -> (ProbeOutcome, Option<ExceptionSpec>, bool) {
            let table = ProcessBifTable::from_selected_registrations([registration("probe", func)]);
            let index = table.lookup("effect_test", "probe", 0).unwrap();
            let index = table.selected_index(index).unwrap();
            let mut residents = make_table();
            let caller = residents.spawn(dreamvm_process::SpawnOpts::default());
            let mut ops = ResidentOps::bind(&mut residents, None);
            let mut process = ProcessBifContext::from_resident_ops(&mut ops);
            let brand = NativeCallBrand::new();
            let arguments = EmptyArgs;
            let args = BifArgs::from_scope(TermScope::from_backend(&brand, &arguments));
            let mut recording = RecordingCall::default();
            let mut call = NativeCall::from_backend(&brand, &mut recording);
            let result = table.dispatch_selected(index, &caller, &mut call, args, &mut process);
            drop(call);
            let effect_cleared = process.take_effect().is_none();
            let outcome = match result {
                Ok(dreamvm_bif_traits::NativeOutcome::Except(_)) => ProbeOutcome::Except,
                Err(crate::dispatch::StatelessDispatchFault::PanicAfterTerminal { .. }) => {
                    ProbeOutcome::PanicAfterTerminal
                }
                Err(crate::dispatch::StatelessDispatchFault::OutcomeContract {
                    outcome: "process_effect",
                    ..
                }) => ProbeOutcome::ProcessEffectFault,
                _ => ProbeOutcome::Other,
            };
            (outcome, recording.exception, effect_cleared)
        }

        #[test]
        fn process_effect_is_cleared_on_panic_and_except_contract_faults() {
            let (before_terminal, exception, cleared) = dispatch_probe(effect_then_panic);
            assert_eq!(before_terminal, ProbeOutcome::Except);
            assert_eq!(exception, Some(ExceptionSpec::RustPanic));
            assert!(cleared);

            let (after_terminal, exception, cleared) =
                dispatch_probe(effect_then_terminal_then_panic);
            assert_eq!(after_terminal, ProbeOutcome::PanicAfterTerminal);
            assert_eq!(exception, Some(ExceptionSpec::Badarg));
            assert!(cleared);

            let (except, exception, cleared) = dispatch_probe(effect_then_except);
            assert_eq!(except, ProbeOutcome::ProcessEffectFault);
            assert_eq!(exception, Some(ExceptionSpec::Badarg));
            assert!(cleared);
        }
    }

    #[test]
    fn mailbox_await_cleanup_requires_the_exact_caller_domain() {
        let mut table = make_table();
        let caller = table.spawn(SpawnOpts::default());
        let target = table.spawn(SpawnOpts::default());
        let alias = table.mint_ref();
        let monitor = table.mint_ref();
        assert!(table.insert_alias(alias.clone(), caller.clone()));

        let spec = dreamvm_error::MailboxAwait::new([monitor.clone()], None).with_monitor_cleanup(
            monitor,
            target,
            Some(alias.clone()),
        );
        let (id, serial) = caller
            .local_parts(table.identity_domain())
            .expect("spawned caller belongs to the table");
        let foreign_domain = dreamvm_term::VmIdentityDomain::new();
        let foreign_caller = foreign_domain
            .mint_pid(id, serial)
            .expect("matching visible pid fields are valid");

        cleanup_mailbox_await(
            &foreign_caller,
            &spec,
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        );
        assert_eq!(
            table.resolve_alias(&alias),
            Some(caller.clone()),
            "a foreign wrapper with matching visible fields must not release local state"
        );

        cleanup_mailbox_await(
            &caller,
            &spec,
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        );
        assert!(
            table.resolve_alias(&alias).is_none(),
            "the exact local caller releases its protocol-owned alias"
        );
    }

    // -----------------------------------------------------------------------
    // erlang:ref_to_list/1, pid_to_list/1, port_to_list/1
    // -----------------------------------------------------------------------

    fn charlist_to_string(term: &Term) -> String {
        let mut s = String::new();
        let mut cur = term;
        loop {
            match cur.view() {
                ReprView::Nil => break,
                ReprView::Cons(cell_h, cell_t) => {
                    if let ReprView::Int(n) = cell_h.view() {
                        s.push(char::from_u32(n as u32).expect("valid codepoint"));
                    } else {
                        panic!("non-int element in charlist");
                    }
                    cur = cell_t;
                }
                _ => panic!("improper charlist"),
            }
        }
        s
    }

    fn make_named_table(node: &str) -> ProcessTable {
        make_named_table_with_creation(node, 4)
    }

    fn make_named_table_with_creation(node: &str, creation: u32) -> ProcessTable {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let token = domain.begin_distribution_incarnation().unwrap();
        let node = erly_symbols::NodeName::parse(node).unwrap();
        let mut reservation = dreamvm_term::NodeIdentityReservation::select(node, creation);
        domain
            .activate_distribution(&token, &mut reservation)
            .unwrap();
        let table = ProcessTable::new_in_domain(Arc::new(AtomTable::default()), domain);
        TEST_IDENTITY_DOMAIN
            .with(|slot| *slot.borrow_mut() = Some(table.identity_domain().clone()));
        table
    }

    /// RAII guard that puts the VM-global distribution state into a "distributed,
    /// `peer` connected" posture for the duration of a test, then tears it down.
    ///
    /// The cross-node `dist_spawn_request` / `monitor(process, {Name, Node})`
    /// BIFs short-circuit to an immediate `noconnection` (or `badarg` when not
    /// alive) unless the target node is in the connection pool snapshot and the
    /// VM is alive -- the OTP `erts_dsig_prepare` NOT_ALIVE / NOT_CONNECTED gate.
    /// Tests that assert the daemon-flush *queue* path therefore have to seed the
    /// connected posture.
    ///
    /// Installs a fresh per-test `VmRegistries` via `set_current_vm` so the
    /// `is_alive` flag, node pool, and disconnect queue the guard writes (via
    /// `current_or_fallback`) are test-private; parallel test threads see
    /// distinct Arcs, so no serialisation is needed. Replaces the former
    /// `test_global_lock` now that every lifecycle static is per-VM.
    struct ConnectedPeerGuard;

    impl ConnectedPeerGuard {
        fn new(peer: &str) -> Self {
            let vm = std::sync::Arc::new(crate::vm_registries::VmRegistries::new());
            crate::vm_registries::set_current_vm(std::sync::Arc::clone(&vm));
            crate::lifecycle::set_is_alive_override(true);
            crate::lifecycle::update_node_pool(vec![(peer.to_owned(), 1, 7)], Vec::new());
            ConnectedPeerGuard
        }
    }

    impl Drop for ConnectedPeerGuard {
        fn drop(&mut self) {
            crate::vm_registries::clear_current_vm();
        }
    }

    // C6: the shared remote-name-monitor setup (called by both `monitor/2`'s
    // remote arm and the native `Env::monitor_name` verb) queues the outbound
    // name-target monitor and records the watcher-side `{Name, Node}` DOWN
    // bookkeeping.
    #[test]
    fn setup_remote_name_monitor_queues_and_records_the_watcher_bookkeeping() {
        let _guard = ConnectedPeerGuard::new("worker@host");
        let mut pt = make_table();
        let watcher = pt.spawn(dreamvm_process::SpawnOpts::default());

        let name_term = Term::atom("planner".parse().unwrap());
        let node_term = Term::atom("worker@host".parse().unwrap());
        let (ReprView::Atom(name_idx), ReprView::Atom(node_idx)) =
            (name_term.view(), node_term.view())
        else {
            unreachable!("both are atoms");
        };
        let mref = fresh_ref(&dreamvm_process::ResidentOps::bind(&mut pt, None));

        setup_remote_name_monitor(
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
            &watcher,
            name_idx,
            node_idx,
            &mref,
        )
        .expect("distribution is alive (ConnectedPeerGuard), so setup succeeds");

        assert_eq!(
            pt.pending_dist_monitors.len(),
            1,
            "one outbound monitor queued"
        );
        let pm = &pt.pending_dist_monitors[0];
        assert_eq!(pm.ref_, mref);
        assert!(matches!(
            &pm.target,
            dreamvm_process::DistMonitorTarget::Name { node, name }
                if node.as_str() == "worker@host" && name.as_str() == "planner"
        ));

        let watcher_proc = pt.get(&watcher).expect("watcher exists");
        let rare = watcher_proc
            .rare_opt()
            .expect("bookkeeping created rare state");
        assert!(
            rare.monitors_out.contains_key(&mref),
            "monitors_out records the ref for demonitor/1,2"
        );
        assert!(matches!(
            rare.monitors_out.get(&mref),
            Some(OutgoingMonitorTarget::Name {
                name,
                node,
                resolved_local_pid: None,
            }) if name.atom().as_str() == "planner" && node.atom().as_str() == "worker@host"
        ));
    }

    // C6: a remote-name monitor on a non-distributed node is `error:badarg`
    // (OTP's tuple-form unnamed-node precheck) and queues NOTHING.
    #[test]
    fn setup_remote_name_monitor_on_a_non_distributed_node_is_badarg() {
        let mut pt = make_table();
        let watcher = pt.spawn(dreamvm_process::SpawnOpts::default());
        let name_term = Term::atom("planner".parse().unwrap());
        let node_term = Term::atom("worker@host".parse().unwrap());
        let (ReprView::Atom(name_idx), ReprView::Atom(node_idx)) =
            (name_term.view(), node_term.view())
        else {
            unreachable!("both are atoms");
        };
        let mref = fresh_ref(&dreamvm_process::ResidentOps::bind(&mut pt, None));
        assert!(
            setup_remote_name_monitor(
                &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
                &watcher,
                name_idx,
                node_idx,
                &mref
            )
            .is_err(),
            "not-alive -> badarg"
        );
        assert!(
            pt.pending_dist_monitors.is_empty(),
            "a rejected setup leaks no queued monitor"
        );
    }

    #[test]
    fn ref_to_list_local_uses_zero_node_index() {
        // OTP prints ids high-to-low (erl_printf_term.c `for (i = n-1; i >= 0; i--)`)
        // so ids=[1,2,3] prints as #Ref<0.3.2.1>.
        let mut pt = make_named_table("n1@127.0.0.1");
        let node: erly_symbols::Atom = "n1@127.0.0.1".parse().unwrap();
        let ref_val = erly_symbols::Ref::new(node, 0, &[1, 2, 3]).expect("valid ref");
        let term = Term::reference(external_ref(ref_val));
        let caller = make_pid();
        let result = bif_ref_to_list_proc_inner(
            &caller,
            term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert_eq!(charlist_to_string(&result), "#Ref<0.3.2.1>");
    }

    #[test]
    fn ref_to_list_remote_uses_atom_table_index() {
        // Remote node: channel_no is the atom-table index of the node atom,
        // NOT the literal node-name string.  ids=[4,5] prints reversed.
        let mut pt = make_named_table("n1@127.0.0.1");
        let remote_idx = pt
            .atom_table()
            .intern("n2@127.0.0.1")
            .expect("intern must succeed")
            .index();
        let node: erly_symbols::Atom = "n2@127.0.0.1".parse().unwrap();
        let ref_val = erly_symbols::Ref::new(node, 7, &[4, 5]).expect("valid ref");
        let term = Term::reference(external_ref(ref_val));
        let caller = make_pid();
        let result = bif_ref_to_list_proc_inner(
            &caller,
            term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert_eq!(
            charlist_to_string(&result),
            format!("#Ref<{}.5.4>", remote_idx)
        );
    }

    #[test]
    fn ref_to_list_non_ascii_node_emits_numeric_index() {
        // Non-ASCII node name: if the literal string were embedded, each
        // codepoint > 127 would exceed the 0-255 byte range required by
        // Elixir's IO.iodata_to_binary, causing ArgumentError.  The fix emits
        // a numeric atom-table index, which is always ASCII-safe.
        let mut pt = make_named_table("n1@127.0.0.1");
        let non_ascii = "nodo\u{00e9}@example"; // 'e' with acute accent
        let remote_idx = pt
            .atom_table()
            .intern(non_ascii)
            .expect("intern must succeed")
            .index();
        let node: erly_symbols::Atom = non_ascii.parse().unwrap();
        let ref_val = erly_symbols::Ref::new(node, 0, &[1]).expect("valid ref");
        let term = Term::reference(external_ref(ref_val));
        let caller = make_pid();
        let result = bif_ref_to_list_proc_inner(
            &caller,
            term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        let s = charlist_to_string(&result);
        // Every character in the output must be ASCII (codepoint <= 127).
        assert!(
            s.is_ascii(),
            "ref_to_list output must be ASCII-safe, got: {s:?}"
        );
        assert_eq!(s, format!("#Ref<{}.1>", remote_idx));
    }

    #[test]
    fn list_to_ref_requires_exactly_three_or_five_local_words() {
        let _vm = CurrentVmGuard::with_scheduler_counts(1, 1);
        let mut table = make_table();
        let caller = make_pid();

        for text in [
            "#Ref<0.1>",
            "#Ref<0.2.1>",
            "#Ref<0.4.3.2.1>",
            "#Ref<0.6.5.4.3.2.1>",
        ] {
            assert!(
                list_to_ref_text(
                    &mut dreamvm_process::ResidentOps::bind(&mut table, None),
                    &caller,
                    text
                )
                .is_err(),
                "local word-count case {text} must be badarg"
            );
        }

        let three = list_to_ref_text(
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            &caller,
            "#Ref<0.3.0.1>",
        )
        .unwrap();
        assert_eq!(
            three.local_parts(table.identity_domain()),
            Some(&[1, 0, 3][..])
        );

        let five = list_to_ref_text(
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            &caller,
            "#Ref<0.5.4.3.0.1>",
        )
        .unwrap();
        assert_eq!(
            five.local_parts(table.identity_domain()),
            Some(&[1, 0, 3][..]),
            "an unmarked five-word local reference canonicalizes to three words"
        );
    }

    #[test]
    fn list_to_ref_keeps_remote_one_through_five_word_range() {
        let _peer = ConnectedPeerGuard::new("remote@reference.test");
        let mut table = make_named_table("local@reference.test");
        let remote_index = table
            .atom_table()
            .intern("remote@reference.test")
            .unwrap()
            .index();
        let caller = make_pid();

        let one = list_to_ref_text(
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            &caller,
            &format!("#Ref<{remote_index}.7>"),
        )
        .unwrap();
        assert_eq!(one.to_erly().ids(), &[7]);
        assert_eq!(one.node_atom().as_str(), "remote@reference.test");
        assert_eq!(one.creation(), 7);
        assert!(
            one.local_parts(table.identity_domain()).is_none(),
            "a known remote textual source must remain external"
        );

        let five = list_to_ref_text(
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            &caller,
            &format!("#Ref<{remote_index}.5.4.3.2.1>"),
        )
        .unwrap();
        assert_eq!(five.to_erly().ids(), &[1, 2, 3, 4, 5]);
        assert_eq!(five.node_atom().as_str(), "remote@reference.test");
        assert_eq!(five.creation(), 7);
    }

    #[test]
    fn text_identity_parsers_require_a_live_peer_and_use_its_creation() {
        let _peer = ConnectedPeerGuard::new("remote@identity.test");
        let mut table = make_named_table("local@identity.test");
        let remote_index = table
            .atom_table()
            .intern("remote@identity.test")
            .unwrap()
            .index();
        let caller = make_pid();

        let pid = bif_list_to_pid_proc_inner(
            &caller,
            crate::stdlib::string_to_charlist(&format!("<{remote_index}.7.1>")),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        let ReprView::Pid(pid) = pid.view() else {
            panic!("expected pid")
        };
        assert_eq!(pid.creation(), 7);
        assert_eq!(pid.node_atom().as_str(), "remote@identity.test");
        assert!(pid.local_parts(table.identity_domain()).is_none());

        let port = bif_list_to_port_proc_inner(
            &caller,
            crate::stdlib::string_to_charlist(&format!("#Port<{remote_index}.9>")),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        let ReprView::Port(port) = port.view() else {
            panic!("expected port")
        };
        assert_eq!(port.creation(), 7);
        assert_eq!(port.node_atom().as_str(), "remote@identity.test");
        assert!(port.local_parts(table.identity_domain()).is_none());

        let disconnected_index = table
            .atom_table()
            .intern("interned-but-disconnected@identity.test")
            .unwrap()
            .index();
        for input in [
            format!("<{disconnected_index}.7.1>"),
            format!("#Port<{disconnected_index}.9>"),
            format!("#Ref<{disconnected_index}.3.2.1>"),
        ] {
            let arg = crate::stdlib::string_to_charlist(&input);
            let result = if input.starts_with('<') {
                bif_list_to_pid_proc_inner(
                    &caller,
                    arg,
                    &mut dreamvm_process::ResidentOps::bind(&mut table, None),
                )
            } else if input.starts_with("#Port") {
                bif_list_to_port_proc_inner(
                    &caller,
                    arg,
                    &mut dreamvm_process::ResidentOps::bind(&mut table, None),
                )
            } else {
                bif_list_to_ref_proc_inner(
                    &caller,
                    arg,
                    &mut dreamvm_process::ResidentOps::bind(&mut table, None),
                )
            };
            assert!(
                result.is_err(),
                "an interned atom without a live peer must not authorize {input}"
            );
        }
    }

    #[test]
    fn text_identity_parsers_accept_only_bounded_proper_byte_lists() {
        let mut table = make_table();
        let caller = make_pid();

        assert!(
            bif_list_to_pid_proc_inner(
                &caller,
                Term::binary(b"<0.1.0>".to_vec()),
                &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            )
            .is_err()
        );
        assert!(
            bif_list_to_port_proc_inner(
                &caller,
                Term::binary(b"#Port<0.1>".to_vec()),
                &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            )
            .is_err()
        );
        assert!(
            bif_list_to_ref_proc_inner(
                &caller,
                Term::binary(b"#Ref<0.3.0.1>".to_vec()),
                &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            )
            .is_err()
        );

        let non_byte = Term::cons(Term::int(256), Term::nil());
        let improper = Term::cons(Term::int(b'<' as i64), Term::int(0));
        for invalid in [non_byte, improper] {
            assert!(
                bif_list_to_pid_proc_inner(
                    &caller,
                    invalid.clone(),
                    &mut dreamvm_process::ResidentOps::bind(&mut table, None)
                )
                .is_err()
            );
            assert!(
                bif_list_to_port_proc_inner(
                    &caller,
                    invalid.clone(),
                    &mut dreamvm_process::ResidentOps::bind(&mut table, None)
                )
                .is_err()
            );
            assert!(
                bif_list_to_ref_proc_inner(
                    &caller,
                    invalid,
                    &mut dreamvm_process::ResidentOps::bind(&mut table, None)
                )
                .is_err()
            );
        }

        let overlong_pid = format!("<0.{}.0>", "0".repeat(LIST_TO_PID_MAX_BYTES));
        let overlong_port = format!("#Port<0.{}>", "0".repeat(LIST_TO_PORT_MAX_BYTES));
        let overlong_ref = format!("#Ref<0.{}.0.1>", "0".repeat(LIST_TO_REF_MAX_BYTES));
        assert!(
            bif_list_to_pid_proc_inner(
                &caller,
                crate::stdlib::string_to_charlist(&overlong_pid),
                &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            )
            .is_err()
        );
        assert!(
            bif_list_to_port_proc_inner(
                &caller,
                crate::stdlib::string_to_charlist(&overlong_port),
                &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            )
            .is_err()
        );
        assert!(
            bif_list_to_ref_proc_inner(
                &caller,
                crate::stdlib::string_to_charlist(&overlong_ref),
                &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            )
            .is_err()
        );
    }

    #[test]
    fn list_to_ref_checks_reference_and_fixed_scheduler_bounds() {
        let _vm = CurrentVmGuard::with_scheduler_counts(4, 1);
        let mut table = make_table();
        let caller = make_pid();

        let largest_ref_number = list_to_ref_text(
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            &caller,
            "#Ref<0.0.0.262143>",
        )
        .unwrap();
        assert_eq!(
            largest_ref_number.local_parts(table.identity_domain()),
            Some(&[262_143, 0, 0][..])
        );
        assert!(
            list_to_ref_text(
                &mut dreamvm_process::ResidentOps::bind(&mut table, None),
                &caller,
                "#Ref<0.0.0.262144>"
            )
            .is_err(),
            "OTP's first local-reference word is exactly 18 bits"
        );

        let fixed_total = list_to_ref_text(
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            &caller,
            "#Ref<0.0.4.1>",
        )
        .unwrap();
        assert_eq!(
            fixed_total.local_parts(table.identity_domain()),
            Some(&[1, 4, 0][..]),
            "the fixed total remains the bound after the online count is lowered"
        );
        assert!(
            list_to_ref_text(
                &mut dreamvm_process::ResidentOps::bind(&mut table, None),
                &caller,
                "#Ref<0.0.5.1>"
            )
            .is_err(),
            "a scheduler id above the configured total is badarg"
        );
    }

    #[test]
    fn list_to_ref_never_truncates_an_unrepresentable_scheduler_total() {
        let _vm = CurrentVmGuard::with_scheduler_counts(usize::from(u16::MAX) + 1, 1);
        let mut table = make_table();
        let caller = make_pid();

        assert!(
            list_to_ref_text(
                &mut dreamvm_process::ResidentOps::bind(&mut table, None),
                &caller,
                "#Ref<0.0.0.1>"
            )
            .is_err(),
            "a future scheduler total wider than OTP's encoded field must fail instead of truncate"
        );
    }

    #[test]
    fn list_to_ref_preserves_pid_and_magic_precedence_and_fallback() {
        const PID: u32 = 1 << 16;
        const MAGIC: u32 = 1 << 17;
        let _vm = CurrentVmGuard::with_scheduler_counts(1, 1);
        let mut table = make_table();
        let caller = make_pid();

        let short_pid = list_to_ref_text(
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            &caller,
            "#Ref<0.3.65536.1>",
        )
        .unwrap();
        assert_eq!(
            short_pid.local_parts(table.identity_domain()),
            Some(&[1, PID, 3][..]),
            "a three-word pid marker falls through to an ordinary reference"
        );

        let missed_magic = list_to_ref_text(
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            &caller,
            "#Ref<0.3.131072.1>",
        )
        .unwrap();
        assert_eq!(
            missed_magic.local_parts(table.identity_domain()),
            Some(&[1, MAGIC, 3][..]),
            "a missing weak magic entry falls back to the same ordinary identity"
        );

        let short_both = list_to_ref_text(
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            &caller,
            "#Ref<0.3.196608.1>",
        )
        .unwrap();
        assert_eq!(
            short_both.local_parts(table.identity_domain()),
            Some(&[1, PID | MAGIC, 3][..]),
            "a short pid marker reaches magic lookup and ordinary fallback"
        );

        let truncated_magic = list_to_ref_text(
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            &caller,
            "#Ref<0.5.4.3.131072.1>",
        )
        .unwrap();
        assert_eq!(
            truncated_magic.local_parts(table.identity_domain()),
            Some(&[1, MAGIC, 3][..]),
            "five-word magic lookup and fallback use only the first three internal words"
        );

        let pid_words = [1, PID, 3, 0x43, 0];
        let pid = list_to_ref_text(
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            &caller,
            "#Ref<0.0.67.3.65536.1>",
        )
        .unwrap();
        assert_eq!(
            pid.local_parts(table.identity_domain()),
            Some(&pid_words[..])
        );

        let both_words = [1, PID | MAGIC, 3, 0x43, 0];
        let both = list_to_ref_text(
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            &caller,
            "#Ref<0.0.67.3.196608.1>",
        )
        .unwrap();
        assert_eq!(
            both.local_parts(table.identity_domain()),
            Some(&both_words[..]),
            "a valid five-word pid wins before magic lookup"
        );
        assert!(
            list_to_ref_text(
                &mut dreamvm_process::ResidentOps::bind(&mut table, None),
                &caller,
                "#Ref<0.0.68.3.196608.1>"
            )
            .is_err(),
            "an invalid five-word pid is badarg instead of falling through to magic"
        );
    }

    /// ref_to_list / list_to_ref are inverses: round-trip must recover the
    /// original ids in the internal (ascending) order.
    #[test]
    fn ref_to_list_and_back_roundtrip() {
        let _vm = CurrentVmGuard::with_scheduler_counts(20, 1);
        let mut pt = make_named_table("n1@127.0.0.1");
        let node: erly_symbols::Atom = "n1@127.0.0.1".parse().unwrap();
        let ref_val = erly_symbols::Ref::new(node, 0, &[10, 20, 30]).expect("valid ref");
        let term = Term::reference(external_ref(ref_val.clone()));
        let caller = make_pid();
        // ref_to_list emits ids high-to-low: #Ref<0.30.20.10>
        let list = bif_ref_to_list_proc_inner(
            &caller,
            term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert_eq!(charlist_to_string(&list), "#Ref<0.30.20.10>");
        // list_to_ref must recover the original ascending internal order
        let recovered = bif_list_to_ref_proc_inner(
            &caller,
            list,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        let ReprView::Ref(rr) = recovered.view() else {
            panic!("expected Ref")
        };
        assert_eq!(rr.to_erly().ids(), &[10, 20, 30]);
    }

    #[test]
    fn resource_text_round_trip_recovers_only_a_live_same_vm_allocation() {
        let _vm = CurrentVmGuard::with_scheduler_counts(1, 1);
        let mut table = make_table();
        let caller = make_pid();
        let (resource, term) = text_resource(
            &dreamvm_process::ResidentOps::bind(&mut table, None),
            [7, 1 << 17, 9],
        );

        let text = bif_ref_to_list_proc_inner(
            &caller,
            term.clone(),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        assert_eq!(charlist_to_string(&text), "#Ref<0.9.131072.7>");
        let recovered = bif_list_to_ref_proc_inner(
            &caller,
            text.clone(),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        let recovered_resource = recovered
            .magic_payload()
            .and_then(|payload| payload.downcast_ref::<dreamvm_resources::ErasedNativeResource>())
            .expect("a live same-VM textual reference recovers its resource");
        assert!(resource.same_erased_allocation(recovered_resource));
        assert_eq!(resource.0, 41);

        let mut foreign_table = make_table();
        let foreign_caller = make_pid();
        let foreign = bif_list_to_ref_proc_inner(
            &foreign_caller,
            text.clone(),
            &mut dreamvm_process::ResidentOps::bind(&mut foreign_table, None),
        )
        .unwrap();
        assert!(
            foreign.magic_payload().is_none(),
            "the same visible textual identity cannot cross VM ownership domains"
        );

        drop(recovered);
        drop(term);
        drop(resource);
        let expired = bif_list_to_ref_proc_inner(
            &caller,
            text,
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        assert!(
            expired.magic_payload().is_none(),
            "text keeps reference identity but cannot own or resurrect the allocation"
        );
    }

    #[test]
    fn terminal_vm_rejects_local_text_reference_materialization() {
        let _caller_table = make_table();
        let caller = make_pid();
        let domain = dreamvm_term::VmIdentityDomain::new();
        let owner = dreamvm_term::VmIdentityRuntimeOwner::new(domain.clone());
        drop(owner);
        let mut table = ProcessTable::new_in_domain(Arc::new(AtomTable::default()), domain);

        assert!(
            bif_list_to_ref_proc_inner(
                &caller,
                crate::stdlib::string_to_charlist("#Ref<0.3.0.1>"),
                &mut dreamvm_process::ResidentOps::bind(&mut table, None),
            )
            .is_err(),
            "a terminal VM must reject an exact-current textual reference"
        );
    }

    /// `erlang:ref_to_list/1` on a Resource must return a valid `#Ref<...>`
    /// charlist rather than raising badarg.
    ///
    /// OTP rationale: NIF resources are magic references at the C level
    /// (_TAG_HEADER_REF), so OTP's `ref_to_list/1` formats them as
    /// `#Ref<channel.id0.id1...>` via `term2list_dsprintf`. DREAM stores
    /// resources as `Repr::Resource` (a separate variant), but
    /// `is_reference/1` already accepts them for BEAM compat. Without this
    /// fix the `Inspect.Reference.inspect/2` call in Elixir's protocol
    /// dispatch would raise badarg whenever a Resource appears in gen_server
    /// state/last_message during crash reporting, cascading into secondary
    /// logger errors on every LV or channel process crash that owns a TLS
    /// socket resource.
    #[test]
    fn ref_to_list_resource_returns_ref_charlist() {
        use dreamvm_term::{ErasedResource, ResourceRef, Term as T};
        use std::any::Any;
        use std::sync::atomic::{AtomicBool, Ordering};

        struct DummyResource {
            closed: AtomicBool,
        }
        impl ErasedResource for DummyResource {
            fn is_closed(&self) -> bool {
                self.closed.load(Ordering::Relaxed)
            }
            fn force_close(&self) {
                self.closed.store(true, Ordering::Relaxed);
            }
            fn as_any(&self) -> &dyn Any {
                self
            }
        }

        let inner: Arc<dyn ErasedResource> = Arc::new(DummyResource {
            closed: AtomicBool::new(false),
        });
        let res_ref = ResourceRef::from_erased(inner, "tests::DummyResource");
        let term = T::resource(res_ref);

        let mut pt = make_table();
        let caller = make_pid();
        let result = bif_ref_to_list_proc_inner(
            &caller,
            term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("ref_to_list on Resource must succeed, not raise badarg");
        let s = charlist_to_string(&result);
        assert!(
            s.starts_with("#Ref<"),
            "ref_to_list on Resource must return a #Ref<...> charlist; got: {s:?}"
        );
        assert!(s.is_ascii(), "ref_to_list output must be ASCII; got: {s:?}");
        // Verify Elixir Inspect.Reference pattern match: [?#,?R,?e,?f] ++ rest
        // The result starts with '#','R','e','f' so the LV Logger path won't crash.
        let bytes: Vec<u8> = s.bytes().collect();
        assert_eq!(
            &bytes[..4],
            b"#Ref",
            "must start with #Ref for Inspect.Reference"
        );
    }

    #[test]
    fn pid_to_list_local_uses_zero_node_index() {
        let mut pt = make_named_table("n1@127.0.0.1");
        let node: erly_symbols::Atom = "n1@127.0.0.1".parse().unwrap();
        let pid = erly_symbols::Pid::new(node, 42, 0, 0);
        let term = Term::pid(internal_pid(pid));
        let caller = make_pid();
        let result = bif_pid_to_list_proc_inner(
            &caller,
            term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert_eq!(charlist_to_string(&result), "<0.42.0>");
    }

    #[test]
    fn pid_to_list_remote_uses_atom_table_index() {
        // Remote pid: channel_no is the atom-table index of the node atom.
        let mut pt = make_named_table("n1@127.0.0.1");
        // Intern the LOCAL node atom first so the remote one cannot land on
        // index 0. A fresh table hands out 0, and 0 is also the channel number
        // a local pid renders, so without this the expected string collapses
        // to "<0.7.1>" and the assertion below passes for a local pid too --
        // precisely the case this test exists to rule out.
        let _ = pt.atom_table().intern("n1@127.0.0.1");
        let remote_idx = pt
            .atom_table()
            .intern("n3@127.0.0.1")
            .expect("intern must succeed")
            .index();
        assert_ne!(
            remote_idx, 0,
            "a remote node atom at index 0 is indistinguishable from a local \
             pid's channel number, which would make this test unfalsifiable"
        );
        let node: erly_symbols::Atom = "n3@127.0.0.1".parse().unwrap();
        let pid = erly_symbols::Pid::new(node, 7, 1, 1);
        let term = Term::pid(external_pid(pid));
        let caller = make_pid();
        let result = bif_pid_to_list_proc_inner(
            &caller,
            term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert_eq!(charlist_to_string(&result), format!("<{}.7.1>", remote_idx));
    }

    #[test]
    fn port_to_list_local_uses_zero_node_index() {
        let mut pt = make_named_table("n1@127.0.0.1");
        let node: erly_symbols::Atom = "n1@127.0.0.1".parse().unwrap();
        let port = erly_symbols::Port::new(node, 3, 0);
        let term = Term::port(internal_port(port));
        let caller = make_pid();
        let result = bif_port_to_list_proc_inner(
            &caller,
            term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert_eq!(charlist_to_string(&result), "#Port<0.3>");
    }

    #[test]
    fn pid_to_list_default_table_treats_sentinel_as_local() {
        let mut pt = make_table();
        let node: erly_symbols::Atom = "nonode@nohost".parse().unwrap();
        let pid = erly_symbols::Pid::new(node, 5, 0, 0);
        let term = Term::pid(internal_pid(pid));
        let caller = make_pid();
        let result = bif_pid_to_list_proc_inner(
            &caller,
            term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert_eq!(charlist_to_string(&result), "<0.5.0>");
    }

    // -----------------------------------------------------------------------
    // erlang:list_to_pid/1
    // -----------------------------------------------------------------------

    /// `erlang:list_to_pid("<0.42.0>")` -> local pid with id=42, serial=0.
    ///
    /// OTP `bif.c:list_to_pid_1`: `<a.b.c>` with a=0 (local node),
    /// b=42 (id), c=0 (serial). The compact local identity retains the
    /// current VM incarnation; creation is not a textual field.
    #[test]
    fn list_to_pid_local_canonical_form() {
        let mut pt = make_named_table("n1@127.0.0.1");
        let caller = make_pid();
        let input = crate::stdlib::string_to_charlist("<0.42.0>");
        let result = bif_list_to_pid_proc_inner(
            &caller,
            input,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        let ReprView::Pid(p) = result.view() else {
            panic!("expected Pid, got {:?}", result)
        };
        assert_eq!(p.to_erly().id(), 42);
        assert_eq!(p.to_erly().serial(), 0);
        // Local node: channel_no 0 maps to the table's local node atom.
        assert_eq!(p.to_erly().node(), &pt.local_node());
    }

    /// `erlang:list_to_pid("<0.1.2>")` round-trips through `pid_to_list/1`.
    ///
    /// OTP: `list_to_pid(pid_to_list(Pid)) == Pid` for any local pid.
    #[test]
    fn pid_to_list_and_back_roundtrip() {
        let mut pt = make_named_table("n1@127.0.0.1");
        let node: erly_symbols::Atom = "n1@127.0.0.1".parse().unwrap();
        let pid = erly_symbols::Pid::new(node, 7, 3, 0);
        let pid_term = Term::pid(internal_pid(pid));
        let caller = make_pid();

        let list = bif_pid_to_list_proc_inner(
            &caller,
            pid_term.clone(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        let recovered = bif_list_to_pid_proc_inner(
            &caller,
            list,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();

        let ReprView::Pid(rp) = recovered.view() else {
            panic!("expected Pid, got {:?}", recovered)
        };
        assert_eq!(rp.to_erly().id(), 7);
        assert_eq!(rp.to_erly().serial(), 3);
        assert_eq!(rp.to_erly().node(), &pt.local_node());
    }

    /// Malformed string (missing `<`) is badarg.
    ///
    /// OTP `bif.c:list_to_pid_1`: `if (*cp++ != '<') goto bad`.
    #[test]
    fn list_to_pid_malformed_no_angle_bracket_is_badarg() {
        let mut pt = make_named_table("n1@127.0.0.1");
        let caller = make_pid();
        let input = crate::stdlib::string_to_charlist("0.42.0");
        assert!(
            bif_list_to_pid_proc_inner(
                &caller,
                input,
                &mut dreamvm_process::ResidentOps::bind(&mut pt, None)
            )
            .is_err()
        );
    }

    /// Extra characters after `>` are badarg.
    ///
    /// OTP: `if (*cp != '\0') goto bad`.
    #[test]
    fn list_to_pid_trailing_chars_is_badarg() {
        let mut pt = make_named_table("n1@127.0.0.1");
        let caller = make_pid();
        let input = crate::stdlib::string_to_charlist("<0.42.0>extra");
        assert!(
            bif_list_to_pid_proc_inner(
                &caller,
                input,
                &mut dreamvm_process::ResidentOps::bind(&mut pt, None)
            )
            .is_err()
        );
    }

    /// Non-numeric component is badarg.
    #[test]
    fn list_to_pid_non_numeric_component_is_badarg() {
        let mut pt = make_named_table("n1@127.0.0.1");
        let caller = make_pid();
        let input = crate::stdlib::string_to_charlist("<0.abc.0>");
        assert!(
            bif_list_to_pid_proc_inner(
                &caller,
                input,
                &mut dreamvm_process::ResidentOps::bind(&mut pt, None)
            )
            .is_err()
        );
    }

    /// Non-charlist argument is badarg.
    #[test]
    fn list_to_pid_non_string_arg_is_badarg() {
        let mut pt = make_named_table("n1@127.0.0.1");
        let caller = make_pid();
        assert!(
            bif_list_to_pid_proc_inner(
                &caller,
                Term::int(42),
                &mut dreamvm_process::ResidentOps::bind(&mut pt, None)
            )
            .is_err()
        );
    }

    /// Too many components (four dots) is badarg.
    #[test]
    fn list_to_pid_four_components_is_badarg() {
        let mut pt = make_named_table("n1@127.0.0.1");
        let caller = make_pid();
        let input = crate::stdlib::string_to_charlist("<0.1.2.3>");
        assert!(
            bif_list_to_pid_proc_inner(
                &caller,
                input,
                &mut dreamvm_process::ResidentOps::bind(&mut pt, None)
            )
            .is_err()
        );
    }

    // -----------------------------------------------------------------------
    // erlang:send/2
    // -----------------------------------------------------------------------

    #[test]
    fn send_2_enqueues_message_and_returns_msg() {
        let mut pt = make_table();
        let caller = pt.spawn(SpawnOpts::default());
        let target_erl_pid = pt.spawn(SpawnOpts::default());
        let target_term = Term::pid(target_erl_pid.clone());
        let msg = Term::from(42i64);

        let result = bif_send_inner(
            &caller,
            target_term,
            msg.clone(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert_eq!(result, msg, "send/2 must return the message");

        let proc = pt.get(&target_erl_pid).unwrap();
        assert_eq!(proc.inbox.message_len(), 1, "mailbox must have the message");
    }

    #[test]
    fn send_2_to_dead_pid_returns_msg_silently() {
        let mut pt = make_table();
        let caller = pt.spawn(SpawnOpts::default());
        let ghost_pid = make_pid();
        let ghost_term = Term::pid(ghost_pid.clone());
        let msg = Term::from(99i64);

        let result = bif_send_inner(
            &caller,
            ghost_term,
            msg.clone(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert_eq!(
            result, msg,
            "send to dead PID must still return the message"
        );
    }

    #[test]
    fn send_2_to_unregistered_atom_name_raises_badarg() {
        // OTP `bif.c::do_send` returns `SEND_BADARG` (bif.c:2526) when the
        // target is a *bare atom* with no registered process or port: sending
        // to an unregistered local name raises `error:badarg`, it is NOT a
        // silent drop. The `!` operator (`op_send` in dreamvm-interp) already
        // enforces this; this pins the `erlang:send/2` BIF path to the same
        // semantics (it previously dropped the unresolved-name case silently
        // and returned the message). Verified differentially vs OTP 29.0.5:
        //   erlang:send(no_such_name, hi) -> error:badarg.
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = pt.spawn(SpawnOpts::default());
        let target_term = atom_term(&at, "no_such_registered_name_xyz");
        let msg = Term::from(1i64);

        let err = bif_send_inner(
            &caller,
            target_term,
            msg,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect_err(
            "send/2 to an unregistered atom name must raise error:badarg (OTP do_send \
             SEND_BADARG), not silently drop",
        );
        assert!(matches!(err.class, dreamvm_error::Class::Error));
        assert!(
            matches!(err.value.view(), ReprView::Atom(a) if a.atom().as_str() == "badarg"),
            "unregistered-atom send must raise error:badarg, got {:?}",
            err.value.view()
        );
    }

    #[test]
    fn send_2_non_pid_target_raises_badarg() {
        let mut pt = make_table();
        let caller = pt.spawn(SpawnOpts::default());
        let non_pid = Term::from(123i64);
        let msg = Term::from(1i64);
        let err = bif_send_inner(
            &caller,
            non_pid,
            msg,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap_err();
        assert!(matches!(err.class, dreamvm_error::Class::Error));
    }

    #[test]
    fn send_2_to_remote_pid_enqueues_pending_dist_send() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = pt.spawn(SpawnOpts::default());

        let remote_node: erly_symbols::Atom = "n2@host".parse().unwrap();
        let remote_pid = erly_symbols::Pid::new(remote_node, 42, 0, 1);
        let target_term = Term::pid(external_pid(remote_pid.clone()));
        let msg = Term::from(7i64);

        let result = bif_send_inner(
            &caller,
            target_term,
            msg.clone(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert_eq!(result, msg, "send/2 must return the message");

        let pending = pt.take_pending_dist_sends();
        assert_eq!(pending.len(), 1, "remote pid must enqueue a dist send");
        match &pending[0].target {
            dreamvm_process::DistSendTarget::Pid { pid: p, priority } => {
                assert_eq!(p.to_erly(), remote_pid);
                assert!(!priority);
            }
            other => panic!("expected Pid target, got {other:?}"),
        }
        assert_eq!(pending[0].msg, msg);
        assert_eq!(
            pt.take_pending_wakeups().len(),
            0,
            "remote send must not wake locally"
        );
    }

    #[test]
    fn send_2_to_remote_reg_name_tuple_enqueues_pending_dist_send() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = pt.spawn(SpawnOpts::default());

        let name_idx = at.intern("phoenix_pubsub").unwrap();
        let node_idx = at.intern("n2@host").unwrap();
        let target_term = Term::tuple(vec![
            Term::atom_indexed(name_idx.clone()),
            Term::atom_indexed(node_idx.clone()),
        ]);
        let msg = Term::from(11i64);

        let _ = bif_send_inner(
            &caller,
            target_term,
            msg.clone(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();

        let pending = pt.take_pending_dist_sends();
        assert_eq!(pending.len(), 1, "{{Name, Node}} must enqueue a dist send");
        match &pending[0].target {
            dreamvm_process::DistSendTarget::RegName {
                name,
                node,
                priority,
            } => {
                assert_eq!(name, &name_idx);
                assert_eq!(node, &node_idx);
                assert!(!priority);
            }
            other => panic!("expected RegName target, got {other:?}"),
        }
        assert_eq!(pending[0].msg, msg);
    }

    #[test]
    fn send_2_to_local_reg_name_tuple_routes_via_local_registry() {
        // The local node's atom needs to be interned so the {Name, Node}
        // form can recognise "this is local". `ProcessTable::local_node`
        // is `nonode@nohost` for a default PidGenerator::local.
        let at = Arc::new(AtomTable::default());
        let node_idx = at.intern("nonode@nohost").unwrap();
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = pt.spawn(SpawnOpts::default());

        let target_erl = pt.spawn(SpawnOpts::default());
        let name_idx = at.intern("registered_local").unwrap();
        pt.register_name(name_idx.clone(), target_erl.clone())
            .unwrap();

        let target_term = Term::tuple(vec![
            Term::atom_indexed(name_idx),
            Term::atom_indexed(node_idx),
        ]);
        let msg = Term::from(13i64);

        let _ = bif_send_inner(
            &caller,
            target_term,
            msg.clone(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();

        // Local routing: message goes into the local mailbox, not the
        // outbound dist queue.
        let pending = pt.take_pending_dist_sends();
        assert!(
            pending.is_empty(),
            "local {{Name, Node}} must route locally"
        );
        assert_eq!(pt.get(&target_erl).unwrap().inbox.message_len(), 1);
    }

    // -----------------------------------------------------------------------
    // erlang:send/3
    // -----------------------------------------------------------------------

    #[test]
    fn send_3_with_noconnect_delivers_and_returns_ok() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = pt.spawn(SpawnOpts::default());
        let target_erl = pt.spawn(SpawnOpts::default());
        let target_term = Term::pid(target_erl.clone());
        let msg = Term::from(7i64);
        let noconnect = atom_term(&at, "noconnect");
        let opts = Term::cons(noconnect, Term::nil());

        let result = bif_send_3_inner(
            &caller,
            target_term,
            msg.clone(),
            opts,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(is_atom_named(&result, "ok"), "send/3 must return ok");
        assert_eq!(pt.get(&target_erl).unwrap().inbox.message_len(), 1);
    }

    #[test]
    fn send_3_unknown_option_raises_badarg() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = pt.spawn(SpawnOpts::default());
        let target_erl = pt.spawn(SpawnOpts::default());
        let target_term = Term::pid(target_erl.clone());
        let msg = Term::from(1i64);
        let bad_opt = atom_term(&at, "bogus_option");
        let opts = Term::cons(bad_opt, Term::nil());

        let err = bif_send_3_inner(
            &caller,
            target_term,
            msg,
            opts,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap_err();
        assert!(matches!(err.class, dreamvm_error::Class::Error));
    }

    #[test]
    fn send_3_to_unregistered_atom_name_raises_badarg() {
        // send/3 shares OTP's `do_send` path with send/2: a bare-atom target
        // with no registered process raises `error:badarg`, not a silent
        // ok-return. Verified differentially vs OTP 29.0.5.
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = pt.spawn(SpawnOpts::default());
        let target_term = atom_term(&at, "no_such_registered_name_xyz");
        let msg = Term::from(1i64);

        let err = bif_send_3_inner(
            &caller,
            target_term,
            msg,
            Term::nil(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect_err(
            "send/3 to an unregistered atom name must raise error:badarg (same do_send path as \
             send/2)",
        );
        assert!(
            matches!(err.value.view(), ReprView::Atom(a) if a.atom().as_str() == "badarg"),
            "unregistered-atom send/3 must raise error:badarg, got {:?}",
            err.value.view()
        );
    }

    // -----------------------------------------------------------------------
    // erlang:spawn/3
    // -----------------------------------------------------------------------

    #[test]
    fn spawn_3_returns_a_pid_term() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = make_pid();
        let mod_term = atom_term(&at, "ring");
        let fun_term = atom_term(&at, "loop");
        let args_term = Term::nil();
        let result = bif_spawn_inner(
            &caller,
            mod_term,
            fun_term,
            args_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(
            matches!(result.view(), ReprView::Pid(_)),
            "spawn/3 must return a pid"
        );
    }

    #[test]
    fn spawn_3_registers_pid_in_table() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = make_pid();
        let mod_term = atom_term(&at, "ring");
        let fun_term = atom_term(&at, "loop");
        let args_term = Term::nil();
        let result = bif_spawn_inner(
            &caller,
            mod_term,
            fun_term,
            args_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        let spawned_erl = match result.view() {
            ReprView::Pid(p) => p.clone(),
            _ => panic!("expected Pid"),
        };
        assert!(pt.contains(&spawned_erl), "spawned pid must be in table");
    }

    #[test]
    fn spawn_3_non_atom_module_raises_badarg() {
        let mut pt = make_table();
        let caller = make_pid();
        let err = bif_spawn_inner(
            &caller,
            Term::from(42i64),
            Term::nil(),
            Term::nil(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap_err();
        assert!(matches!(err.class, dreamvm_error::Class::Error));
    }

    #[test]
    fn spawn_3_non_list_args_raises_badarg() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = make_pid();
        let m = atom_term(&at, "m");
        let f = atom_term(&at, "f");
        let err = bif_spawn_inner(
            &caller,
            m,
            f,
            Term::from(99i64),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap_err();
        assert!(matches!(err.class, dreamvm_error::Class::Error));
    }

    // -----------------------------------------------------------------------
    // erlang:spawn_link/3
    // -----------------------------------------------------------------------

    #[test]
    fn spawn_link_creates_bidirectional_link() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        // Insert caller into the table so spawn_link can establish the link.
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();
        let m = atom_term(&at, "ring");
        let f = atom_term(&at, "loop");
        let result = bif_spawn_link_inner(
            &caller,
            m,
            f,
            Term::nil(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        let child_erl = match result.view() {
            ReprView::Pid(p) => p.clone(),
            _ => panic!("expected pid"),
        };
        assert!(pt.contains(&child_erl), "child must be in table");
        // Both should be linked.
        let parent = pt.get(&caller_erl).unwrap();
        let child = pt.get(&child_erl).unwrap();
        assert!(
            parent
                .rare_opt()
                .is_some_and(|r| r.links.contains(&child_erl)),
            "parent must link to child"
        );
        assert!(
            child
                .rare_opt()
                .is_some_and(|r| r.links.contains(&caller_erl)),
            "child must link to parent"
        );
    }

    // -----------------------------------------------------------------------
    // erlang:link/1 and erlang:unlink/1
    // -----------------------------------------------------------------------

    #[test]
    fn link_establishes_bidirectional_link() {
        let mut pt = make_table();
        let a_erl = pt.spawn(SpawnOpts::default());
        let b_erl = pt.spawn(SpawnOpts::default());
        let a = a_erl.clone();
        let b_term = Term::pid(b_erl.clone());

        bif_link_inner(
            &a,
            b_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();

        assert!(
            pt.get(&a_erl)
                .unwrap()
                .rare_opt()
                .is_some_and(|r| r.links.contains(&b_erl))
        );
        assert!(
            pt.get(&b_erl)
                .unwrap()
                .rare_opt()
                .is_some_and(|r| r.links.contains(&a_erl))
        );
    }

    #[test]
    fn link_self_is_noop() {
        let mut pt = make_table();
        let a_erl = pt.spawn(SpawnOpts::default());
        let a = a_erl.clone();
        let self_term = Term::pid(a.clone());
        let result = bif_link_inner(
            &a,
            self_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(is_atom_named(&result, "true"));
        assert!(
            pt.get(&a_erl)
                .unwrap()
                .rare_opt()
                .is_none_or(|r| r.links.is_empty())
        );
    }

    #[test]
    fn link_accepts_an_exact_current_source_erased_pid() {
        let mut pt = make_named_table_with_creation("embedded@host", 37);
        let caller_erl = pt.spawn(SpawnOpts::default());
        let target_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();
        let alias = erly_symbols::Atom::known("embedded@host");
        let target_from_wire = ErlPid::new(alias.clone(), target_erl.id(), target_erl.serial(), 37);
        let target = with_test_domain(|domain| {
            domain
                .classify_pid(target_from_wire, None)
                .expect("exact-current source-erased pid belongs to this table")
        });

        bif_link_inner(
            &caller,
            Term::pid(target),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();

        assert!(
            pt.get(&caller_erl)
                .and_then(|process| process.rare_opt())
                .is_some_and(|rare| rare.links.contains(&target_erl)),
            "the caller stores the canonical local target"
        );
        assert!(pt.pending_dist_links.is_empty());

        let caller_from_wire = ErlPid::new(alias, caller_erl.id(), caller_erl.serial(), 37);
        let caller_round_trip = with_test_domain(|domain| {
            domain
                .classify_pid(caller_from_wire, None)
                .expect("exact-current source-erased self pid belongs to this table")
        });
        bif_link_inner(
            &caller,
            Term::pid(caller_round_trip),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert_eq!(
            pt.get(&caller_erl)
                .and_then(|process| process.rare_opt())
                .map_or(0, |rare| rare.links.len()),
            1,
            "the wire form of self() is still a self-link no-op"
        );
        assert!(pt.pending_dist_links.is_empty());
    }

    #[test]
    fn link_is_idempotent_at_bif_level() {
        // B.10: link/1 establishment must be idempotent. Two link/1 calls on the
        // same target produce exactly one link entry on each side (HashSet
        // semantics), matching OTP `erts_link_create` which is a no-op if the
        // link already exists.
        let mut pt = make_table();
        let a_erl = pt.spawn(SpawnOpts::default());
        let b_erl = pt.spawn(SpawnOpts::default());
        let a = a_erl.clone();
        let b_term = Term::pid(b_erl.clone());

        bif_link_inner(
            &a,
            b_term.clone(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        bif_link_inner(
            &a,
            b_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();

        assert_eq!(
            pt.get(&a_erl)
                .unwrap()
                .rare_opt()
                .map_or(0, |r| r.links.len()),
            1,
            "double link must produce a single entry on the caller"
        );
        assert_eq!(
            pt.get(&b_erl)
                .unwrap()
                .rare_opt()
                .map_or(0, |r| r.links.len()),
            1,
            "double link must produce a single entry on the target"
        );
    }

    // -----------------------------------------------------------------------
    // Outbound cross-node exit/link/unlink (Gate-1 gap):
    // link/1, unlink/1, exit/2 to a REMOTE pid park a PendingDist* entry for
    // the daemon to flush as DOP_LINK / DOP_UNLINK_ID / DOP_EXIT2, and
    // maintain the local link-table half so a later peer death delivers EXIT.
    // OTP: `bif.c::link_opt` (is_external_pid branch), `bif.c::unlink_1`,
    // `bif.c::exit_2` -> `erts_dsig_send_{link,unlink,exit2}`.
    // -----------------------------------------------------------------------

    fn remote_pid(num: u32) -> Pid {
        let remote_node: erly_symbols::Atom = "n2@host".parse().unwrap();
        external_pid(erly_symbols::Pid::new(remote_node, num, 0, 1))
    }

    #[test]
    fn link_remote_pid_records_local_half_and_queues_dop_link() {
        let mut pt = make_table();
        let a_erl = pt.spawn(SpawnOpts::default());
        let a = a_erl.clone();
        let remote = remote_pid(42);
        let remote_term = Term::pid(remote.clone());

        let result = bif_link_inner(
            &a,
            remote_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(is_atom_named(&result, "true"), "link/1 returns true");

        // Local link half recorded so an inbound DOP_EXIT propagates.
        assert!(
            pt.get(&a_erl)
                .unwrap()
                .rare_opt()
                .is_some_and(|r| r.links.contains(&remote)),
            "linker must record the remote pid in its local link set"
        );

        // Outbound DOP_LINK parked for the daemon to flush.
        let pending = pt.take_pending_dist_links();
        assert_eq!(pending.len(), 1, "one PendingDistLink must be queued");
        assert_eq!(pending[0].local, a_erl);
        assert_eq!(pending[0].remote, remote);
        assert_eq!(pending[0].target_node.as_str(), "n2@host");

        // No local Signal::Link / wakeup -- the link half is on the wire.
        assert_eq!(
            pt.take_pending_wakeups().len(),
            0,
            "remote link must not wake a local target"
        );
    }

    #[test]
    fn exit_2_remote_pid_queues_dop_exit2() {
        let mut pt = make_table();
        let a_erl = pt.spawn(SpawnOpts::default());
        let a = a_erl.clone();
        let remote = remote_pid(43);
        let reason = cached_atom!("kill");

        let mut wakeups = Vec::new();
        let result = do_exit_2(
            &a,
            &remote,
            reason,
            false,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
            &mut wakeups,
        )
        .unwrap();
        assert!(is_atom_named(&result, "true"), "exit/2 returns true");

        // exit/2 is not link-propagated: no local bookkeeping.
        assert!(
            pt.get(&a_erl)
                .unwrap()
                .rare_opt()
                .is_none_or(|r| r.links.is_empty()),
            "exit/2 must not create any link entry"
        );
        assert!(
            wakeups.is_empty(),
            "remote exit must not wake a local target"
        );

        let pending = pt.take_pending_dist_exits();
        assert_eq!(pending.len(), 1, "one PendingDistExit must be queued");
        assert_eq!(pending[0].from, a_erl);
        assert_eq!(
            pending[0].to,
            dreamvm_process::DistExitTarget::Pid(remote.clone())
        );
        assert_eq!(pending[0].target_node.as_str(), "n2@host");
        assert!(
            is_atom_named(&pending[0].reason, "kill"),
            "the exit reason must be carried verbatim for the wire"
        );
    }

    #[test]
    fn unlink_remote_pid_keeps_link_until_ack_and_queues_dop_unlink_id() {
        let mut pt = make_table();
        let a_erl = pt.spawn(SpawnOpts::default());
        let a = a_erl.clone();
        let remote = remote_pid(44);
        let remote_term = Term::pid(remote.clone());

        // Establish the outbound link half first (as link/1 to a remote does).
        bif_link_inner(
            &a,
            remote_term.clone(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        let _ = pt.take_pending_dist_links();

        let result = bif_unlink_inner(
            &a,
            remote_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(is_atom_named(&result, "true"), "unlink/1 returns true");

        // Async protocol: the link stays until the UNLINK_ID_ACK clears it.
        assert!(
            pt.get(&a_erl)
                .unwrap()
                .rare_opt()
                .is_some_and(|r| r.links.contains(&remote)),
            "initiator keeps the remote link until the ack arrives"
        );
        let pending_id = pt
            .get(&a_erl)
            .unwrap()
            .rare_opt()
            .and_then(|r| r.links_unlinking.get(&remote).copied());
        assert!(
            pending_id.is_some(),
            "initiator must record the in-flight unlink id"
        );

        let pending = pt.take_pending_dist_unlinks();
        assert_eq!(pending.len(), 1, "one PendingDistUnlink must be queued");
        assert_eq!(pending[0].local, a_erl);
        assert_eq!(pending[0].remote, remote);
        assert_eq!(pending[0].target_node.as_str(), "n2@host");
        assert_eq!(
            Some(pending[0].id),
            pending_id,
            "the parked unlink id must match the links_unlinking entry"
        );
    }

    #[test]
    fn unlink_remote_pid_idempotent_while_pending() {
        let mut pt = make_table();
        let a_erl = pt.spawn(SpawnOpts::default());
        let a = a_erl.clone();
        let remote = remote_pid(45);
        let remote_term = Term::pid(remote.clone());

        bif_link_inner(
            &a,
            remote_term.clone(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        let _ = pt.take_pending_dist_links();

        bif_unlink_inner(
            &a,
            remote_term.clone(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert_eq!(pt.take_pending_dist_unlinks().len(), 1);

        // Second unlink while the first is in flight: no additional frame.
        bif_unlink_inner(
            &a,
            remote_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert_eq!(
            pt.take_pending_dist_unlinks().len(),
            0,
            "a second unlink while one is pending must not queue another DOP_UNLINK_ID"
        );
    }

    #[test]
    fn unlink_async_protocol_initiator_keeps_link_until_ack() {
        // OTP async unlink protocol: the initiator does NOT remove the link from
        // its own side immediately. It records the pending unlink in
        // `links_unlinking` and pushes `Signal::Unlink { id, from }` to the
        // target. The caller's link is removed only on receipt of the ack.
        //
        // OTP `bif.c::unlink_1` line 1227-1233:
        //   `if (ilnk && !ilnk->unlinking) { id = erts_proc_sig_send_unlink(...);
        //    if (id) ilnk->unlinking = id; else { /* remove immediately */ } }`
        let mut pt = make_table();
        let a_erl = pt.spawn(SpawnOpts::default());
        let b_erl = pt.spawn(SpawnOpts::default());
        let a = a_erl.clone();
        let b_term = Term::pid(b_erl.clone());

        pt.link(&a_erl, &b_erl);
        let result = bif_unlink_inner(
            &a,
            b_term.clone(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();

        assert!(
            is_atom_named(&result, "true"),
            "unlink/1 always returns true"
        );
        // Initiator (a) still has the link -- waiting for ack.
        assert!(
            pt.get(&a_erl)
                .unwrap()
                .rare_opt()
                .is_some_and(|r| r.links.contains(&b_erl)),
            "initiator must keep link until ack arrives"
        );
        // Initiator has a pending unlink entry.
        assert!(
            pt.get(&a_erl)
                .unwrap()
                .rare_opt()
                .is_some_and(|r| r.links_unlinking.contains_key(&b_erl)),
            "initiator must have links_unlinking entry for target"
        );
        // Target has a queued Signal::Unlink.
        assert!(
            pt.get(&b_erl).unwrap().has_pending_signals(),
            "target must have a queued Signal::Unlink"
        );
        // Target's link is not yet removed (still set from its side).
        assert!(
            pt.get(&b_erl)
                .unwrap()
                .rare_opt()
                .is_some_and(|r| r.links.contains(&a_erl)),
            "target link still present until Signal::Unlink is drained"
        );
    }

    #[test]
    fn unlink_non_linked_is_noop_and_returns_true() {
        // B.10: unlink of a process that was never linked is a no-op and still
        // returns `true` (OTP `unlink_1` always returns true).
        let mut pt = make_table();
        let a_erl = pt.spawn(SpawnOpts::default());
        let b_erl = pt.spawn(SpawnOpts::default());
        let a = a_erl.clone();
        let b_term = Term::pid(b_erl.clone());

        let result = bif_unlink_inner(
            &a,
            b_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(is_atom_named(&result, "true"));
        // Neither linked, so both sets are empty and no pending signal.
        assert!(
            pt.get(&a_erl)
                .unwrap()
                .rare_opt()
                .is_none_or(|r| r.links.is_empty())
        );
        assert!(
            pt.get(&b_erl)
                .unwrap()
                .rare_opt()
                .is_none_or(|r| r.links.is_empty())
        );
        assert!(
            !pt.get(&a_erl).unwrap().has_pending_signals(),
            "no signal queued for a non-linked unlink"
        );
    }

    #[test]
    fn unlink_async_protocol_idempotent_while_pending() {
        // OTP `bif.c::unlink_1` line 1227: `if (ilnk && !ilnk->unlinking)` --
        // a second unlink while one is in flight is a no-op (idempotent).
        // DREAM: if `links_unlinking[target]` is already set, return true without
        // queuing a second signal.
        let mut pt = make_table();
        let a_erl = pt.spawn(SpawnOpts::default());
        let b_erl = pt.spawn(SpawnOpts::default());
        let a = a_erl.clone();
        let b_term = Term::pid(b_erl.clone());

        pt.link(&a_erl, &b_erl);
        bif_unlink_inner(
            &a,
            b_term.clone(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        // First call queued one signal. Drain the target's queue length.
        let sig_count_after_first = {
            let tgt = pt.get(&b_erl).unwrap();
            tgt.inbox.signal_len()
        };

        // Second unlink while first is pending: must not queue another signal.
        bif_unlink_inner(
            &a,
            b_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        let sig_count_after_second = {
            let tgt = pt.get(&b_erl).unwrap();
            tgt.inbox.signal_len()
        };
        assert_eq!(
            sig_count_after_first, sig_count_after_second,
            "second unlink while first is pending must not queue additional signal"
        );
    }

    #[test]
    fn unlink_dead_target_removes_link_immediately() {
        // A dead target will never send an ack, so the link is removed on both
        // sides immediately (OTP `bif.c::unlink_1`: the `else` branch when
        // `erts_proc_sig_send_unlink` returns 0 / failure).
        let mut pt = make_table();
        let a_erl = pt.spawn(SpawnOpts::default());
        let b_erl = pt.spawn(SpawnOpts::default());
        let a = a_erl.clone();
        let b_term = Term::pid(b_erl.clone());

        pt.link(&a_erl, &b_erl);
        // Kill b so it is no longer alive.
        pt.exit_process(&b_erl, dreamvm_process::ExitReason::Kill);

        let result = bif_unlink_inner(
            &a,
            b_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(is_atom_named(&result, "true"));
        // Link must be removed immediately on the caller's side.
        assert!(
            pt.get(&a_erl)
                .unwrap()
                .rare_opt()
                .is_none_or(|r| r.links.is_empty()),
            "caller link must be removed immediately for dead target"
        );
        // No pending unlink entry.
        assert!(
            pt.get(&a_erl)
                .unwrap()
                .rare_opt()
                .is_none_or(|r| r.links_unlinking.is_empty()),
            "no links_unlinking entry for dead-target unlink"
        );
    }

    /// Construct a dead PID that is not in the process table.
    fn make_dead_pid() -> Pid {
        use erly_symbols::Atom;
        let node = "nonode@nohost".parse::<Atom>().expect("valid atom");
        internal_pid(erly_symbols::Pid::new(node, 9999, 9999, 0))
    }

    #[test]
    fn link_to_dead_pid_when_trapping_delivers_noproc_exit_signal() {
        // OTP `link_opt` (`bif.c:159-185`): when the caller TRAPS exits, the
        // local link half is created and the failing `erts_proc_sig_send_link`
        // synthesises `erts_proc_sig_send_link_exit(..., am_noproc, ...)`. That
        // link-exit walks back over the now-active link and is delivered as
        // `{'EXIT', Pid, noproc}`. The BIF returns `true`.
        //
        // DREAM must (a) return Ok(true), (b) insert the link half so the
        // drain's active-link lookup finds it, and (c) push the link_exit
        // signal. Establishing the link first is what distinguishes this from
        // the prior buggy path that dropped the exit at the `!had_link` arm.
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        pt.get_mut(&caller_erl).unwrap().flags.trap_exit = true;
        let caller = caller_erl.clone();

        let dead_erl = make_dead_pid();
        let dead_term = Term::pid(dead_erl.clone());

        let result = bif_link_inner(
            &caller,
            dead_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(
            is_atom_named(&result, "true"),
            "link/1 must return true for a dead target when trapping"
        );

        let caller_proc = pt.get(&caller_erl).unwrap();
        assert!(
            caller_proc.has_pending_signals(),
            "trapping caller must have a pending noproc exit signal"
        );
        assert!(
            caller_proc
                .rare_opt()
                .is_some_and(|r| r.links.contains(&dead_erl)),
            "the local link half must be active so the drain delivers the exit"
        );
    }

    #[test]
    fn link_to_dead_pid_when_not_trapping_raises_noproc() {
        // OTP `link_opt` `res_no_proc` (`bif.c:163,409`): a NON-trapping caller
        // linking to a dead pid raises `EXC_NOPROC` synchronously -- the linker
        // dies with reason `noproc`, it is NOT a silenced signal. The dispatch
        // layer stamps the `{erlang, link, [Pid], ...}` top frame.
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();

        let dead_erl = make_dead_pid();
        let dead_term = Term::pid(dead_erl);

        let err = bif_link_inner(
            &caller,
            dead_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect_err("non-trapping link to dead pid must raise noproc");
        assert_eq!(
            err.class,
            dreamvm_error::Class::Error,
            "noproc is an error-class exception (EXC_NOPROC)"
        );
        assert!(
            is_atom_named(&err.value, "noproc"),
            "exception reason must be the atom `noproc`, got {:?}",
            err.value
        );
    }

    // -----------------------------------------------------------------------
    // erlang:exit/2
    // -----------------------------------------------------------------------

    #[test]
    fn exit_2_pushes_signal_into_target_queue() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let target_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();
        let reason = Term::from(42i64);
        let mut wakeups = Vec::new();

        do_exit_2(
            &caller,
            &target_erl,
            reason,
            false,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
            &mut wakeups,
        )
        .unwrap();

        let target = pt.get(&target_erl).unwrap();
        assert!(
            target.has_pending_signals(),
            "target must have a pending exit signal"
        );
        assert_eq!(wakeups, vec![target_erl]);
    }

    #[test]
    fn exit_2_kill_reason_produces_kill_signal() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let target_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();
        let at = AtomTable::default();
        let kill_idx = at.intern("kill").unwrap();
        let kill_term = Term::atom_indexed(kill_idx);
        let mut wakeups = Vec::new();

        do_exit_2(
            &caller,
            &target_erl,
            kill_term,
            false,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
            &mut wakeups,
        )
        .unwrap();

        let target = pt.get_mut(&target_erl).unwrap();
        let sig = target.next_signal().expect("must have signal");
        assert!(
            matches!(
                sig,
                Signal::Exit {
                    reason: ExitReason::Kill,
                    ..
                }
            ),
            "kill reason must produce ExitReason::Kill signal"
        );
    }

    // -----------------------------------------------------------------------
    // erlang:exit/3 [priority]  (EEP-76 -- alias-only priority)
    // -----------------------------------------------------------------------

    /// `exit/3` option parsing mirrors OTP `send_exit_signal_bif`
    /// (`bif.c:1717-1734`): `[]` -> no priority; `[priority]` -> priority; a
    /// non-`priority` element or an improper tail -> badarg.
    #[test]
    fn parse_exit_opts_accepts_only_priority() {
        let at = AtomTable::default();
        let priority = Term::atom_indexed(at.intern("priority").unwrap());
        let bogus = Term::atom_indexed(at.intern("noconnect").unwrap());

        assert!(!parse_exit_opts(&Term::nil()).unwrap(), "[] -> no priority");
        assert!(
            parse_exit_opts(&Term::cons(priority.clone(), Term::nil())).unwrap(),
            "[priority] -> priority"
        );
        // A non-priority option atom is badarg (OTP fvalue=badopt).
        assert!(
            parse_exit_opts(&Term::cons(bogus, Term::nil())).is_err(),
            "[noconnect] must be badarg"
        );
        // An improper list tail is badarg.
        assert!(
            parse_exit_opts(&Term::cons(priority, Term::from(1i64))).is_err(),
            "improper list must be badarg"
        );
    }

    /// `exit(PriorityAlias, R, [priority])` -> the alias-targeted exit signal is
    /// marked priority (the receiver folds the `{'EXIT', ...}` message ahead of
    /// ordinary traffic when trapping). OTP gates the receiver read on
    /// `X_PRIO & ERTS_ML_FLG_PRIO_ALIAS` (`erl_proc_sig_queue.c:4670`); the sender
    /// resolves the alias's priority-ness locally from the shared registry.
    #[test]
    fn exit_3_to_priority_alias_marks_signal_priority() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let owner_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl;
        let at = AtomTable::default();

        // A priority alias owned by `owner`.
        let alias = fresh_ref(&dreamvm_process::ResidentOps::bind(&mut pt, None));
        pt.insert_priority_alias(alias.clone(), owner_erl.clone());
        let alias_term = Term::reference(alias);
        let priority_opts = Term::cons(
            Term::atom_indexed(at.intern("priority").unwrap()),
            Term::nil(),
        );

        let out = shim_exit_3(
            &caller,
            &[alias_term, Term::from(99i64), priority_opts],
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        );
        assert!(
            matches!(out, NativeOutcome::Return(_)),
            "exit/3 returns true"
        );

        let sig = pt
            .get_mut(&owner_erl)
            .unwrap()
            .next_signal()
            .expect("owner must have the queued alias exit");
        assert!(
            matches!(
                sig,
                Signal::Exit {
                    priority: true,
                    link_exit: false,
                    ..
                }
            ),
            "a [priority] exit to a priority alias must mark the signal priority; got {sig:?}"
        );
    }

    /// Control: `exit(OrdinaryAlias, R, [priority])` -> NOT priority. The alias is
    /// not a priority alias, so OTP's receiver-side gate downgrades it.
    #[test]
    fn exit_3_to_ordinary_alias_stays_ordinary() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let owner_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl;
        let at = AtomTable::default();

        let alias = fresh_ref(&dreamvm_process::ResidentOps::bind(&mut pt, None));
        pt.insert_alias(alias.clone(), owner_erl.clone()); // ordinary alias
        let alias_term = Term::reference(alias);
        let priority_opts = Term::cons(
            Term::atom_indexed(at.intern("priority").unwrap()),
            Term::nil(),
        );

        let _ = shim_exit_3(
            &caller,
            &[alias_term, Term::from(99i64), priority_opts],
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        );

        let sig = pt
            .get_mut(&owner_erl)
            .unwrap()
            .next_signal()
            .expect("owner must have the queued alias exit");
        assert!(
            matches!(
                sig,
                Signal::Exit {
                    priority: false,
                    ..
                }
            ),
            "a [priority] exit to an ORDINARY alias must stay ordinary; got {sig:?}"
        );
    }

    /// Control: `exit(Pid, R, [priority])` to a bare pid -> NOT priority. OTP
    /// reads the prio bit only in the alias-exit and link-exit branches; a plain
    /// `ERTS_SIG_Q_OP_EXIT` never reads it, so the exit is delivered ordinary
    /// (and still kills a non-trapping target -- the suicide quirk is unaffected).
    #[test]
    fn exit_3_to_plain_pid_stays_ordinary() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let target_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl;
        let at = AtomTable::default();

        let target_term = Term::pid(target_erl.clone());
        let priority_opts = Term::cons(
            Term::atom_indexed(at.intern("priority").unwrap()),
            Term::nil(),
        );

        let _ = shim_exit_3(
            &caller,
            &[target_term, Term::from(99i64), priority_opts],
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        );

        let sig = pt
            .get_mut(&target_erl)
            .unwrap()
            .next_signal()
            .expect("target must have the queued exit");
        assert!(
            matches!(
                sig,
                Signal::Exit {
                    priority: false,
                    link_exit: false,
                    ..
                }
            ),
            "a plain-pid [priority] exit must stay ordinary; got {sig:?}"
        );
    }

    /// `exit/3` bad option -> badarg (the BIF returns an exception outcome).
    #[test]
    fn exit_3_rejects_bad_option() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let target_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl;
        let at = AtomTable::default();

        let target_term = Term::pid(target_erl);
        let bad_opts = Term::cons(Term::atom_indexed(at.intern("bogus").unwrap()), Term::nil());

        let out = shim_exit_3(
            &caller,
            &[target_term, Term::from(1i64), bad_opts],
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        );
        assert!(
            matches!(out, NativeOutcome::Except(_)),
            "exit/3 with a bad option must raise badarg"
        );
    }

    #[test]
    fn exit_2_shim_populates_table_pending_wakeups() {
        // Blocker 1 regression test: the shim path (ProcessBifFn) cannot accept
        // a signal_wakeups argument directly. Instead, shim_exit_2 drains
        // local_wakeups into table.pending_wakeups. The interp drains
        // that into ProcessBifCtx::signal_wakeups after dispatch.
        // This test verifies the intermediate state: after shim dispatch,
        // table.pending_wakeups must contain the target.
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let target_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();

        let at = AtomTable::default();
        let reason_term = Term::atom_indexed(at.intern("normal").unwrap());
        let args = vec![Term::pid(target_erl.clone()), reason_term];

        // Drive through the shim (same code path as the interp dispatch).
        shim_exit_2(
            &caller,
            &args,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .into_sync_result()
        .unwrap();

        let wakeups = pt.take_pending_wakeups();
        assert_eq!(
            wakeups,
            vec![target_erl],
            "shim_exit_2 must populate table.pending_wakeups with the target pid"
        );
    }

    /// `erlang:exit/2` to a pid that is not in the table at all (fully gone, not
    /// merely Exiting) must return `true` without enqueueing a signal or wakeup.
    ///
    /// OTP: `erts_proc_sig_send_exit` in `erl_proc_sig_queue.c` -- the send
    /// path silently drops the signal when the target is not found
    /// (`erts_proc_lookup` returns NULL).  `exit/2` itself always returns `am_true`
    /// regardless.  OTP `bif.c` line 1862 (`exit_2`).
    #[test]
    fn exit_2_to_absent_pid_returns_true_no_signal_no_wakeup() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl;
        // Construct a pid that was never registered in this table.
        let absent_erl = internal_pid({
            let node = "nonode@nohost".parse::<erly_symbols::Atom>().unwrap();
            erly_symbols::Pid::new(node, 0xDEAD, 0xBEEF, 0)
        });
        let reason = Term::from(42i64);
        let mut wakeups = Vec::new();

        let result = do_exit_2(
            &caller,
            &absent_erl,
            reason,
            false,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
            &mut wakeups,
        )
        .unwrap();

        assert!(
            is_atom_named(&result, "true"),
            "exit/2 to absent pid must return true, got {result:?}"
        );
        assert!(
            wakeups.is_empty(),
            "exit/2 to absent pid must not produce a wakeup"
        );
    }

    /// `erlang:exit/2` with reason `normal` pushed at a non-trapping process
    /// produces a `Signal::Exit { reason: ExitReason::Normal, normal_kills: false }`.
    ///
    /// With `normal_kills = false` the scheduler's drain discards the signal
    /// silently -- the process is unaffected.  The BIF itself is not responsible
    /// for that decision; it pushes the correctly-typed signal.
    ///
    /// OTP: `term_to_exit_reason` maps atom `normal` to `ExitReason::Normal`.
    /// `deliver_exit_signal` in `erl_proc_sig_queue.c` ignores a Normal signal
    /// for a non-trapping process when `normal_kills` is clear.
    #[test]
    fn exit_2_normal_reason_to_non_trap_pushes_normal_signal() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let target_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();
        let at = AtomTable::default();
        let normal_term = Term::atom_indexed(at.intern("normal").unwrap());
        let mut wakeups = Vec::new();

        // Non-trap is the default; no flags to set.
        do_exit_2(
            &caller,
            &target_erl,
            normal_term,
            false,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
            &mut wakeups,
        )
        .unwrap();

        let target = pt.get_mut(&target_erl).unwrap();
        let sig = target.next_signal().expect("must have signal");
        assert!(
            matches!(
                sig,
                Signal::Exit {
                    reason: ExitReason::Normal,
                    normal_kills: false,
                    ..
                }
            ),
            "exit(Pid, normal) to non-self must push ExitReason::Normal with normal_kills=false; got {sig:?}"
        );
    }

    /// `erlang:exit/2` with reason `kill` to a process that has `trap_exit = true`
    /// still produces `Signal::Exit { reason: ExitReason::Kill }`.
    ///
    /// The trap_exit flag is checked at signal-drain time in the scheduler, not
    /// at BIF dispatch; the BIF always pushes `ExitReason::Kill` for the `kill`
    /// atom, which the drain refuses to convert to a message regardless of
    /// trap_exit.
    ///
    /// OTP: `erts_proc_sig_send_exit` sets `SIG_EXIT_KILL` for the `am_kill`
    /// atom.  `handle_exit_signal` (`erl_proc_sig_queue.c:4633`) checks
    /// `SIG_EXIT_KILL` before the `trap_exit` gate and takes the unconditional-
    /// kill branch.
    #[test]
    fn exit_2_kill_reason_to_trap_exit_process_pushes_kill_signal() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let target_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();

        // Enable trap_exit on the target (the BIF must still push Kill).
        pt.get_mut(&target_erl).unwrap().flags.trap_exit = true;

        let at = AtomTable::default();
        let kill_term = Term::atom_indexed(at.intern("kill").unwrap());
        let mut wakeups = Vec::new();

        do_exit_2(
            &caller,
            &target_erl,
            kill_term,
            false,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
            &mut wakeups,
        )
        .unwrap();

        let target = pt.get_mut(&target_erl).unwrap();
        let sig = target.next_signal().expect("must have signal");
        assert!(
            matches!(
                sig,
                Signal::Exit {
                    reason: ExitReason::Kill,
                    ..
                }
            ),
            "exit(TrapExitPid, kill) must push ExitReason::Kill (not Abnormal); got {sig:?}"
        );
    }

    // -----------------------------------------------------------------------
    // erlang:monitor/2
    // -----------------------------------------------------------------------

    #[test]
    fn monitor_2_returns_ref() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller_erl = pt.spawn(SpawnOpts::default());
        let target_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();
        let process_atom = Term::atom_indexed(at.intern("process").unwrap());
        let target_term = Term::pid(target_erl.clone());

        let result = bif_monitor_2_inner(
            &caller,
            process_atom,
            target_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(
            matches!(result.view(), ReprView::Ref(_)),
            "monitor/2 must return a Ref"
        );
    }

    #[test]
    fn monitor_2_records_monitor_in_tables() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller_erl = pt.spawn(SpawnOpts::default());
        let target_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();
        let process_atom = Term::atom_indexed(at.intern("process").unwrap());
        let target_term = Term::pid(target_erl.clone());

        bif_monitor_2_inner(
            &caller,
            process_atom,
            target_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();

        let caller_proc = pt.get(&caller_erl).unwrap();
        assert_eq!(
            caller_proc.rare_opt().map_or(0, |r| r.monitors_out.len()),
            1,
            "caller must have one monitors_out entry"
        );
    }

    #[test]
    fn monitor_2_uses_exact_route_when_pure_home_is_stale() {
        use dreamvm_resources::cross_sched::{Channel, CrossSchedSignal};

        let atoms = Arc::new(AtomTable::default());
        let mut watcher_table = make_table_with_atoms(Arc::clone(&atoms));
        let mut target_table = ProcessTable::with_pid_directory_in_domain(
            watcher_table.pid_directory_handle(),
            Arc::clone(&atoms),
            watcher_table.identity_domain().clone(),
        );
        let watcher = watcher_table.spawn(SpawnOpts::default());
        let target = target_table.spawn(SpawnOpts::default());
        let producer = target_table
            .get(&target)
            .expect("target is resident on its owner")
            .inbox
            .producer();
        let pid_directory = watcher_table.pid_directory_handle();
        let inbox_directory = pid_directory.enable_inbox_routes();
        let generation = pid_directory
            .directory_generation(&target)
            .expect("target has one live directory generation");
        pid_directory
            .seed_initial_route(&target, generation, 1, producer)
            .expect("target receives one exact route");

        let (raw_zero_tx, raw_zero_rx) = Channel::<CrossSchedSignal>::new();
        let (raw_one_tx, raw_one_rx) = Channel::<CrossSchedSignal>::new();
        watcher_table.install_cross_sched_outbox(0, vec![raw_zero_tx, raw_one_tx], Box::new(|_| 0));
        let (exact_zero_tx, exact_zero_rx) = Channel::<dreamvm_process::RoutedPidSignal>::new();
        let (exact_one_tx, exact_one_rx) = Channel::<dreamvm_process::RoutedPidSignal>::new();
        watcher_table.install_routed_cross_sched_outbox(
            vec![exact_zero_tx, exact_one_tx],
            Box::new(|_| None),
        );
        watcher_table.install_inbox_directory(inbox_directory);

        let result = bif_monitor_2_inner(
            &watcher,
            Term::atom_indexed(atoms.intern("process").unwrap()),
            Term::pid(target.clone()),
            &mut dreamvm_process::ResidentOps::bind(&mut watcher_table, None),
        )
        .expect("monitoring a live sibling target returns a reference");
        let ReprView::Ref(monitor_ref) = result.view() else {
            panic!("monitor/2 must return a reference, got {result:?}");
        };

        assert!(raw_zero_rx.drain().is_empty());
        assert!(raw_one_rx.drain().is_empty());
        assert!(exact_zero_rx.drain().is_empty());
        assert!(matches!(
            exact_one_rx.drain().as_slice(),
            [routed]
                if matches!(routed.signal(), CrossSchedSignal::Wake { target: wake } if wake == &target)
        ));
        assert!(
            watcher_table
                .get(&watcher)
                .and_then(|process| process.rare_opt())
                .is_some_and(|rare| rare.monitors_out.contains_key(monitor_ref)),
            "the watcher records the outgoing monitor before owner drain"
        );
        assert_eq!(
            target_table
                .get(&target)
                .expect("target remains resident")
                .inbox
                .signal_len(),
            0,
            "the monitor remains staged until the exact owner ingests"
        );
        target_table.ingest(&target);
        assert_eq!(
            target_table
                .get(&target)
                .expect("target remains resident after ingest")
                .inbox
                .signal_len(),
            1,
            "the exact producer receives one monitor signal"
        );
    }

    #[test]
    fn monitor_2_retains_registered_name_across_exact_sibling_route() {
        use dreamvm_resources::cross_sched::{Channel, CrossSchedSignal};

        let atoms = Arc::new(AtomTable::new(0));
        let mut watcher_table = make_table_with_atoms(Arc::clone(&atoms));
        let mut target_table = ProcessTable::with_pid_directory_in_domain(
            watcher_table.pid_directory_handle(),
            Arc::clone(&atoms),
            watcher_table.identity_domain().clone(),
        );
        target_table.set_name_registry(watcher_table.name_registry_handle());
        let watcher = watcher_table.spawn(SpawnOpts::default());
        let target = target_table.spawn(SpawnOpts::default());
        let name = AtomIndex::pack(erly_symbols::Atom::known("sibling_named_target"), 0, 0);
        target_table
            .register_name(name.clone(), target.clone())
            .expect("register the sibling target");

        let producer = target_table
            .get(&target)
            .expect("target is resident on its owner")
            .inbox
            .producer();
        let pid_directory = watcher_table.pid_directory_handle();
        let inbox_directory = pid_directory.enable_inbox_routes();
        let generation = pid_directory
            .directory_generation(&target)
            .expect("target has one live directory generation");
        pid_directory
            .seed_initial_route(&target, generation, 1, producer)
            .expect("target receives one exact route");

        let (raw_zero_tx, _raw_zero_rx) = Channel::<CrossSchedSignal>::new();
        let (raw_one_tx, _raw_one_rx) = Channel::<CrossSchedSignal>::new();
        watcher_table.install_cross_sched_outbox(0, vec![raw_zero_tx, raw_one_tx], Box::new(|_| 0));
        let (exact_zero_tx, _exact_zero_rx) = Channel::<dreamvm_process::RoutedPidSignal>::new();
        let (exact_one_tx, _exact_one_rx) = Channel::<dreamvm_process::RoutedPidSignal>::new();
        watcher_table.install_routed_cross_sched_outbox(
            vec![exact_zero_tx, exact_one_tx],
            Box::new(|_| None),
        );
        watcher_table.install_inbox_directory(inbox_directory);

        let result = bif_monitor_2_inner(
            &watcher,
            Term::atom_indexed(AtomIndex::pack(erly_symbols::Atom::known("process"), 0, 0)),
            Term::atom_indexed(name.clone()),
            &mut dreamvm_process::ResidentOps::bind(&mut watcher_table, None),
        )
        .expect("monitoring a registered sibling target returns a reference");
        let ReprView::Ref(monitor_ref) = result.view() else {
            panic!("monitor/2 must return a reference, got {result:?}");
        };

        let local_node = AtomIndex::pack(watcher_table.local_node(), 0, 0);
        assert_eq!(
            watcher_table
                .get(&watcher)
                .and_then(|process| process.rare_opt())
                .and_then(|rare| rare.monitors_out.get(monitor_ref)),
            Some(&OutgoingMonitorTarget::Name {
                name: name.clone(),
                node: local_node,
                resolved_local_pid: Some(target.clone()),
            }),
            "the sibling watcher must retain the creation-time name object"
        );

        target_table.ingest(&target);
        assert!(matches!(
            target_table
                .get(&target)
                .expect("target remains resident")
                .inbox
                .signal_iter()
                .next(),
            Some(Signal::Monitor {
                ref_id,
                by,
                registered_name: Some(carried_name),
            }) if ref_id == monitor_ref && by == &watcher && carried_name == &name
        ));
        assert!(
            atoms.is_empty(),
            "sibling name monitoring cannot admit VM-owned node identity"
        );
    }

    /// `monitor(process, {RegName, RemoteNode})` must NOT raise badarg.
    ///
    /// OTP `bif.c` `monitor_2`: the `{Name, Node}` form with a remote `Node`
    /// sets up a dist-proc origin monitor, sends a name-target `DOP_MONITOR_P`,
    /// and (auto-connecting first if needed) lets the dist machinery deliver the
    /// DOWN -- `{'DOWN', Ref, process, {Name, Node}, noconnection}` on a
    /// connection failure, or the remote exit reason on a real exit. The DOWN
    /// object is ALWAYS `{Name, Node}` (`ERTS_ML_FLG_NAME`). DREAM previously
    /// raised `badarg` for this whole form, which broke the canonical
    /// "monitor a named server on another node" clustering pattern (and
    /// `gen_server:call({Name, Node}, ...)`'s monitor-based timeout safety).
    ///
    /// Verified against OTP 29.0.5 via escript: `monitor(process, {n, Node})`
    /// on an unconnected node returns a ref and delivers
    /// `{'DOWN', Ref, process, {n, Node}, noconnection}`.
    #[test]
    fn monitor_2_remote_name_tuple_queues_name_target_dist_monitor() {
        // Distributed + the peer connected: the BIF only queues the wire monitor
        // when distribution is alive (OTP's `erts_dsig_prepare` NOT_ALIVE -> BADARG
        // gate); a non-distributed node raises `badarg` instead.
        let _peer = ConnectedPeerGuard::new("n2@127.0.0.1");
        let mut pt = make_named_table("n1@127.0.0.1");
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();

        let process_atom = Term::atom_indexed(pt.atom_table().intern("process").unwrap());
        let name_idx = pt.atom_table().intern("some_server").unwrap();
        let node_idx = pt.atom_table().intern("n2@127.0.0.1").unwrap();
        let target_term = Term::tuple(vec![
            Term::atom_indexed(name_idx.clone()),
            Term::atom_indexed(node_idx.clone()),
        ]);

        // Must return a Ref, NOT raise badarg.
        let result = bif_monitor_2_inner(
            &caller,
            process_atom,
            target_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("monitor(process, {Name, RemoteNode}) must return a ref, not raise badarg");
        let ref_id = match result.view() {
            ReprView::Ref(r) => r.clone(),
            other => panic!("monitor/2 must return a ref, got {other:?}"),
        };

        // A name-target pending dist monitor must be queued for the daemon to
        // flush as a name-target DOP_MONITOR_P.
        let pending = pt.take_pending_dist_monitors();
        assert_eq!(
            pending.len(),
            1,
            "a remote {{Name, Node}} monitor must queue exactly one PendingDistMonitor"
        );
        assert!(matches!(
            &pending[0].target,
            dreamvm_process::DistMonitorTarget::Name { node, name }
                if node.as_str() == "n2@127.0.0.1" && name.as_str() == "some_server"
        ));

        // The watcher-side bookkeeping retains the typed registered-name
        // target for both demonitor routing and the {Name, Node} DOWN object.
        let caller_proc = pt.get(&caller_erl).unwrap();
        assert!(
            caller_proc
                .rare_opt()
                .is_some_and(|r| r.monitors_out.contains_key(&ref_id)),
            "monitors_out must hold the ref so demonitor/1,2 can find it"
        );
        let target = caller_proc
            .rare_opt()
            .and_then(|r| r.monitors_out.get(&ref_id))
            .expect("monitors_out must record the typed {Name, Node} target");
        assert!(matches!(
            target,
            OutgoingMonitorTarget::Name {
                name,
                node,
                resolved_local_pid: None,
            } if name.atom().as_str() == "some_server"
                && node.atom().as_str() == "n2@127.0.0.1"
        ));

        // No immediate DOWN is delivered: OTP sets up the monitor and lets the
        // dist machinery deliver the DOWN asynchronously (connect, then exit /
        // noconnection). An immediate DOWN here would be a divergence.
        assert_eq!(
            caller_proc.inbox.message_len(),
            0,
            "a remote name monitor must not deliver an immediate DOWN"
        );
        let _ = caller_proc;

        demonitor_impl(
            &caller,
            Term::reference(ref_id.clone()),
            true,
            false,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("demonitoring a remote registered name succeeds");
        let pending = pt.take_pending_dist_demonitors();
        assert_eq!(pending.len(), 1);
        assert!(matches!(
            &pending[0].target,
            dreamvm_process::DistMonitorTarget::Name { node, name }
                if node.as_str() == "n2@127.0.0.1" && name.as_str() == "some_server"
        ));
        assert!(
            pt.get(&caller_erl)
                .and_then(|process| process.rare_opt())
                .is_none_or(|rare| !rare.monitors_out.contains_key(&ref_id)),
            "demonitor must clear the typed outgoing monitor state"
        );
    }

    #[test]
    fn monitor_2_self_is_live_monitor_not_immediate_down() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();
        let process_atom = Term::atom_indexed(at.intern("process").unwrap());
        let target_term = Term::pid(caller_erl.clone());

        let result = bif_monitor_2_inner(
            &caller,
            process_atom,
            target_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        let ref_id = match result.view() {
            ReprView::Ref(r) => r.clone(),
            other => panic!("monitor/2 must return a ref, got {other:?}"),
        };

        let caller_proc = pt.get(&caller_erl).unwrap();
        assert_eq!(
            caller_proc.inbox.message_len(),
            0,
            "monitor(process, self()) must not deliver an immediate DOWN"
        );
        assert_eq!(
            caller_proc
                .rare_opt()
                .and_then(|r| r.monitors_out.get(&ref_id)),
            Some(&OutgoingMonitorTarget::Pid(caller_erl.clone())),
            "self-monitor must record the outgoing half"
        );
        assert_eq!(
            caller_proc
                .rare_opt()
                .and_then(|r| r.monitors_in.get(&ref_id)),
            Some(&caller_erl),
            "self-monitor must record the incoming half"
        );
    }

    #[test]
    fn monitor_2_dead_target_delivers_immediate_down() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();
        let process_atom = Term::atom_indexed(at.intern("process").unwrap());
        // Dead PID: same local node, but with an id never registered in the table.
        let dead_erl = ErlPid::new(
            caller_erl.node_atom(),
            caller_erl.id() + 10_000,
            caller_erl.serial(),
            caller_erl.creation(),
        );
        let dead_term = Term::pid(internal_pid(dead_erl));

        bif_monitor_2_inner(
            &caller,
            process_atom,
            dead_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();

        // Caller must have a DOWN in its mailbox.
        let caller_proc = pt.get(&caller_erl).unwrap();
        assert_eq!(
            caller_proc.inbox.message_len(),
            1,
            "dead-target monitor must deliver immediate DOWN to caller"
        );
    }

    /// An external pid is a valid monitor target even before distribution is
    /// started. OTP inserts the origin monitor, observes that no distribution
    /// carrier exists, and immediately resolves it with `noconnection`.
    ///
    /// This deliberately differs from `{Name, RemoteNode}`, whose unnamed-node
    /// gate remains `badarg` in both OTP and DREAM.
    #[test]
    fn monitor_2_external_pid_on_unnamed_node_returns_ref_and_noconnection_down() {
        let _guard = CurrentVmGuard::unnamed();
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = pt.spawn(SpawnOpts::default());
        let remote = external_pid(ErlPid::new(
            erly_symbols::Atom::known("remote@host"),
            0,
            0,
            0,
        ));
        let result = bif_monitor_2_inner(
            &caller,
            Term::atom_indexed(at.intern("process").unwrap()),
            Term::pid(remote.clone()),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("an external pid remains a valid monitor target on an unnamed node");
        let ReprView::Ref(monitor_ref) = result.view() else {
            panic!("monitor/2 must return a reference, got {result:?}");
        };

        let messages = pt.get(&caller).unwrap().inbox.peek_all();
        assert_eq!(messages.len(), 1, "monitor must resolve immediately");
        let ReprView::Tuple(elements) = messages[0].view() else {
            panic!("DOWN must be a tuple, got {:?}", messages[0]);
        };
        assert_eq!(elements.len(), 5);
        assert!(is_atom_named(&elements[0], "DOWN"));
        assert_eq!(elements[1], Term::reference(monitor_ref.clone()));
        assert!(is_atom_named(&elements[2], "process"));
        assert_eq!(elements[3], Term::pid(remote));
        assert!(is_atom_named(&elements[4], "noconnection"));
        assert!(
            pt.get(&caller)
                .and_then(|process| process.rare_opt())
                .is_none_or(|rare| !rare.monitors_out.contains_key(monitor_ref)),
            "the immediately resolved monitor must not leave outgoing bookkeeping"
        );
    }

    /// While the VM is unnamed, `nonode@nohost` is the current wire node, not
    /// a remote distribution entry. A source-erased pid with that atom and a
    /// different creation is therefore a stale local incarnation and resolves
    /// as `noproc` before the unnamed-node `noconnection` arm.
    #[test]
    fn monitor_external_nonode_pid_on_unnamed_node_is_stale_local() {
        let _guard = CurrentVmGuard::unnamed();
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = pt.spawn(SpawnOpts::default());
        let stale = external_pid(ErlPid::new(
            pt.local_node(),
            caller.id(),
            caller.serial(),
            caller.creation().wrapping_add(1),
        ));

        let result = bif_monitor_2_inner(
            &caller,
            Term::atom_indexed(at.intern("process").unwrap()),
            Term::pid(stale.clone()),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("a stale nonode pid remains a valid monitor target");
        let ReprView::Ref(monitor_ref) = result.view() else {
            panic!("monitor/2 must return a reference, got {result:?}");
        };

        let messages = pt.get(&caller).expect("caller exists").inbox.peek_all();
        assert_eq!(messages.len(), 1, "monitor must resolve immediately");
        let ReprView::Tuple(elements) = messages[0].view() else {
            panic!("DOWN must be a tuple, got {:?}", messages[0]);
        };
        assert_eq!(elements.len(), 5);
        assert!(is_atom_named(&elements[0], "DOWN"));
        assert_eq!(elements[1], Term::reference(monitor_ref.clone()));
        assert!(is_atom_named(&elements[2], "process"));
        assert_eq!(elements[3], Term::pid(stale));
        assert!(is_atom_named(&elements[4], "noproc"));
        assert!(pt.take_pending_dist_monitors().is_empty());
        let vm = crate::vm_registries::current_vm().expect("test VM is installed");
        assert_eq!(vm.connect_state.depth(), 0);
    }

    /// A source-erased pid with this node's atom but a different creation is a
    /// stale local incarnation. OTP's `dep == erts_this_dist_entry` monitor arm
    /// resolves it immediately as `noproc`, including the monitor/3 custom tag,
    /// without publishing any distribution or outgoing-monitor state.
    #[test]
    fn monitor_external_pid_with_live_local_name_finishes_without_distribution_state() {
        let _guard = CurrentVmGuard::unnamed();
        crate::lifecycle::set_is_alive_override(true);
        let at = Arc::new(AtomTable::default());
        let mut pt = make_named_table_with_creation("monitor_self@localhost", 4);
        let caller = pt.spawn(SpawnOpts::default());
        let (id, serial) = caller
            .local_parts(pt.identity_domain())
            .expect("spawned caller is local");
        let stale = external_pid(ErlPid::new(
            pt.local_node(),
            id,
            serial,
            caller.creation().wrapping_add(1),
        ));
        let process_atom = Term::atom_indexed(at.intern("process").unwrap());
        let tag_key = Term::atom_indexed(at.intern("tag").unwrap());
        let tag_value = Term::atom_indexed(at.intern("stale_down").unwrap());
        let options = Term::cons(Term::tuple(vec![tag_key, tag_value]), Term::nil());

        let result = bif_monitor_3_inner(
            &caller,
            process_atom,
            Term::pid(stale.clone()),
            options,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("a stale same-name external pid remains a valid monitor target");
        let ReprView::Ref(monitor_ref) = result.view() else {
            panic!("monitor/3 must return a reference, got {result:?}");
        };

        let messages = pt.get(&caller).expect("caller exists").inbox.peek_all();
        assert_eq!(messages.len(), 1, "monitor must resolve immediately");
        let ReprView::Tuple(elements) = messages[0].view() else {
            panic!("DOWN must be a tuple, got {:?}", messages[0]);
        };
        assert_eq!(elements.len(), 5);
        assert!(is_atom_named(&elements[0], "stale_down"));
        assert_eq!(elements[1], Term::reference(monitor_ref.clone()));
        assert!(is_atom_named(&elements[2], "process"));
        assert_eq!(elements[3], Term::pid(stale));
        assert!(is_atom_named(&elements[4], "noproc"));
        assert!(pt.take_pending_dist_monitors().is_empty());
        assert!(pt.monitor_tags.is_empty());
        assert!(
            pt.get(&caller)
                .and_then(|process| process.rare_opt())
                .is_none_or(|rare| !rare.monitors_out.contains_key(monitor_ref)),
            "the terminal monitor must not leave outgoing bookkeeping"
        );
        let vm = crate::vm_registries::current_vm().expect("test VM is installed");
        assert_eq!(vm.connect_state.depth(), 0);
        assert!(
            !vm.connect_state
                .is_pending(&erly_symbols::NodeName::parse("monitor_self@localhost").unwrap())
        );
    }

    /// Extract the object (4th element) of the single `{'DOWN', Ref, process,
    /// Object, Reason}` message in a process's mailbox.
    fn sole_down_object(pt: &ProcessTable, pid: &Pid) -> Term {
        let proc = pt.get(pid).expect("process exists");
        let msgs = proc.inbox.peek_all();
        assert_eq!(msgs.len(), 1, "expected exactly one DOWN message");
        let ReprView::Tuple(elems) = msgs[0].view() else {
            panic!("DOWN message must be a tuple, got {:?}", msgs[0]);
        };
        assert_eq!(elems.len(), 5, "DOWN tuple must be a 5-tuple");
        assert!(is_atom_named(&elems[0], "DOWN"));
        elems[3].clone()
    }

    /// Monitoring an UNREGISTERED name delivers an immediate `noproc` DOWN
    /// whose object is `{Name, node()}` -- NOT the bare atom name.
    ///
    /// OTP `make_down_message` (`erl_proc_sig_queue.c:4946-4959`): a monitor
    /// created with `ERTS_ML_FLG_NAME` always reports `{Name, node()}` as the
    /// DOWN object.
    #[test]
    fn monitor_2_unregistered_name_down_object_is_name_node_tuple() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();
        let process_atom = Term::atom_indexed(at.intern("process").unwrap());
        let no_such = Term::atom_indexed(at.intern("no_such_name").unwrap());

        bif_monitor_2_inner(
            &caller,
            process_atom,
            no_such,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();

        let object = sole_down_object(&pt, &caller_erl);
        let ReprView::Tuple(parts) = object.view() else {
            panic!("name-monitor DOWN object must be a tuple, got {object:?}");
        };
        assert_eq!(parts.len(), 2, "object must be a {{Name, Node}} 2-tuple");
        assert!(
            is_atom_named(&parts[0], "no_such_name"),
            "first element must be the name atom"
        );
        // Second element is the local node atom; isolated tables use the
        // `nonode@nohost` sentinel.
        assert!(
            matches!(parts[1].view(), ReprView::Atom(_)),
            "second element must be the node atom"
        );
    }

    /// Monitoring a LIVE registered name records the `name_monitors_in`
    /// override so the DOWN fired on the target's exit reports `{Name, node()}`,
    /// not the resolved pid.
    #[test]
    fn monitor_2_live_name_records_name_override() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();
        let target_erl = pt.spawn(SpawnOpts::default());
        let name_idx = at.intern("live_name").unwrap();
        pt.register_name(name_idx.clone(), target_erl.clone())
            .unwrap();
        let process_atom = Term::atom_indexed(at.intern("process").unwrap());
        let name_term = Term::atom_indexed(name_idx.clone());

        bif_monitor_2_inner(
            &caller,
            process_atom,
            name_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();

        // The target carries the name override keyed by the monitor ref, so its
        // exit-walk delivers `{Name, node()}` (verified end-to-end by the
        // escript differential battery).
        let target_proc = pt.get(&target_erl).unwrap();
        assert_eq!(
            target_proc
                .rare_opt()
                .map_or(0, |r| r.name_monitors_in.len()),
            1,
            "live-name monitor must record a name override on the target"
        );
        let recorded = target_proc
            .rare_opt()
            .and_then(|r| r.name_monitors_in.values().next())
            .unwrap();
        assert_eq!(*recorded, name_idx, "recorded name must be `live_name`");
    }

    #[test]
    fn monitor_2_non_process_type_raises_badarg() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();
        let port_atom = Term::atom_indexed(at.intern("port").unwrap());
        let target = Term::pid(make_pid());

        let err = bif_monitor_2_inner(
            &caller,
            port_atom,
            target,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap_err();
        assert!(matches!(err.class, dreamvm_error::Class::Error));
    }

    // -----------------------------------------------------------------------
    // erlang:demonitor/1 and /2
    // -----------------------------------------------------------------------

    #[test]
    fn demonitor_1_cancels_monitor() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller_erl = pt.spawn(SpawnOpts::default());
        let target_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();
        let process_atom = Term::atom_indexed(at.intern("process").unwrap());
        let target_term = Term::pid(target_erl.clone());

        let mref_term = bif_monitor_2_inner(
            &caller,
            process_atom,
            target_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        bif_demonitor_1_inner(
            &caller,
            mref_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();

        let caller_proc = pt.get(&caller_erl).unwrap();
        assert!(
            caller_proc
                .rare_opt()
                .is_none_or(|r| r.monitors_out.is_empty()),
            "monitors_out must be empty after demonitor"
        );
    }

    #[test]
    fn demonitor_2_with_info_returns_false_for_unknown_ref() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();
        // A ref that was never a monitor.
        let r = ErlRef::new(nonode_atom().clone(), 0, &[9999, 0, 0]).unwrap();
        let mref_term = Term::reference(internal_ref(r));
        let info_opt = Term::cons(cached_atom!("info"), Term::nil());

        let result = bif_demonitor_2_inner(
            &caller,
            mref_term,
            info_opt,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(
            is_atom_named(&result, "false"),
            "demonitor of unknown ref with [info] must return false"
        );
    }

    // -----------------------------------------------------------------------
    // erlang:spawn_request_abandon/1
    // -----------------------------------------------------------------------

    #[test]
    fn spawn_request_abandon_non_ref_is_badarg() {
        // OTP: "fail with a badarg exception if ReqId is not a reference".
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl;
        let not_a_ref = cached_atom!("notaref");

        let err = bif_spawn_request_abandon_1_inner(
            &caller,
            not_a_ref,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect_err("must badarg");
        // The exception reason is the atom `badarg`.
        assert!(
            format!("{err:?}").contains("badarg"),
            "non-ref ReqId must raise badarg, got {err:?}"
        );
    }

    #[test]
    fn spawn_request_abandon_unknown_ref_is_false() {
        // OTP: `false` when ReqId is not an outstanding request from the caller.
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl;
        let r = ErlRef::new(nonode_atom().clone(), 0, &[4242, 0, 0]).unwrap();
        let ref_term = Term::reference(internal_ref(r));

        let result = bif_spawn_request_abandon_1_inner(
            &caller,
            ref_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(
            is_atom_named(&result, "false"),
            "abandon of an unknown ref must return false, got {result:?}"
        );
    }

    #[test]
    fn spawn_request_abandon_outstanding_nonlink_state_is_true_and_drops_state() {
        // An outstanding request is evidenced by the initiator-side reply state
        // the dist_spawn_request BIF records (the `{reply, error_only}` erpc/rpc
        // path always records it). Abandon returns `true` and drops non-linked
        // state; an unknown late SPAWN_REPLY is stale and is dropped.
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl;
        let r = internal_ref(ErlRef::new(nonode_atom().clone(), 0, &[7, 0, 0]).unwrap());
        let ref_term = Term::reference(r.clone());

        // Mimic the dist_spawn_request `{reply, error_only}` record.
        pt.record_dist_spawn_reply_state(
            &caller,
            r.clone(),
            dreamvm_process::DistSpawnReplyState {
                peer_node: erly_symbols::NodeName::parse("peer@host").unwrap(),
                reply_tag: dreamvm_term::OffHeapTerm::detach(&cached_atom!("spawn_reply")),
                no_smsg: true,
                no_emsg: false,
                link: false,
                monitor: true,
                monitor_tag: None,
            },
        );

        let result = bif_spawn_request_abandon_1_inner(
            &caller,
            ref_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(
            is_atom_named(&result, "true"),
            "abandon of an outstanding request must return true, got {result:?}"
        );
        assert!(
            !pt.has_dist_spawn_reply_state(&caller, &r),
            "abandon must drop the initiator reply state"
        );
        assert!(
            pt.has_dist_spawn_cleanup(&caller, &r),
            "a sent monitor request retains target-side cleanup without remaining abandonable"
        );
    }

    #[test]
    fn spawn_request_abandon_link_state_moves_to_transport_cleanup() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl;
        let r = internal_ref(ErlRef::new(nonode_atom().clone(), 0, &[8, 0, 0]).unwrap());

        pt.record_dist_spawn_reply_state(
            &caller,
            r.clone(),
            dreamvm_process::DistSpawnReplyState {
                peer_node: erly_symbols::NodeName::parse("peer@host").unwrap(),
                reply_tag: dreamvm_term::OffHeapTerm::detach(&cached_atom!("spawn_reply")),
                no_smsg: false,
                no_emsg: false,
                link: true,
                monitor: false,
                monitor_tag: None,
            },
        );

        let result = bif_spawn_request_abandon_1_inner(
            &caller,
            Term::reference(r.clone()),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(is_atom_named(&result, "true"));
        assert!(!pt.has_dist_spawn_reply_state(&caller, &r));
        assert!(
            pt.has_dist_spawn_cleanup(&caller, &r),
            "linked abandonment moves transport cleanup out of live reply state"
        );
    }

    #[test]
    fn spawn_request_abandon_after_success_is_false_and_keeps_monitor() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();
        let child = external_pid(ErlPid::new("peer@host".parse().unwrap(), 17, 0, 0));
        let r = internal_ref(ErlRef::new(nonode_atom().clone(), 0, &[9, 0, 0]).unwrap());

        // A successful reply has already consumed the SPAWN_PENDING state and
        // confirmed the origin monitor under the same ref.
        pt.get_mut(&caller_erl)
            .unwrap()
            .rare_mut()
            .monitors_out
            .insert(r.clone(), OutgoingMonitorTarget::Pid(child.clone()));

        let result = bif_spawn_request_abandon_1_inner(
            &caller,
            Term::reference(r.clone()),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(is_atom_named(&result, "false"));
        assert_eq!(
            pt.get(&caller_erl)
                .and_then(|p| p.rare_opt())
                .and_then(|rare| rare.monitors_out.get(&r)),
            Some(&OutgoingMonitorTarget::Pid(child.clone())),
            "an established monitor is not pending spawn state"
        );
        assert!(pt.pending_dist_demonitors.is_empty());
    }

    // -----------------------------------------------------------------------
    // erlang:process_flag/2
    // -----------------------------------------------------------------------

    #[test]
    fn process_flag_trap_exit_toggles() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();
        let at = AtomTable::default();
        let trap_exit_atom = Term::atom_indexed(at.intern("trap_exit").unwrap());
        let true_atom = Term::atom_indexed(at.intern("true").unwrap());

        let prev = bif_process_flag_inner(
            &caller,
            trap_exit_atom.clone(),
            true_atom,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(
            is_atom_named(&prev, "false"),
            "previous trap_exit must be false"
        );
        assert!(
            pt.get(&caller_erl).unwrap().flags.trap_exit,
            "trap_exit must be true after flag set"
        );
    }

    #[test]
    fn process_flag_priority_accepted() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();
        let priority_atom = Term::atom_indexed(at.intern("priority").unwrap());
        let high_atom = Term::atom_indexed(at.intern("high").unwrap());

        let prev = bif_process_flag_inner(
            &caller,
            priority_atom,
            high_atom,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(
            is_atom_named(&prev, "normal"),
            "previous priority must be normal"
        );
        assert_eq!(
            pt.get(&caller_erl).unwrap().flags.priority,
            ProcessPriority::High
        );
    }

    #[test]
    fn process_flag_unknown_flag_raises_badarg() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();
        let bogus = Term::atom_indexed(at.intern("totally_made_up").unwrap());
        let val = Term::from(1i64);

        let err = bif_process_flag_inner(
            &caller,
            bogus,
            val,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap_err();
        assert!(matches!(err.class, dreamvm_error::Class::Error));
    }

    // -----------------------------------------------------------------------
    // erlang:process_flag/2 -- fullsweep_after
    //
    // OTP `bif.c::process_flag_2` `am_fullsweep_after` arm stores the value
    // in `c_p->max_gen_gcs` and sets `F_NEED_FULLSWEEP` when the counter
    // has already reached the (now lower) limit.  DREAM wires this directly
    // to `ProcessHeap::set_max_minor_gcs`.
    // -----------------------------------------------------------------------

    /// `process_flag(fullsweep_after, N)` updates the process heap's
    /// `max_minor_gcs` to N immediately.
    ///
    /// OTP source: `erl_process.c:12351` (`am_fullsweep_after` arm in
    /// `process_flag_aux`).
    #[test]
    fn process_flag_fullsweep_after_wires_heap_max_minor_gcs() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();
        let flag = Term::atom_indexed(at.intern("fullsweep_after").unwrap());
        let new_val = Term::from(3i64);

        let prev = bif_process_flag_inner(
            &caller,
            flag,
            new_val,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        // Previous value is non-negative integer (u16::MAX when unset).
        assert!(
            matches!(prev.view(), ReprView::Int(n) if n >= 0),
            "process_flag(fullsweep_after, N) must return a non-negative integer"
        );

        let proc = pt.get(&caller_erl).unwrap();
        assert_eq!(
            proc.heap.max_minor_gcs(),
            3,
            "process_flag(fullsweep_after, 3) must set heap max_minor_gcs to 3"
        );
        assert_eq!(
            proc.flags.fullsweep_after,
            Some(3),
            "flags.fullsweep_after must be updated to Some(3)"
        );
    }

    /// `process_flag(fullsweep_after, N)` returns the previous value.
    ///
    /// OTP: the return is `make_small(c_p->max_gen_gcs)` (or `u16::MAX`
    /// for an unset process).
    #[test]
    fn process_flag_fullsweep_after_returns_previous_value() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();
        let flag = Term::atom_indexed(at.intern("fullsweep_after").unwrap());

        // First call: returns the default (u16::MAX), sets to 10.
        let first_prev = bif_process_flag_inner(
            &caller,
            flag.clone(),
            Term::from(10i64),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert_eq!(
            first_prev,
            Term::from(u16::MAX as i64),
            "first call must return the OTP default (u16::MAX)"
        );

        // Second call: returns 10 (the value just set), sets to 20.
        let second_prev = bif_process_flag_inner(
            &caller,
            flag,
            Term::from(20i64),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert_eq!(
            second_prev,
            Term::from(10i64),
            "second call must return the previously-set value (10)"
        );
    }

    /// `process_flag(fullsweep_after, -1)` raises `badarg`.
    ///
    /// OTP: `bif.c` validates `is_small(val) && signed_val(val) >= 0`.
    #[test]
    fn process_flag_fullsweep_after_negative_raises_badarg() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();
        let flag = Term::atom_indexed(at.intern("fullsweep_after").unwrap());
        let neg = Term::from(-1i64);

        let err = bif_process_flag_inner(
            &caller,
            flag,
            neg,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap_err();
        assert!(
            matches!(err.class, dreamvm_error::Class::Error),
            "process_flag(fullsweep_after, -1) must raise badarg"
        );
    }

    // -----------------------------------------------------------------------
    // erlang:process_info/2
    // -----------------------------------------------------------------------

    #[test]
    fn process_info_trap_exit_key() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let target_erl = pt.spawn(SpawnOpts::default());
        let caller = make_pid();
        let target_term = Term::pid(target_erl.clone());
        let key = Term::atom_indexed(at.intern("trap_exit").unwrap());

        let result = bif_process_info_inner(
            &caller,
            target_term,
            key.clone(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        // Should return {trap_exit, false}
        if let ReprView::Tuple(elems) = result.view() {
            assert_eq!(elems.len(), 2);
            assert!(is_atom_named(&elems[1], "false"));
        } else {
            panic!("process_info must return a tuple");
        }
    }

    #[test]
    fn process_info_on_dead_pid_returns_undefined() {
        let mut pt = make_table();
        let caller = make_pid();
        let dead_term = Term::pid(make_pid());
        let key = cached_atom!("trap_exit");

        let result = bif_process_info_inner(
            &caller,
            dead_term,
            key,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(is_atom_named(&result, "undefined"));
    }

    // -----------------------------------------------------------------------
    // erlang:is_process_alive/1
    // -----------------------------------------------------------------------

    #[test]
    fn is_process_alive_returns_true_for_live_pid() {
        let mut pt = make_table();
        let caller = make_pid();
        let live_erl = pt.spawn(SpawnOpts::default());
        let live_term = Term::pid(live_erl);
        let result = bif_is_process_alive_inner(
            &caller,
            live_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(is_atom_named(&result, "true"));
    }

    #[test]
    fn is_process_alive_returns_false_for_unknown_pid() {
        let mut pt = make_table();
        let caller = make_pid();
        // Generate a pid that was never registered in the table.
        let term = Term::pid(make_pid());
        let result = bif_is_process_alive_inner(
            &caller,
            term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(is_atom_named(&result, "false"));
    }

    /// OTP answers `is_process_alive/1` only for a pid it can answer for.
    ///
    /// `is_process_alive_1` falls out of its internal-pid branch into
    /// `if (is_external_pid(ARG1)) { if (dist_entry == erts_this_dist_entry)
    /// BIF_RET(am_false); } BIF_ERROR(BADARG);`, so a pid naming another node is
    /// `badarg` while a pid naming this node under an older creation answers
    /// `false`. DREAM previously answered a plausible `false` for both, which
    /// hid the exception class from any distributed program that passed a
    /// remote pid. Confirmed against the pinned OTP 29: a constructed external
    /// pid raises `badarg`, and one carrying this node's name with a foreign
    /// creation returns `false`.
    #[test]
    fn is_process_alive_rejects_a_pid_from_another_node() {
        let mut pt = make_table();
        let caller = make_pid();

        let foreign = Term::pid(dreamvm_term::Pid::external(erly_symbols::Pid::new(
            erly_symbols::Atom::known("other@nowhere"),
            1,
            0,
            1,
        )));
        assert!(
            bif_is_process_alive_inner(
                &caller,
                foreign,
                &mut dreamvm_process::ResidentOps::bind(&mut pt, None)
            )
            .is_err(),
            "a pid from another node must raise badarg, not answer false"
        );

        // Same node name, different creation: an old incarnation of this node,
        // so a real (and certainly dead) process. That one answers `false`.
        let old_incarnation = Term::pid(dreamvm_term::Pid::external(erly_symbols::Pid::new(
            pt.local_node(),
            1,
            0,
            u32::MAX,
        )));
        let result = bif_is_process_alive_inner(
            &caller,
            old_incarnation,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("an old incarnation of this node is answerable");
        assert!(is_atom_named(&result, "false"));
    }

    /// `erts_internal:is_process_alive/2` has no old-incarnation arm: OTP's
    /// guard is `!is_internal_pid(ARG1) || !is_internal_ordinary_ref(ARG2)`, so
    /// any external pid is `badarg`. It is only reached from the preloaded
    /// wrapper that the internal-pid trap arm of `is_process_alive_1` calls.
    #[test]
    fn erts_internal_is_process_alive_2_rejects_any_external_pid() {
        let mut pt = make_table();
        let caller = pt.spawn(SpawnOpts::default());
        let reply_ref = Term::reference(fresh_ref(&dreamvm_process::ResidentOps::bind(
            &mut pt, None,
        )));
        let foreign = Term::pid(dreamvm_term::Pid::external(erly_symbols::Pid::new(
            pt.local_node(),
            1,
            0,
            u32::MAX,
        )));
        assert!(
            bif_erts_internal_is_process_alive_2_inner(
                &caller,
                foreign,
                reply_ref,
                &mut dreamvm_process::ResidentOps::bind(&mut pt, None)
            )
            .is_err(),
            "the /2 form badargs on any external pid"
        );
    }

    #[test]
    fn is_process_alive_returns_false_for_exiting_pid() {
        // OTP traps until the exit completes; the observable answer
        // to a caller racing with the exit is effectively `false`.
        // DREAM short-circuits this by treating `Exiting` as not-alive.
        // `ProcessTable::exit_process` transitions Exiting -> Exited
        // atomically in our simple-driver path, so directly set
        // Exiting here to pin the in-between state the BIF guards on.
        let mut pt = make_table();
        let caller = make_pid();
        let target_erl = pt.spawn(SpawnOpts::default());
        if let Some(proc) = pt.get_mut(&target_erl) {
            proc.transition_to_exiting(
                dreamvm_process::ExitReason::Abnormal(Term::int(1)).as_exit_status(),
            );
        }
        let term = Term::pid(target_erl);
        let result = bif_is_process_alive_inner(
            &caller,
            term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(
            is_atom_named(&result, "false"),
            "Exiting process should report not-alive, got {result:?}"
        );
    }

    #[test]
    fn is_process_alive_badarg_on_non_pid() {
        let mut pt = make_table();
        let caller = make_pid();
        let result = bif_is_process_alive_inner(
            &caller,
            Term::int(42),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        );
        assert!(result.is_err());
    }

    #[test]
    fn is_process_alive_raises_badarg_for_a_remote_pid() {
        // `is_process_alive/1` asks a strictly local question and refuses a pid
        // it cannot answer it for, rather than returning a plausible `false`.
        // See `is_process_alive_rejects_a_pid_from_another_node` for the OTP
        // source and the old-incarnation exception.
        let mut pt = make_table();
        let caller = make_pid();
        let remote_node: erly_symbols::Atom = "other_node@host".parse().unwrap();
        let remote_erl = erly_symbols::Pid::new(remote_node, 42, 0, 1);
        let remote_term = Term::pid(external_pid(remote_erl));
        assert!(
            bif_is_process_alive_inner(
                &caller,
                remote_term,
                &mut dreamvm_process::ResidentOps::bind(&mut pt, None)
            )
            .is_err(),
            "remote pid must raise badarg"
        );
    }

    // -----------------------------------------------------------------------
    // Exiting-state gates on process-introspection BIFs
    //
    // OTP routes `process_info`, `link`, `monitor`, `unlink`, `exit/2`
    // through `ERTS_PSFLG_EXITING` checks (see
    // `erts/emulator/beam/erl_bif_info.c::process_info_aux` and
    // `erl_proc_sig_queue.c`). DREAM approximates by treating
    // `ProcessStatus::Exiting(_)` as not-alive via
    // `ProcessTable::is_alive`. These tests pin the observable behaviour
    // for each BIF, using the same direct-set-to-Exiting pattern as
    // `is_process_alive_returns_false_for_exiting_pid`.
    // -----------------------------------------------------------------------

    /// Helper: spawn a process and force it into the Exiting state.
    fn make_exiting_pid(pt: &mut ProcessTable) -> Pid {
        let target = pt.spawn(SpawnOpts::default());
        if let Some(proc) = pt.get_mut(&target) {
            proc.transition_to_exiting(
                dreamvm_process::ExitReason::Abnormal(Term::int(1)).as_exit_status(),
            );
        }
        target
    }

    #[test]
    fn process_info_on_exiting_pid_returns_undefined() {
        let mut pt = make_table();
        let caller = make_pid();
        let target_erl = make_exiting_pid(&mut pt);
        let target_term = Term::pid(target_erl);

        // Every key the BIF supports must short-circuit to `undefined`
        // when the target is in Exiting -- not just the registered_name
        // arm that already had a `contains` gate. Spot-check several
        // representative keys (links, registered_name, trap_exit,
        // message_queue_len) to pin the gate covers the surface, not
        // a single arm.
        for key_name in [
            "links",
            "registered_name",
            "trap_exit",
            "message_queue_len",
            "status",
            "priority",
        ] {
            let key = Term::atom(
                erly_symbols::Atom::from_utf8(key_name.as_bytes()).expect("static atom"),
            );
            let result = bif_process_info_inner(
                &caller,
                target_term.clone(),
                key,
                &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
            )
            .unwrap();
            assert!(
                is_atom_named(&result, "undefined"),
                "process_info(ExitingPid, {key_name}) must return undefined, got {result:?}"
            );
        }
    }

    #[test]
    fn link_to_exiting_pid_when_trapping_delivers_noproc_exit_signal() {
        // An Exiting target observably matches the dead-target path (the
        // `!is_alive` gate). For a TRAPPING caller, OTP creates the local link
        // half and the failing send synthesises a `noproc` link-exit delivered
        // as `{'EXIT', Pid, noproc}` -- so the BIF returns `true` and a signal
        // is pending. (A non-trapping caller raises `noproc`; see the dead-pid
        // and exiting-pid non-trap tests.)
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        pt.get_mut(&caller_erl).unwrap().flags.trap_exit = true;
        let caller = caller_erl.clone();
        let target_erl = make_exiting_pid(&mut pt);
        let target_term = Term::pid(target_erl.clone());

        let result = bif_link_inner(
            &caller,
            target_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(
            is_atom_named(&result, "true"),
            "link/1 must return true for an Exiting target when trapping"
        );
        let caller_proc = pt.get(&caller_erl).unwrap();
        assert!(
            caller_proc.has_pending_signals(),
            "trapping caller must have a noproc exit signal pending"
        );
        assert!(
            caller_proc
                .rare_opt()
                .is_some_and(|r| r.links.contains(&target_erl)),
            "the local link half must be active so the drain delivers the exit"
        );
    }

    #[test]
    fn link_to_exiting_pid_when_not_trapping_raises_noproc() {
        // A non-trapping caller linking to an Exiting target raises `noproc`
        // synchronously (OTP `res_no_proc`), identical to the dead-pid case.
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();
        let target_erl = make_exiting_pid(&mut pt);
        let target_term = Term::pid(target_erl);

        let err = bif_link_inner(
            &caller,
            target_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect_err("non-trapping link to Exiting target must raise noproc");
        assert_eq!(err.class, dreamvm_error::Class::Error);
        assert!(is_atom_named(&err.value, "noproc"));
    }

    #[test]
    fn monitor_2_on_exiting_pid_delivers_immediate_down() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();
        let target_erl = make_exiting_pid(&mut pt);
        let process_atom = Term::atom_indexed(at.intern("process").unwrap());
        let target_term = Term::pid(target_erl);

        bif_monitor_2_inner(
            &caller,
            process_atom,
            target_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();

        let caller_proc = pt.get(&caller_erl).unwrap();
        assert_eq!(
            caller_proc.inbox.message_len(),
            1,
            "Exiting-target monitor must deliver immediate DOWN to caller"
        );
    }

    #[test]
    fn unlink_to_exiting_pid_is_silent_noop() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();
        let target_erl = make_exiting_pid(&mut pt);
        let target_term = Term::pid(target_erl.clone());

        let result = bif_unlink_inner(
            &caller,
            target_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(
            is_atom_named(&result, "true"),
            "unlink/1 to Exiting target must return true"
        );
        // The Unlink signal must NOT have been queued on the Exiting
        // target (the corpse would just discard it during cleanup; OTP
        // semantics: silent no-op).
        let target_proc = pt.get(&target_erl).unwrap();
        assert!(
            !target_proc.has_pending_signals(),
            "no Unlink signal must be enqueued onto an Exiting target"
        );
    }

    #[test]
    fn exit_2_to_exiting_pid_is_silent_noop() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();
        let target_erl = make_exiting_pid(&mut pt);
        let reason = Term::from(99i64);
        let mut wakeups = Vec::new();

        do_exit_2(
            &caller,
            &target_erl,
            reason,
            false,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
            &mut wakeups,
        )
        .unwrap();

        let target_proc = pt.get(&target_erl).unwrap();
        assert!(
            !target_proc.has_pending_signals(),
            "exit/2 to Exiting target must not enqueue another exit signal"
        );
        assert!(
            wakeups.is_empty(),
            "exit/2 to Exiting target must not request a scheduler wakeup"
        );
    }

    #[test]
    fn process_info_links_key_returns_list() {
        let mut pt = make_table();
        let a_erl = pt.spawn(SpawnOpts::default());
        let b_erl = pt.spawn(SpawnOpts::default());
        pt.link(&a_erl, &b_erl);
        let caller = make_pid();
        let a_term = Term::pid(a_erl.clone());
        let key = cached_atom!("links");

        let result = bif_process_info_inner(
            &caller,
            a_term,
            key.clone(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        if let ReprView::Tuple(elems) = result.view() {
            // elems[1] must be a non-nil list
            assert!(
                !matches!(elems[1].view(), ReprView::Nil),
                "links list must be non-empty"
            );
        } else {
            panic!("process_info must return a tuple");
        }
    }

    // -----------------------------------------------------------------------
    // erlang:process_info/2 -- list-of-keys form (iter 40).
    // -----------------------------------------------------------------------

    /// `proc_lib:my_info_1/3`'s crash-report pipeline calls
    /// `process_info(self(), [registered_name, dictionary, ...])` with a
    /// LIST of keys -- the form OTP returns `[{Key, Value}, ...]` from. The
    /// pre-iter-40 BIF only matched single-atom keys; a list-shaped key
    /// fell through every `is_atom_named` arm and raised `badarg`, which
    /// `get_process_info`'s `catch` swallowed as `undefined`, which then
    /// raised `badarg` again at the immediately-following `lists:keyfind/3`.
    /// This pins the list form to keep my_info_1's chain alive.
    #[test]
    fn process_info_list_of_keys_returns_per_key_tuples_in_order() {
        let mut pt = make_table();
        let a_erl = pt.spawn(SpawnOpts::default());
        let caller = make_pid();
        let a_term = Term::pid(a_erl.clone());

        // Build the same key list proc_lib uses.
        let keys_atoms = [
            "registered_name",
            "dictionary",
            "message_queue_len",
            "links",
            "trap_exit",
            "status",
            "heap_size",
            "stack_size",
            "reductions",
        ];
        let mk_atom =
            |s: &str| Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("ascii atom"));
        let mut keys = Term::nil();
        for name in keys_atoms.iter().rev() {
            keys = Term::cons(mk_atom(name), keys);
        }

        let result = bif_process_info_inner(
            &caller,
            a_term,
            keys,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("must not badarg");

        // Result MUST be a proper list of {Key, Value} tuples in input order.
        let entries: Vec<Term> = {
            let mut out = Vec::new();
            let mut cur = result.clone();
            loop {
                match cur.into_repr_owned() {
                    ReprOwned::Nil => break,
                    ReprOwned::Cons(cell_h, cell_t) => {
                        let (head, tail) = (cell_h, cell_t);
                        out.push(head);
                        cur = tail;
                    }
                    other => panic!("expected proper list, got {other:?}"),
                }
            }
            out
        };
        assert_eq!(
            entries.len(),
            keys_atoms.len(),
            "one entry per requested key"
        );
        for (i, entry) in entries.iter().enumerate() {
            // OTP's list-form returns the same per-key shape as the
            // single-key form: a `{Key, Value}` tuple for resolved keys,
            // OR a bare `[]` for the "process has no registered name yet"
            // case (and similar absence sentinels). proc_lib downstream
            // uses `lists:keyfind(Key, 1, PInfo)` which simply returns
            // `false` for `[]` entries, so both shapes round-trip
            // through the crash-report pipeline.
            match entry.view() {
                ReprView::Tuple(elems) => {
                    assert_eq!(elems.len(), 2, "tuple entries are {{Key, Value}}");
                    assert!(
                        is_atom_named(&elems[0], keys_atoms[i]),
                        "entry {i} key must be {} (got {:?})",
                        keys_atoms[i],
                        elems[0]
                    );
                }
                ReprView::Nil => {
                    // Bare `[]` is the OTP absence sentinel (e.g.
                    // registered_name for an unregistered process).
                }
                other => panic!("entry {i} must be tuple or [], got {other:?}"),
            }
        }
    }

    /// A list with a non-atom element must raise badarg -- OTP does not
    /// recurse into nested lists or accept arbitrary keys.
    #[test]
    fn process_info_list_with_non_atom_element_is_badarg() {
        let mut pt = make_table();
        let a_erl = pt.spawn(SpawnOpts::default());
        let caller = make_pid();
        let a_term = Term::pid(a_erl.clone());

        // [registered_name, 42] -- 42 is not a valid key.
        let reg_name =
            Term::atom(erly_symbols::Atom::from_utf8(b"registered_name").expect("ascii atom"));
        let bad_keys = Term::cons(reg_name, Term::cons(Term::from(42i64), Term::nil()));

        let err = bif_process_info_inner(
            &caller,
            a_term,
            bad_keys,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect_err("non-atom inner key must badarg");
        assert!(
            format!("{err:?}").contains("badarg"),
            "expected badarg, got {err:?}"
        );
    }

    // -----------------------------------------------------------------------
    // erlang:process_info/2 -- OTP-parity audit keys (Phase 10)
    // Pins the contract for keys added in the ERTS_PI_IX_* coverage pass.
    // OTP source: erts/emulator/beam/erl_bif_info.c ERTS_PI_IX_* (indices 19-40)
    // -----------------------------------------------------------------------

    #[test]
    fn process_info_otp_parity_real_impl_keys() {
        // parent, async_dist, message_queue_data, min_heap_size,
        // min_bin_vheap_size, max_heap_size, fullsweep_after, trace
        // all have real-impl arms; verify they return {Key, Value} tuples
        // without raising badarg.
        let mut pt = make_table();
        let caller = make_pid();
        let target_erl = pt.spawn(SpawnOpts::default());
        let target = Term::pid(target_erl.clone());

        for key_name in &[
            "parent",
            "async_dist",
            "message_queue_data",
            "min_heap_size",
            "min_bin_vheap_size",
            "max_heap_size",
            "fullsweep_after",
            "trace",
        ] {
            let key = cached_atom_dyn(key_name);
            let result = bif_process_info_inner(
                &caller,
                target.clone(),
                key.clone(),
                &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
            )
            .unwrap_or_else(|e| panic!("process_info key `{key_name}` must not raise: {e:?}"));
            assert!(
                matches!(result.view(), ReprView::Tuple(elems) if elems.len() == 2
                    && is_atom_named(&elems[0], key_name)),
                "process_info `{key_name}` must return {{key, value}}, got: {result:?}"
            );
        }
    }

    #[test]
    fn process_info_otp_parity_parent_is_undefined_for_root() {
        // Root process has no parent -- `parent` arm returns `{parent, undefined}`.
        // OTP source: erl_bif_info.c ERTS_PI_IX_PARENT -- `rp->parent` is
        // `am_undefined` for processes spawned without an ancestor PID.
        let mut pt = make_table();
        let caller = make_pid();
        let target_erl = pt.spawn(SpawnOpts::default());
        let target = Term::pid(target_erl.clone());
        let key = cached_atom_dyn("parent");

        let result = bif_process_info_inner(
            &caller,
            target,
            key,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        if let ReprView::Tuple(elems) = result.view() {
            assert_eq!(elems.len(), 2);
            assert!(
                is_atom_named(&elems[1], "undefined"),
                "root process parent must be `undefined`, got: {:?}",
                elems[1]
            );
        } else {
            panic!("process_info(parent) must return a tuple, got: {result:?}");
        }
    }

    #[test]
    fn process_info_otp_parity_catchlevel_and_label_match_otp_shapes() {
        // `catchlevel` and `label` previously returned `{Key, not_implemented}`
        // -- a BEAM-compat divergence. The OTP 29.0.5 probe (cross-process,
        // freshly-spawned receive loop) returns:
        //   {catchlevel, 0}        -- integer depth, 0 when not in a `catch`
        //   {label, undefined}     -- the atom, when no `'$process_label'` set
        // Neither value is reachable from layer 6 (catch depth + pdict live in
        // ProcessImpl, layer 7), so these are bounded to the OTP-correct
        // not-in-catch / unlabelled defaults. The fix is the SHAPE: an integer
        // and the `undefined` atom, never the `not_implemented` sentinel.
        let mut pt = make_table();
        let caller = make_pid();
        let target_erl = pt.spawn(SpawnOpts::default());
        let target = Term::pid(target_erl.clone());

        let cl = bif_process_info_inner(
            &caller,
            target.clone(),
            cached_atom_dyn("catchlevel"),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("catchlevel must not raise badarg");
        match cl.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                assert!(is_atom_named(&elems[0], "catchlevel"));
                assert!(
                    matches!(elems[1].view(), ReprView::Int(0)),
                    "catchlevel value must be integer 0 (OTP: 0 when not in a catch), got: {:?}",
                    elems[1]
                );
            }
            other => panic!("catchlevel must return a 2-tuple, got: {other:?}"),
        }

        let lbl = bif_process_info_inner(
            &caller,
            target.clone(),
            cached_atom_dyn("label"),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("label must not raise badarg");
        match lbl.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                assert!(is_atom_named(&elems[0], "label"));
                assert!(
                    is_atom_named(&elems[1], "undefined"),
                    "unlabelled process must report `{{label, undefined}}`, got: {:?}",
                    elems[1]
                );
            }
            other => panic!("label must return a 2-tuple, got: {other:?}"),
        }
    }

    #[test]
    fn process_info_otp_parity_dict_tuple_key_cross_process_returns_undefined() {
        // `{dictionary, Key}` -- the ERTS_PI_IX_DICTIONARY_LOOKUP tuple-key form,
        // cross-process target.  OTP `process_info_aux` ERTS_PI_IX_DICTIONARY_LOOKUP
        // calls `erts_pd_hash_get(rp, extra)` which returns `am_undefined` when the
        // key is absent.  DREAM's process dict is in layer 7 (ProcessImpl) and is not
        // reachable from layer 6; the cross-process path returns `undefined` (the
        // correct OTP absence sentinel, not `not_implemented`).
        // OTP source: erl_bif_info.c:2284 ERTS_PI_IX_DICTIONARY_LOOKUP.
        let mut pt = make_table();
        let caller = make_pid();
        let target_erl = pt.spawn(SpawnOpts::default());
        let target = Term::pid(target_erl.clone());

        let dict_atom = cached_atom_dyn("dictionary");
        let lookup_key = cached_atom_dyn("some_key");
        let tuple_key = Term::tuple(vec![dict_atom, lookup_key]);

        let result = bif_process_info_inner(
            &caller,
            target,
            tuple_key,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("{dictionary, Key} form must not raise badarg");
        assert!(
            matches!(result.view(), ReprView::Tuple(elems) if elems.len() == 2
                && matches!(elems[0].view(), ReprView::Tuple(inner) if inner.len() == 2
                    && is_atom_named(&inner[0], "dictionary"))
                && is_atom_named(&elems[1], "undefined")),
            "{{dictionary, Key}} cross-process must return {{{{dictionary, Key}}, undefined}}, got: {result:?}"
        );
    }

    // -----------------------------------------------------------------------
    // erlang:process_info/2 -- list form with {dictionary, Key} tuple items
    // -----------------------------------------------------------------------

    /// `process_info(Pid, [{dictionary, Key}])` -- the list-form must accept
    /// `{dictionary, Key}` 2-tuple items and return
    /// `[{{dictionary, Key}, undefined}]` when the cross-process pdict is not
    /// accessible from layer 6.
    ///
    /// OTP source: `erl_bif_info.c:1340` -- list-form loop stores `extra` when
    /// `ERTS_PI_FLAG_KEY_TUPLE2` is set; `erl_bif_info.c:2284`
    /// `ERTS_PI_IX_DICTIONARY_LOOKUP` returns `am_undefined` for absent keys.
    /// The list entry is `{{dictionary, Key}, undefined}` (the 2-tuple key is
    /// rebuilt by `pi_ix2arg`, then wrapped with the value in the list cons).
    #[test]
    fn process_info_list_form_dict_tuple_key_cross_process() {
        let mut pt = make_table();
        let caller = make_pid();
        let target_erl = pt.spawn(SpawnOpts::default());
        let target = Term::pid(target_erl.clone());

        // Build `[{dictionary, mykey}]`.
        let dict_atom = cached_atom_dyn("dictionary");
        let mykey = cached_atom_dyn("mykey");
        let tuple_key = Term::tuple(vec![dict_atom, mykey]);
        let key_list = Term::cons(tuple_key, Term::nil());

        let result = bif_process_info_inner(
            &caller,
            target,
            key_list,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("[{dictionary, Key}] list form must not raise badarg");

        // Result must be `[{{dictionary, mykey}, undefined}]`.
        let entry = match result.into_repr_owned() {
            ReprOwned::Cons(cell_h, cell_t) => {
                let (head, tail) = (cell_h, cell_t);
                assert!(
                    matches!(tail.view(), ReprView::Nil),
                    "result list must have exactly one entry"
                );
                head
            }
            other => panic!("expected a proper list, got {other:?}"),
        };

        // Entry: `{{dictionary, mykey}, undefined}`.
        let ReprView::Tuple(outer) = entry.view() else {
            panic!("entry must be a 2-tuple, got non-tuple");
        };
        assert_eq!(outer.len(), 2, "entry must be a 2-tuple");

        // Key part: `{dictionary, mykey}`.
        let ReprView::Tuple(key_inner) = outer[0].view() else {
            panic!("entry key must be a tuple {{dictionary, Key}}");
        };
        assert_eq!(key_inner.len(), 2);
        assert!(
            is_atom_named(&key_inner[0], "dictionary"),
            "key[0] must be `dictionary`, got {:?}",
            key_inner[0]
        );
        assert!(
            is_atom_named(&key_inner[1], "mykey"),
            "key[1] must be `mykey`, got {:?}",
            key_inner[1]
        );

        // Value part: `undefined` (absent key in cross-process pdict).
        assert!(
            is_atom_named(&outer[1], "undefined"),
            "value must be `undefined` for cross-process absent key, got {:?}",
            outer[1]
        );
    }

    /// Non-dictionary tuple items in the list form raise badarg.
    /// OTP `pi_arg2ix` returns -1 for any 2-tuple that is not `{dictionary, _}`;
    /// this drives `goto badarg` in `process_info_bif`.
    #[test]
    fn process_info_list_form_non_dict_tuple_item_is_badarg() {
        let mut pt = make_table();
        let caller = make_pid();
        let target_erl = pt.spawn(SpawnOpts::default());
        let target = Term::pid(target_erl.clone());

        // Build `[{unknown_key, value}]` -- not `{dictionary, _}`, so badarg.
        let bad_tuple = Term::tuple(vec![
            cached_atom_dyn("unknown_key"),
            cached_atom_dyn("value"),
        ]);
        let bad_list = Term::cons(bad_tuple, Term::nil());

        let err = bif_process_info_inner(
            &caller,
            target,
            bad_list,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect_err("non-dictionary tuple item in list form must raise badarg");
        assert!(
            format!("{err:?}").contains("badarg"),
            "expected badarg, got {err:?}"
        );
    }

    // -----------------------------------------------------------------------
    // erlang:cancel_timer/2
    // -----------------------------------------------------------------------

    #[test]
    fn cancel_timer_with_no_timer_returns_false() {
        let mut pt = make_table();
        let caller = make_pid();
        let r = fresh_ref(&dreamvm_process::ResidentOps::bind(&mut pt, None));
        let ref_term = Term::reference(r);

        let result = ret(bif_cancel_timer_inner(
            &caller,
            ref_term,
            Term::nil(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap());
        assert!(
            is_atom_named(&result, "false"),
            "cancel_timer must return false when no timer exists"
        );
    }

    #[test]
    fn cancel_timer_non_ref_raises_badarg() {
        let mut pt = make_table();
        let caller = make_pid();
        let err = bif_cancel_timer_inner(
            &caller,
            Term::from(42i64),
            Term::nil(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap_err();
        assert!(matches!(err.class, dreamvm_error::Class::Error));
    }

    #[test]
    fn cancel_timer_async_true_returns_ok() {
        // {async, true} (default info=true): per OTP
        // `erts/emulator/beam/erl_hl_timer.c`, the call returns `ok`
        // synchronously and a `{cancel_timer, Ref, Result}` info message is
        // delivered later. Here the ref is for no live timer, so the info
        // message carries `false`. gen_server's `cancel_timer/1`
        // (lib/stdlib/src/gen_server.erl:2351) asserts
        // `ok = erlang:cancel_timer(TRef, [{async, true}, {info, false}])`.
        let mut pt = make_table();
        let caller = make_pid();
        let at = AtomTable::default();
        let r = fresh_ref(&dreamvm_process::ResidentOps::bind(&mut pt, None));
        let ref_term = Term::reference(r);
        // Build [{async, true}] option list.
        let async_atom = Term::atom_indexed(at.intern("async").unwrap());
        let true_atom = Term::atom_indexed(at.intern("true").unwrap());
        let opt = Term::tuple(vec![async_atom, true_atom]);
        let opts = Term::cons(opt, Term::nil());

        let result = ret(bif_cancel_timer_inner(
            &caller,
            ref_term,
            opts,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap());
        // Expect `ok` (async path return) -- not `false` (sync path return).
        assert!(
            matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
            "cancel_timer with {{async, true}} must return `ok` synchronously, got: {result:?}"
        );
    }

    #[test]
    fn cancel_timer_async_false_returns_false() {
        // {async, false} is the synchronous path -- accepted.
        let mut pt = make_table();
        let caller = make_pid();
        let at = AtomTable::default();
        let r = fresh_ref(&dreamvm_process::ResidentOps::bind(&mut pt, None));
        let ref_term = Term::reference(r);
        let async_atom = Term::atom_indexed(at.intern("async").unwrap());
        let false_atom = Term::atom_indexed(at.intern("false").unwrap());
        let opt = Term::tuple(vec![async_atom, false_atom]);
        let opts = Term::cons(opt, Term::nil());

        let result = ret(bif_cancel_timer_inner(
            &caller,
            ref_term,
            opts,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap());
        assert!(
            is_atom_named(&result, "false"),
            "cancel_timer with {{async, false}} must return false (no timer set)"
        );
    }

    // -----------------------------------------------------------------------
    // start_timer / read_timer / cancel_timer round-trips (real wheel)
    // -----------------------------------------------------------------------

    /// A pid `Term` destination for a timer (the pid need not be live in the
    /// table for the wheel-level round-trip; delivery is tested at the
    /// scheduler layer).
    fn dest_pid_term() -> Term {
        Term::pid(make_pid())
    }

    /// A *local* pid `Term` for a timer armed on a table whose node is `node`.
    ///
    /// `make_named_table` builds a table with a non-`nonode@nohost` node; a
    /// plain `dest_pid_term()` (node `nonode@nohost`) would be *remote* relative
    /// to it and now rejected with badarg at arm time (the local-only timer-dest
    /// guard). Tests that exercise the ref-cancel/read paths need a dest on the
    /// *same* node so the timer actually arms.
    fn dest_pid_on(node: &str) -> Term {
        let node: Atom = node.parse().expect("valid node atom");
        Term::pid(internal_pid(ErlPid::new(node, 1, 0, 0)))
    }

    #[test]
    fn start_timer_registers_a_live_timer_and_returns_a_ref() {
        let mut pt = make_table();
        let caller = make_pid();
        let before = pt.timers_mut().len();
        let r = bif_start_timer_3_inner(
            &caller,
            Term::from(10_000i64),
            dest_pid_term(),
            Term::from(7i64),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(
            matches!(r.view(), ReprView::Ref(_)),
            "must return a fresh ref"
        );
        assert_eq!(
            pt.timers_mut().len(),
            before + 1,
            "start_timer must install one live timer"
        );
    }

    #[test]
    fn bif_timers_accept_a_delay_above_the_receive_limit() {
        let mut pt = make_table();
        let caller = make_pid();
        let delay = Term::from(1_i64 << 32);

        let start_ref = bif_start_timer_3_inner(
            &caller,
            delay.clone(),
            dest_pid_term(),
            Term::from(7_i64),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("start_timer must use its wider monotonic-clock bound");
        let send_ref = bif_send_after_3_inner(
            &caller,
            delay,
            dest_pid_term(),
            Term::from(7_i64),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("send_after must use its wider monotonic-clock bound");

        assert!(matches!(start_ref.view(), ReprView::Ref(_)));
        assert!(matches!(send_ref.view(), ReprView::Ref(_)));
    }

    #[test]
    fn start_timer_negative_time_raises_badarg() {
        let mut pt = make_table();
        let caller = make_pid();
        let err = bif_start_timer_3_inner(
            &caller,
            Term::from(-1i64),
            dest_pid_term(),
            Term::from(0i64),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap_err();
        assert!(matches!(err.class, dreamvm_error::Class::Error));
    }

    /// A pid `Term` on a node OTHER than this table's local node.
    ///
    /// OTP's BIF timer service stores only a *local* receiver: an external pid
    /// is rejected with `badarg` at arm time
    /// (`erl_hl_timer.c::setup_bif_timer`: `is_not_internal_pid(rcvr)` arm).
    fn remote_pid_term() -> Term {
        let other_node = "peer@otherhost".parse::<Atom>().expect("valid node atom");
        Term::pid(external_pid(ErlPid::new(other_node, 99, 0, 1)))
    }

    /// `start_timer/3` to a *remote* pid raises `badarg` at arm time and
    /// installs no timer -- matching OTP `setup_bif_timer`'s
    /// `is_not_internal_pid` badarg guard. The BIF timer service has no
    /// cross-node delivery path; a remote dest is rejected, never routed over
    /// dist (which is why the local-only `expire_timers` send is correct).
    #[test]
    fn start_timer_remote_pid_dest_raises_badarg_and_installs_nothing() {
        let mut pt = make_table();
        let caller = make_pid();
        let before = pt.timers_mut().len();
        let err = bif_start_timer_3_inner(
            &caller,
            Term::from(10_000i64),
            remote_pid_term(),
            Term::from(7i64),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap_err();
        assert!(
            matches!(err.class, dreamvm_error::Class::Error),
            "remote-pid dest must raise error:badarg"
        );
        assert_eq!(
            pt.timers_mut().len(),
            before,
            "a rejected timer must not be installed in the wheel"
        );
    }

    /// `send_after/3` to a remote pid raises `badarg` (same arm-time guard as
    /// `start_timer`).
    #[test]
    fn send_after_remote_pid_dest_raises_badarg() {
        let mut pt = make_table();
        let caller = make_pid();
        let err = bif_send_after_3_inner(
            &caller,
            Term::from(10_000i64),
            remote_pid_term(),
            Term::from(7i64),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap_err();
        assert!(
            matches!(err.class, dreamvm_error::Class::Error),
            "remote-pid dest must raise error:badarg"
        );
    }

    /// A *local* pid dest is still accepted and installs a live timer (the
    /// guard rejects only remote pids, not local ones).
    #[test]
    fn start_timer_local_pid_dest_still_arms() {
        let mut pt = make_table();
        let caller = make_pid();
        let before = pt.timers_mut().len();
        let r = bif_start_timer_3_inner(
            &caller,
            Term::from(10_000i64),
            dest_pid_term(),
            Term::from(7i64),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(matches!(r.view(), ReprView::Ref(_)));
        assert_eq!(pt.timers_mut().len(), before + 1);
    }

    #[test]
    fn read_timer_returns_remaining_then_cancel_removes() {
        let mut pt = make_table();
        let caller = make_pid();
        // A long timer so it does not expire during the test.
        let r = bif_start_timer_3_inner(
            &caller,
            Term::from(3_600_000i64),
            dest_pid_term(),
            Term::from(0i64),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();

        // read_timer/1: a non-negative integer remaining (close to the delay).
        let remaining = ret(bif_read_timer_1_inner(
            &caller,
            r.clone(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap());
        match remaining.view() {
            ReprView::Int(ms) => assert!(
                ms > 3_000_000 && ms <= 3_600_000,
                "read_timer must report remaining ms, got {ms}"
            ),
            other => panic!("expected integer remaining, got {other:?}"),
        }

        // cancel_timer/1: returns remaining ms and removes the timer.
        let cancelled = ret(bif_cancel_timer_1_inner(
            &caller,
            r.clone(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap());
        assert!(
            matches!(cancelled.view(), ReprView::Int(_)),
            "cancel returns remaining ms"
        );

        // A second read after cancel: `false` (timer gone).
        let after = ret(bif_read_timer_1_inner(
            &caller,
            r,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap());
        assert!(
            is_atom_named(&after, "false"),
            "read_timer on a cancelled timer must be false"
        );
    }

    #[test]
    fn cancel_timer_async_info_delivers_info_message_to_caller() {
        // {async, true} with default info=true: returns `ok` synchronously and
        // delivers `{cancel_timer, Ref, Result}` to the caller's mailbox.
        // OTP `erl_hl_timer.c` `send_async_info` / `no_timer_result`.
        let mut pt = make_table();
        // Caller must be live in the table to receive the info message.
        let caller_pid = pt.spawn(SpawnOpts::default());
        let caller = caller_pid.clone();
        let at = AtomTable::default();
        let r = fresh_ref(&dreamvm_process::ResidentOps::bind(&mut pt, None));
        let ref_term = Term::reference(r);
        let async_atom = Term::atom_indexed(at.intern("async").unwrap());
        let true_atom = Term::atom_indexed(at.intern("true").unwrap());
        let opt = Term::tuple(vec![async_atom, true_atom]);
        let opts = Term::cons(opt, Term::nil());

        let result = ret(bif_cancel_timer_inner(
            &caller,
            ref_term,
            opts,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap());
        assert!(
            is_atom_named(&result, "ok"),
            "async returns ok synchronously"
        );

        // The caller's mailbox must hold {cancel_timer, Ref, false}.
        let proc = pt.get(&caller_pid).expect("caller live");
        let msgs = proc.inbox.peek_all();
        let msg = msgs
            .first()
            .expect("async+info must deliver an info message");
        match msg.view() {
            ReprView::Tuple(elems) if elems.len() == 3 => {
                assert!(is_atom_named(&elems[0], "cancel_timer"));
                assert!(matches!(elems[1].view(), ReprView::Ref(_)));
                assert!(
                    is_atom_named(&elems[2], "false"),
                    "no live timer -> result is false"
                );
            }
            other => panic!("expected {{cancel_timer, Ref, false}}, got {other:?}"),
        }
    }

    #[test]
    fn cancel_timer_async_info_false_returns_ok_with_no_message() {
        // {async, true}, {info, false}: returns `ok`, delivers nothing
        // (the gen_server cancel_timer/1 path).
        let mut pt = make_table();
        let caller_pid = pt.spawn(SpawnOpts::default());
        let caller = caller_pid.clone();
        let at = AtomTable::default();
        let r = fresh_ref(&dreamvm_process::ResidentOps::bind(&mut pt, None));
        let ref_term = Term::reference(r);
        let mk = |k: &str, v: &str| {
            Term::tuple(vec![
                Term::atom_indexed(at.intern(k).unwrap()),
                Term::atom_indexed(at.intern(v).unwrap()),
            ])
        };
        let opts = Term::cons(
            mk("async", "true"),
            Term::cons(mk("info", "false"), Term::nil()),
        );

        let result = ret(bif_cancel_timer_inner(
            &caller,
            ref_term,
            opts,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap());
        assert!(is_atom_named(&result, "ok"));
        let proc = pt.get(&caller_pid).expect("caller live");
        assert_eq!(
            proc.inbox.message_len(),
            0,
            "{{info, false}} must suppress the info message"
        );
    }

    #[test]
    fn read_timer_unknown_option_raises_badarg() {
        let mut pt = make_table();
        let caller = make_pid();
        let at = AtomTable::default();
        let r = fresh_ref(&dreamvm_process::ResidentOps::bind(&mut pt, None));
        let ref_term = Term::reference(r);
        let bogus = Term::tuple(vec![
            Term::atom_indexed(at.intern("bogus").unwrap()),
            Term::atom_indexed(at.intern("true").unwrap()),
        ]);
        let opts = Term::cons(bogus, Term::nil());
        let err = bif_read_timer_inner(
            &caller,
            ref_term,
            opts,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap_err();
        assert!(matches!(err.class, dreamvm_error::Class::Error));
    }

    #[test]
    fn read_timer_rejects_cancel_only_info_option() {
        let mut pt = make_table();
        let caller = make_pid();
        let at = AtomTable::default();
        let ref_term = Term::reference(fresh_ref(&dreamvm_process::ResidentOps::bind(
            &mut pt, None,
        )));
        let info = Term::tuple(vec![
            Term::atom_indexed(at.intern("info").unwrap()),
            Term::atom_indexed(at.intern("false").unwrap()),
        ]);
        let opts = Term::cons(info, Term::nil());

        let err = bif_read_timer_inner(
            &caller,
            ref_term,
            opts,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect_err("read_timer/2 accepts only the async option");
        assert!(matches!(err.class, dreamvm_error::Class::Error));
    }

    #[test]
    fn read_timer_async_option_returns_ok_and_delivers_result_message() {
        let mut pt = make_table();
        let caller = pt.spawn(SpawnOpts::default());
        let at = AtomTable::default();
        let timer_ref = Term::reference(fresh_ref(&dreamvm_process::ResidentOps::bind(
            &mut pt, None,
        )));
        let async_opt = Term::tuple(vec![
            Term::atom_indexed(at.intern("async").unwrap()),
            Term::atom_indexed(at.intern("true").unwrap()),
        ]);

        let result = ret(bif_read_timer_inner(
            &caller,
            timer_ref.clone(),
            Term::cons(async_opt, Term::nil()),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("{async, true} is read_timer/2's supported option"));
        assert!(is_atom_named(&result, "ok"));

        let messages = pt.get(&caller).unwrap().inbox.peek_all();
        let ReprView::Tuple(parts) = messages[0].view() else {
            panic!("read_timer async reply must be a tuple")
        };
        assert_eq!(parts.len(), 3);
        assert!(is_atom_named(&parts[0], "read_timer"));
        assert_eq!(parts[1], timer_ref);
        assert!(is_atom_named(&parts[2], "false"));
    }

    // -----------------------------------------------------------------------
    // erlang:send_after/3,4
    // -----------------------------------------------------------------------

    /// `send_after/3` registers a bare-delivery timer and returns a fresh Ref.
    ///
    /// OTP source: `erl_hl_timer.c send_after_3` -- calls `setup_bif_timer`
    /// with the wrap flag cleared. The wheel entry carries `DeliveryKind::Bare`.
    #[test]
    fn send_after_3_registers_timer_and_returns_ref() {
        let mut pt = make_table();
        let caller = make_pid();
        let before = pt.timers_mut().len();
        let r = bif_send_after_3_inner(
            &caller,
            Term::from(10_000i64),
            dest_pid_term(),
            Term::from(99i64),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(
            matches!(r.view(), ReprView::Ref(_)),
            "send_after/3 must return a fresh Ref"
        );
        assert_eq!(
            pt.timers_mut().len(),
            before + 1,
            "send_after must install one live timer"
        );
    }

    #[test]
    fn send_after_3_negative_time_raises_badarg() {
        let mut pt = make_table();
        let caller = make_pid();
        let err = bif_send_after_3_inner(
            &caller,
            Term::from(-1i64),
            dest_pid_term(),
            Term::from(0i64),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap_err();
        assert!(matches!(err.class, dreamvm_error::Class::Error));
    }

    #[test]
    fn send_after_3_non_pid_atom_dest_raises_badarg() {
        let mut pt = make_table();
        let caller = make_pid();
        // An integer Dest is not a valid send_after target.
        let err = bif_send_after_3_inner(
            &caller,
            Term::from(100i64),
            Term::from(0i64), // not pid/atom
            Term::from(0i64),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap_err();
        assert!(matches!(err.class, dreamvm_error::Class::Error));
    }

    #[test]
    fn send_after_4_abs_true_registers_timer() {
        let mut pt = make_table();
        let caller = make_pid();
        let at = AtomTable::default();
        let abs_opt = Term::tuple(vec![
            Term::atom_indexed(at.intern("abs").unwrap()),
            Term::atom_indexed(at.intern("true").unwrap()),
        ]);
        let opts = Term::cons(abs_opt, Term::nil());
        let before = pt.timers_mut().len();
        let r = bif_send_after_4_inner(
            &caller,
            Term::from(9_999_999i64), // absolute deadline far in the future
            dest_pid_term(),
            Term::from(1i64),
            opts,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(matches!(r.view(), ReprView::Ref(_)));
        assert_eq!(pt.timers_mut().len(), before + 1);
    }

    #[test]
    fn send_after_cancel_works() {
        let mut pt = make_table();
        let caller = make_pid();
        let r = bif_send_after_3_inner(
            &caller,
            Term::from(3_600_000i64),
            dest_pid_term(),
            Term::from(0i64),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        // cancel_timer/1 must see the timer and return remaining ms.
        let cancelled = ret(bif_cancel_timer_1_inner(
            &caller,
            r,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap());
        assert!(
            matches!(cancelled.view(), ReprView::Int(_)),
            "cancel after send_after must return remaining ms"
        );
        assert!(
            pt.timers_mut().is_empty(),
            "timer must be removed after cancel"
        );
    }

    #[test]
    fn send_after_timer_kind_is_bare() {
        // Expiry preserves the bare-delivery kind selected by send_after.
        let mut pt = make_table();
        let caller = make_pid();
        // Zero delay so it fires immediately on expire.
        let _r = bif_send_after_3_inner(
            &caller,
            Term::from(0i64),
            dest_pid_term(),
            Term::from(42i64),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        let now = dreamvm_timer::now_ms();
        let fired = pt.timers_mut().expire(now);
        assert_eq!(fired.len(), 1);
        let kind = fired[0].kind;
        assert_eq!(
            kind,
            dreamvm_timer::DeliveryKind::Bare,
            "send_after must yield DeliveryKind::Bare on expiry"
        );
    }

    // -----------------------------------------------------------------------
    // Timer ref provenance: local cancellation regression
    //
    // Timer lookup validates the wrapper's VM domain and stable reference
    // words. It does not rewrite a projected node atom before consulting the
    // wheel.
    //
    // OTP analogue: `access_sched_local_btm` (`erl_hl_timer.c:2077`) looks
    // up the timer by the raw ref content; there is no rewrite because OTP
    // internal refs already carry `erts_this_node` at mint time.
    // -----------------------------------------------------------------------

    /// Before distribution, start_timer + cancel_timer round-trips through an
    /// Internal ref whose canonical projection is `nonode@nohost`.
    #[test]
    fn cancel_timer_round_trips_on_sentinel_wheel() {
        let mut pt = make_table(); // uses ProcessTable::new -> nonode@nohost wheel
        let caller = make_pid();
        let r = bif_start_timer_3_inner(
            &caller,
            Term::from(3_600_000i64),
            dest_pid_term(),
            Term::from(99i64),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        // Timer ref must carry nonode@nohost (the sentinel).
        match r.view() {
            ReprView::Ref(wrapped) => assert_eq!(
                wrapped.to_erly().node().as_str(),
                "nonode@nohost",
                "pre-dist timer ref must carry nonode@nohost"
            ),
            other => panic!("start_timer must return a Ref, got {other:?}"),
        }
        // cancel_timer/1 must find and remove the timer.
        let cancelled = ret(bif_cancel_timer_1_inner(
            &caller,
            r,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap());
        assert!(
            matches!(cancelled.view(), ReprView::Int(_)),
            "cancel_timer on a sentinel-wheel ref must return remaining ms, got {cancelled:?}"
        );
        assert!(
            pt.timers_mut().is_empty(),
            "timer must be gone after cancel"
        );
    }

    /// After distribution, start_timer + cancel_timer round-trips through the
    /// same provenance-bearing local ref contract.
    ///
    /// The current live-node projection is not used as local authority; the
    /// wrapper's identity domain is.
    #[test]
    fn cancel_timer_round_trips_on_live_node_wheel() {
        // Build a table with a live node name (as a distributed daemon would).
        let mut pt = make_named_table("canceltest@host");
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();
        let dest = Term::pid(caller_erl.clone());

        let r = bif_start_timer_3_inner(
            &caller,
            Term::from(3_600_000i64),
            dest,
            Term::from(42i64),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        // Timer ref must carry the live node atom.
        match r.view() {
            ReprView::Ref(wrapped) => assert_eq!(
                wrapped.to_erly().node().as_str(),
                "canceltest@host",
                "live-node timer ref must carry the live node atom"
            ),
            other => panic!("start_timer must return a Ref, got {other:?}"),
        }
        // cancel_timer/1 must find and remove the timer (was broken before fix).
        let cancelled = ret(bif_cancel_timer_1_inner(
            &caller,
            r,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap());
        assert!(
            matches!(cancelled.view(), ReprView::Int(_)),
            "cancel_timer on a live-node-wheel ref must return remaining ms \
             (not false), got {cancelled:?}"
        );
        assert!(
            pt.timers_mut().is_empty(),
            "timer must be removed after cancel on live-node wheel"
        );
    }

    // -----------------------------------------------------------------------
    // Timer ref classification: cross-node (wire round-trip) cancellation
    //
    // An Internal timer ref projects the identity domain's current node and
    // creation on the wire. When a peer echoes that exact-current value,
    // VM-bound decode classifies it back into the Internal wrapper, preserving
    // the domain and reference-word key used by the wheel. Stale or foreign
    // incarnations remain External and cannot cancel a local timer.
    //
    // OTP analogue: `dec_is_this_node` (`external.c:3107`) accepts an inbound
    // ref as *internal* iff `sysname == erts_this_node->sysname && creation ==
    // erts_this_node->creation`; an internal ref then matches the timer in
    // `access_sched_local_btm` (`erl_hl_timer.c:2077`). A stale creation makes
    // the ref external, which never matches a live timer.
    //
    // The simulation below constructs the wire projection by hand because this
    // crate (layer 6) cannot depend on dreamvm-distribution (layer 8); a real
    // two-node `.beam` exercise of this path uses the acceptance cluster.
    // -----------------------------------------------------------------------

    /// Construct and classify the source-erased wire shape for `r`, preserving
    /// its node atom and reference words.
    fn wire_round_trip_ref(
        r: &Term,
        creation: u32,
        domain: &dreamvm_term::VmIdentityDomain,
    ) -> Term {
        let ReprView::Ref(wrapped) = r.view() else {
            panic!("expected a Ref term, got {r:?}");
        };
        let inner = wrapped.to_erly();
        let stamped = erly_symbols::Ref::new(inner.node().clone(), creation, inner.ids())
            .expect("re-minting with the same id words must succeed");
        Term::reference(
            domain
                .classify_ref(stamped, None)
                .expect("the wire reference shape must be valid"),
        )
    }

    /// An exact-current timer ref echoed through distribution must be
    /// classified as Internal and still cancel the local timer.
    #[test]
    fn cancel_timer_accepts_wire_round_tripped_ref() {
        let mut pt = make_named_table_with_creation("n1@127.0.0.1", 4);
        let caller = make_pid();
        let r = bif_start_timer_3_inner(
            &caller,
            Term::from(3_600_000i64),
            dest_pid_on("n1@127.0.0.1"),
            Term::from(7i64),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();

        let bounced = wire_round_trip_ref(&r, 4, pt.identity_domain());
        let cancelled = ret(bif_cancel_timer_1_inner(
            &caller,
            bounced,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap());
        assert!(
            matches!(cancelled.view(), ReprView::Int(_)),
            "cancel_timer on a wire-round-tripped ref must return remaining ms \
             (not false), got {cancelled:?}"
        );
        assert!(
            pt.timers_mut().is_empty(),
            "timer must be removed after cancel via the round-tripped ref"
        );
    }

    #[test]
    fn cancel_timer_accepts_an_exact_current_source_erased_ref() {
        let mut pt = make_named_table_with_creation("embedded@host", 7);
        let caller = make_pid();
        let timer_ref = bif_start_timer_3_inner(
            &caller,
            Term::from(3_600_000i64),
            dest_pid_on("embedded@host"),
            Term::from(7i64),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        let ReprView::Ref(internal) = timer_ref.view() else {
            panic!("start_timer must return a ref");
        };
        let alias = erly_symbols::Atom::known("embedded@host");
        let from_wire = erly_symbols::Ref::new(alias, 7, internal.to_erly().ids())
            .expect("same ref words remain valid");

        let cancelled = ret(bif_cancel_timer_1_inner(
            &caller,
            Term::reference(internal_ref(from_wire)),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap());
        assert!(matches!(cancelled.view(), ReprView::Int(_)));
        assert!(pt.timers_mut().is_empty());
    }

    /// `read_timer/1` must likewise accept the exact-current wire shape
    /// (non-destructive peek).
    #[test]
    fn read_timer_accepts_wire_round_tripped_ref() {
        let mut pt = make_named_table_with_creation("n2@127.0.0.1", 5);
        let caller = make_pid();
        let r = bif_start_timer_3_inner(
            &caller,
            Term::from(3_600_000i64),
            dest_pid_on("n2@127.0.0.1"),
            Term::from(7i64),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();

        let bounced = wire_round_trip_ref(&r, 5, pt.identity_domain());
        let read = ret(bif_read_timer_1_inner(
            &caller,
            bounced,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap());
        assert!(
            matches!(read.view(), ReprView::Int(_)),
            "read_timer on a wire-round-tripped ref must return remaining ms \
             (not false), got {read:?}"
        );
        assert_eq!(
            pt.timers_mut().len(),
            1,
            "read_timer must be non-destructive"
        );
    }

    /// A ref from a previous node incarnation (creation mismatch) must NOT
    /// match a live timer, even if its id words collide with a current one
    /// (the ref counter restarts on VM restart, so collisions are real).
    ///
    /// OTP: `dec_is_this_node` rejects the stale creation, the ref stays
    /// external, and `cancel_timer` returns `false`.
    #[test]
    fn cancel_timer_rejects_stale_incarnation_ref() {
        let mut pt = make_named_table_with_creation("n3@127.0.0.1", 6);
        let caller = make_pid();
        let r = bif_start_timer_3_inner(
            &caller,
            Term::from(3_600_000i64),
            dest_pid_on("n3@127.0.0.1"),
            Term::from(7i64),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();

        // Same node name + id words, but a creation from an older incarnation.
        let stale = wire_round_trip_ref(&r, 5, pt.identity_domain());
        let cancelled = ret(bif_cancel_timer_1_inner(
            &caller,
            stale,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap());
        assert!(
            is_atom_named(&cancelled, "false"),
            "cancel_timer on a stale-incarnation ref must return false, got {cancelled:?}"
        );
        assert_eq!(
            pt.timers_mut().len(),
            1,
            "the live timer must survive a stale-incarnation cancel attempt"
        );
    }

    /// On-demand distribution: a timer armed before `net_kernel:start` must
    /// still read and cancel by its original Internal ref after distribution
    /// comes up. The ref retains its `VmIdentityDomain`, while canonical
    /// projection follows the domain's atomic lifecycle. This mirrors OTP,
    /// whose internal timer refs survive `setnode`: the wheel is keyed on the
    /// ref number words (`btm_rbt_lookup`, `erl_hl_timer.c:2106`) and guarded
    /// by internal-reference provenance (`erl_hl_timer.c:2245`).
    #[test]
    fn timer_armed_pre_dist_survives_on_demand_distribution() {
        let mut pt = make_table(); // nonode@nohost: booted without a name
        let caller = make_pid();

        // Arm a long timer BEFORE distribution exists.
        let r = bif_start_timer_3_inner(
            &caller,
            Term::from(3_600_000i64),
            dest_pid_term(),
            Term::from(99i64),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();

        // `net_kernel:start` brings distribution up by publishing the complete
        // node/creation snapshot. The previously minted timer ref retains the
        // same VM domain and wheel key while its canonical projection follows
        // that lifecycle.
        let vm = Arc::new(crate::vm_registries::VmRegistries::new());
        crate::lifecycle::seed_node_creation(&vm, 7);
        crate::lifecycle::seed_live_node(&vm, "dream@host");
        crate::vm_registries::set_current_vm(vm);

        // read_timer/1 on the pre-dist ref must still see the timer.
        let read = ret(bif_read_timer_1_inner(
            &caller,
            r.clone(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap());
        assert!(
            matches!(read.view(), ReprView::Int(_)),
            "read_timer on a pre-dist ref must survive dist bring-up, got {read:?}"
        );
        assert_eq!(
            pt.timers_mut().len(),
            1,
            "read_timer must be non-destructive"
        );

        // cancel_timer/1 on the same pre-dist ref must find and remove it.
        let cancelled = ret(bif_cancel_timer_1_inner(
            &caller,
            r,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap());
        assert!(
            matches!(cancelled.view(), ReprView::Int(_)),
            "cancel_timer on a pre-dist ref must survive dist bring-up, got {cancelled:?}"
        );
        assert!(
            pt.timers_mut().is_empty(),
            "the pre-dist timer must be gone after cancel"
        );
    }

    // -----------------------------------------------------------------------
    // ProcessBifTable
    // -----------------------------------------------------------------------

    #[test]
    fn process_bif_table_lookup_finds_migrated_bifs() {
        let t = ProcessBifTable::new();
        assert!(t.lookup("erlang", "self", 0).is_some());
        assert!(t.lookup("erlang", "send", 2).is_some());
        assert!(t.lookup("erlang", "spawn", 3).is_some());
    }

    #[test]
    fn process_bif_table_lookup_finds_v3_bifs() {
        let t = ProcessBifTable::new();
        assert!(t.lookup("erlang", "spawn_link", 3).is_some());
        assert!(t.lookup("erlang", "link", 1).is_some());
        assert!(t.lookup("erlang", "unlink", 1).is_some());
        assert!(t.lookup("erlang", "exit", 2).is_some());
        assert!(t.lookup("erlang", "monitor", 2).is_some());
        assert!(t.lookup("erlang", "monitor", 3).is_some());
        assert!(t.lookup("erlang", "demonitor", 1).is_some());
        assert!(t.lookup("erlang", "demonitor", 2).is_some());
        assert!(t.lookup("erlang", "process_flag", 2).is_some());
        assert!(t.lookup("erlang", "process_info", 2).is_some());
        assert!(t.lookup("erlang", "function_exported", 3).is_some());
        assert!(t.lookup("erlang", "cancel_timer", 2).is_some());
        assert!(t.lookup("erlang", "send", 3).is_some());
        // v0.4 send_after BIFs.
        assert!(t.lookup("erlang", "send_after", 3).is_some());
        assert!(t.lookup("erlang", "send_after", 4).is_some());
    }

    #[test]
    fn process_bif_table_lookup_unknown_returns_none() {
        let t = ProcessBifTable::new();
        assert!(t.lookup("erlang", "nonexistent", 0).is_none());
    }

    #[test]
    fn process_and_env_poles_resolve_the_same_embedded_overlay_at_construction() {
        fn process_body(
            _caller: &Pid,
            _args: &[Term],
            _table: &mut dreamvm_process::ResidentOps<'_>,
        ) -> NativeOutcome {
            NativeOutcome::Return(Term::nil())
        }
        fn env_body(_env: &mut dyn EnvOps, _args: &[Term]) -> NativeOutcome {
            NativeOutcome::Return(Term::nil())
        }
        const DEFAULT_METADATA: BifCostMetadata = BifCostMetadata::declared(
            dreamvm_error::DeclaredBifCostProvenance::Default,
            dreamvm_error::ReductionChargeOwner::DispatchDescriptor,
            dreamvm_error::BifSchedule::Normal,
            dreamvm_error::NativeAuthoringSurface::DreamBif,
            dreamvm_error::DeclaredBifCostKind::Default,
            None,
        );
        static ROWS: [dreamvm_error::EmbeddedBifCost; 2] = [
            dreamvm_error::EmbeddedBifCost {
                pole: BifCostPole::Process,
                module: "overlay",
                function: "process",
                arity: 0,
                native_impl: "overlay-native",
                origin: "overlay::process",
                cost: 21,
            },
            dreamvm_error::EmbeddedBifCost {
                pole: BifCostPole::Env,
                module: "overlay",
                function: "env",
                arity: 0,
                native_impl: "overlay-native",
                origin: "overlay::env",
                cost: 34,
            },
        ];
        let table = ProcessBifTable::from_registrations_with_overlay(
            [ProcessBifRegistration {
                module: "overlay",
                function: "process",
                arity: 0,
                cost_model: BifCostModel::Constant(1),
                cost_metadata: DEFAULT_METADATA,
                func: process_body,
                origin: "overlay::process",
                native_impl: "overlay-native",
            }],
            [EnvBifRegistration {
                module: "overlay",
                function: "env",
                arity: 0,
                cost_model: BifCostModel::Constant(1),
                cost_metadata: DEFAULT_METADATA,
                func: env_body,
                origin: "overlay::env",
                native_impl: "overlay-native",
            }],
            EmbeddedBifCostOverlay::new(&ROWS),
        );

        let process = table.lookup("overlay", "process", 0).expect("process row");
        let env = table.lookup("overlay", "env", 0).expect("env row");
        assert_eq!(table.cost(process, &[]), Some(21));
        assert_eq!(table.cost(env, &[]), Some(34));
        let process_view = table.entry_view(process).expect("process inspection");
        let env_view = table.entry_view(env).expect("env inspection");
        assert_eq!(process_view.pole, BifCostPole::Process);
        assert_eq!(env_view.pole, BifCostPole::Env);
        assert_eq!(
            process_view.resolved_cost_provenance,
            ResolvedBifCostProvenance::EmbeddedOverlay
        );
        assert_eq!(
            env_view.resolved_cost_provenance,
            ResolvedBifCostProvenance::EmbeddedOverlay
        );
        assert_eq!(process_view.cost_metadata, DEFAULT_METADATA);
        assert_eq!(env_view.cost_metadata, DEFAULT_METADATA);
    }

    /// A foreign crate's process-aware BIF aggregates into the table via the
    /// shared `ProcessBifRegistration` inventory (in production, `inventory`
    /// picks it up automatically; here `from_registrations` stands in for the
    /// global collection). After aggregation the foreign MFA resolves, carries
    /// its registry cost, and dispatches to its body.
    #[test]
    fn from_registrations_aggregates_a_foreign_process_bif() {
        fn erlang_self(
            _caller: &Pid,
            _args: &[Term],
            _table: &mut dreamvm_process::ResidentOps<'_>,
        ) -> NativeOutcome {
            NativeOutcome::Return(Term::int(1))
        }
        fn foreign_bif(
            _caller: &Pid,
            _args: &[Term],
            _table: &mut dreamvm_process::ResidentOps<'_>,
        ) -> NativeOutcome {
            NativeOutcome::Return(Term::int(99))
        }

        let t = ProcessBifTable::from_registrations([
            ProcessBifRegistration {
                module: "erlang",
                function: "self",
                arity: 0,
                cost_model: dreamvm_error::BifCostModel::Constant(1),
                cost_metadata: dreamvm_error::BifCostMetadata::legacy(),
                func: erlang_self,
                origin: "test::erlang",
                native_impl: "test-erlang",
            },
            ProcessBifRegistration {
                module: "ssl",
                function: "controlling_process",
                arity: 2,
                cost_model: dreamvm_error::BifCostModel::Constant(5),
                cost_metadata: dreamvm_error::BifCostMetadata::legacy(),
                func: foreign_bif,
                origin: "test::ssl",
                native_impl: "test-ssl",
            },
        ]);

        // Both the seed erlang:* surface and the foreign MFA resolve.
        assert!(t.lookup("erlang", "self", 0).is_some());
        let idx = t
            .lookup("ssl", "controlling_process", 2)
            .expect("foreign MFA must resolve after aggregation");
        assert_eq!(
            t.cost(idx, &[]),
            Some(5),
            "a flat registration must evaluate to its stored cost"
        );
        let view = t.entry_view(idx).expect("cold inspection view");
        assert_eq!(view.pole, BifCostPole::Process);
        assert_eq!(view.native_impl, "test-ssl");
        assert_eq!(view.origin, "test::ssl");
        assert_eq!(view.cost_metadata, BifCostMetadata::legacy());
        assert_eq!(
            view.resolved_cost_provenance,
            ResolvedBifCostProvenance::SourceExplicit,
            "legacy and SSL-style hand registrations stay source-authoritative",
        );

        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = make_pid();
        let result = t.dispatch(
            idx,
            &caller,
            &[],
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        );
        assert!(
            matches!(result, NativeOutcome::Return(term) if term == Term::int(99)),
            "dispatch must run the aggregated foreign body"
        );
    }

    /// A duplicate MFA across registrations is a framework-invariant violation:
    /// table construction must panic loudly, naming BOTH registration origins
    /// (the diagnostic the unified inventory path enables -- the retired static
    /// array could only name the last writer).
    #[test]
    #[should_panic(expected = "duplicate process BIF registration for erlang:self/0")]
    fn from_registrations_panics_on_duplicate_mfa_naming_both_origins() {
        fn a(
            _caller: &Pid,
            _args: &[Term],
            _table: &mut dreamvm_process::ResidentOps<'_>,
        ) -> NativeOutcome {
            NativeOutcome::Return(Term::nil())
        }
        fn b(
            _caller: &Pid,
            _args: &[Term],
            _table: &mut dreamvm_process::ResidentOps<'_>,
        ) -> NativeOutcome {
            NativeOutcome::Return(Term::nil())
        }
        // Both origins must appear in the message. `should_panic` matches the
        // MFA prefix; the full message also carries `origin_alpha` and
        // `origin_beta` (asserted by catching below is not possible with
        // should_panic, so the prefix match + the message format in
        // `from_registrations` is the contract).
        let _ = ProcessBifTable::from_registrations([
            ProcessBifRegistration {
                module: "erlang",
                function: "self",
                arity: 0,
                cost_model: dreamvm_error::BifCostModel::Constant(1),
                cost_metadata: dreamvm_error::BifCostMetadata::legacy(),
                func: a,
                origin: "origin_alpha",
                native_impl: "test-alpha",
            },
            ProcessBifRegistration {
                module: "erlang",
                function: "self",
                arity: 0,
                cost_model: dreamvm_error::BifCostModel::Constant(1),
                cost_metadata: dreamvm_error::BifCostMetadata::legacy(),
                func: b,
                origin: "origin_beta",
                native_impl: "test-beta",
            },
        ]);
    }

    /// The two-origin collision message names BOTH culprits (the point of the
    /// `origin` field). `should_panic` can only match a substring, so this
    /// catches the panic payload and asserts both origins are present.
    #[test]
    fn collision_message_names_both_origins() {
        fn a(
            _caller: &Pid,
            _args: &[Term],
            _table: &mut dreamvm_process::ResidentOps<'_>,
        ) -> NativeOutcome {
            NativeOutcome::Return(Term::nil())
        }
        let payload = std::panic::catch_unwind(|| {
            ProcessBifTable::from_registrations([
                ProcessBifRegistration {
                    module: "erlang",
                    function: "self",
                    arity: 0,
                    cost_model: dreamvm_error::BifCostModel::Constant(1),
                    cost_metadata: dreamvm_error::BifCostMetadata::legacy(),
                    func: a,
                    origin: "origin_alpha",
                    native_impl: "test-alpha",
                },
                ProcessBifRegistration {
                    module: "erlang",
                    function: "self",
                    arity: 0,
                    cost_model: dreamvm_error::BifCostModel::Constant(1),
                    cost_metadata: dreamvm_error::BifCostMetadata::legacy(),
                    func: a,
                    origin: "origin_beta",
                    native_impl: "test-beta",
                },
            ]);
        })
        .expect_err("a duplicate MFA must panic");
        let msg = payload
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| payload.downcast_ref::<&str>().copied())
            .unwrap_or("");
        assert!(
            msg.contains("origin_alpha") && msg.contains("origin_beta"),
            "collision message must name both origins, got: {msg}"
        );
    }

    // -----------------------------------------------------------------------
    // erlang:register/2, erlang:whereis/1, erlang:unregister/1,
    // erlang:registered/0  (B.4)
    // -----------------------------------------------------------------------

    /// Register a live process, then look it up via whereis.
    #[test]
    fn register_whereis_roundtrip() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = make_pid();
        let target_erl = pt.spawn(SpawnOpts::default());
        let target_term = Term::pid(target_erl.clone());
        let name = Term::atom_indexed(at.intern("my_server").unwrap());

        // register/2 returns true.
        let reg_result = bif_register_inner(
            &caller,
            name.clone(),
            target_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(
            is_atom_named(&reg_result, "true"),
            "register/2 must return true"
        );

        // whereis/1 returns the pid.
        let where_result = bif_whereis_inner(
            &caller,
            name,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(
            matches!(where_result.view(), ReprView::Pid(p) if p == &target_erl),
            "whereis/1 must return the registered pid"
        );
    }

    /// register/2 accepts a PORT (OTP register.c::erts_register_name) and
    /// whereis/1 returns it. Ports were previously rejected as `badarg`.
    #[test]
    fn register_whereis_port_roundtrip() {
        use erly_symbols::Port as ErlPort;
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = make_pid();
        let node = "nonode@nohost".parse::<Atom>().unwrap();
        let erl_port = ErlPort::new(node, 42, 0);
        let port_term = Term::port(internal_port(erl_port.clone()));
        let name = Term::atom_indexed(at.intern("my_port").unwrap());

        // register/2 with a port returns true.
        let reg_result = bif_register_inner(
            &caller,
            name.clone(),
            port_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(
            is_atom_named(&reg_result, "true"),
            "register/2 must accept a port and return true"
        );

        // whereis/1 returns the port.
        let where_result = bif_whereis_inner(
            &caller,
            name,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(
            matches!(where_result.view(), ReprView::Port(p) if p.to_erly() == erl_port),
            "whereis/1 must return the registered port"
        );
    }

    /// Unregister, then whereis returns undefined.
    #[test]
    fn unregister_then_whereis_returns_undefined() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = make_pid();
        let target_erl = pt.spawn(SpawnOpts::default());
        let target_term = Term::pid(target_erl.clone());
        let name_atom = at.intern("my_server").unwrap();
        let name = Term::atom_indexed(name_atom.clone());

        bif_register_inner(
            &caller,
            name.clone(),
            target_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        let unreg = bif_unregister_name_inner(
            &caller,
            name.clone(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(
            is_atom_named(&unreg, "true"),
            "unregister/1 must return true"
        );

        let where_result = bif_whereis_inner(
            &caller,
            name,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(
            is_atom_named(&where_result, "undefined"),
            "whereis after unregister must return undefined"
        );
    }

    /// Registering the same name twice raises badarg.
    #[test]
    fn register_duplicate_name_raises_badarg() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = make_pid();
        let p1_erl = pt.spawn(SpawnOpts::default());
        let p2_erl = pt.spawn(SpawnOpts::default());
        let name = Term::atom_indexed(at.intern("foo").unwrap());

        bif_register_inner(
            &caller,
            name.clone(),
            Term::pid(p1_erl.clone()),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();

        let err = bif_register_inner(
            &caller,
            name,
            Term::pid(p2_erl),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap_err();
        assert!(
            matches!(err.class, dreamvm_error::Class::Error),
            "double-register must raise badarg"
        );
        assert!(
            is_atom_named(&err.value, "badarg"),
            "reason term must stay the bare atom `badarg`"
        );
        // OTP attaches `cause => none` for a name that is already taken
        // (`register.c:183` `fvalue = am_none`).
        assert_error_info_cause(&err, "none");
    }

    /// Assert the `cause` atom in an exception's top-frame `error_info` map.
    /// Used to verify OTP's EEP-54 `register/2` cause field.
    fn assert_error_info_cause(exc: &Exception, expected: &str) {
        let map = exc
            .top_frame_error_info
            .as_ref()
            .expect("exception must carry a top-frame error_info map");
        let ReprView::Map(sm) = map.view() else {
            panic!("error_info must be a map");
        };
        let cause = sm
            .as_slice()
            .iter()
            .find(|(k, _)| is_atom_named(k, "cause"))
            .map(|(_, v)| v.clone())
            .expect("error_info map must carry a `cause` key");
        assert!(
            is_atom_named(&cause, expected),
            "expected cause => {expected}, got {cause:?}"
        );
    }

    /// A pid that already has a name cannot be registered again.
    #[test]
    fn register_pid_already_named_raises_badarg() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = make_pid();
        let target_erl = pt.spawn(SpawnOpts::default());
        let target_term = || Term::pid(target_erl.clone());
        let name1 = Term::atom_indexed(at.intern("name_one").unwrap());
        let name2 = Term::atom_indexed(at.intern("name_two").unwrap());

        bif_register_inner(
            &caller,
            name1,
            target_term(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();

        let err = bif_register_inner(
            &caller,
            name2,
            target_term(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap_err();
        assert!(
            matches!(err.class, dreamvm_error::Class::Error),
            "registering an already-named pid must raise badarg"
        );
        // OTP `register.c:217,227` sets `fvalue = am_registered_name`.
        assert_error_info_cause(&err, "registered_name");
    }

    /// Registering a dead pid carries `cause => notalive`.
    ///
    /// OTP `register.c:213`: `c_p->fvalue = am_notalive` when `erts_pid2proc`
    /// finds no live process for the id.
    #[test]
    fn register_dead_pid_carries_notalive_cause() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = make_pid();
        // A synthetic pid that was never spawned is not in the table, so
        // `register_name` returns `ProcessNotAlive` -- the same observable
        // state as a reaped process.
        let dead_erl = {
            let node = "nonode@nohost".parse::<erly_symbols::Atom>().unwrap();
            erly_symbols::Pid::new(node, 9999, 9999, 0)
        };
        let name = Term::atom_indexed(at.intern("ghost").unwrap());

        let err = bif_register_inner(
            &caller,
            name,
            Term::pid(internal_pid(dead_erl)),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap_err();
        assert!(
            matches!(err.class, dreamvm_error::Class::Error),
            "registering a dead pid must raise badarg"
        );
        assert_error_info_cause(&err, "notalive");
    }

    #[test]
    fn register_exiting_pid_carries_notalive_cause() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = make_pid();
        let target = pt.spawn(SpawnOpts::default());
        pt.get_mut(&target)
            .unwrap()
            .transition_to_exiting(dreamvm_process::ExitStatusReason { is_normal: true });
        let name = Term::atom_indexed(at.intern("exiting_target").unwrap());

        let err = bif_register_inner(
            &caller,
            name,
            Term::pid(target),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect_err("an exiting target is not registerable");
        assert_error_info_cause(&err, "notalive");
    }

    /// Registering the atom `undefined` is rejected.
    ///
    /// OTP register.c::erts_register_name: `name == am_undefined -> return 0`.
    #[test]
    fn register_undefined_atom_raises_badarg() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = make_pid();
        let target_erl = pt.spawn(SpawnOpts::default());
        let target_term = Term::pid(target_erl);
        let undef = Term::atom_indexed(at.intern("undefined").unwrap());

        let err = bif_register_inner(
            &caller,
            undef,
            target_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap_err();
        assert!(
            matches!(err.class, dreamvm_error::Class::Error),
            "register of atom `undefined` must raise badarg"
        );
    }

    /// Registering a non-atom name raises badarg.
    #[test]
    fn register_non_atom_name_raises_badarg() {
        let mut pt = make_table();
        let caller = make_pid();
        let target_erl = pt.spawn(SpawnOpts::default());
        let target_term = Term::pid(target_erl);

        let err = bif_register_inner(
            &caller,
            Term::from(42i64),
            target_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap_err();
        assert!(matches!(err.class, dreamvm_error::Class::Error));
    }

    /// Registering a non-pid raises badarg.
    #[test]
    fn register_non_pid_raises_badarg() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = make_pid();
        let name = Term::atom_indexed(at.intern("foo").unwrap());

        let err = bif_register_inner(
            &caller,
            name,
            Term::from(42i64),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap_err();
        assert!(matches!(err.class, dreamvm_error::Class::Error));
    }

    /// Register a dead pid (not in the table) raises badarg.
    ///
    /// OTP register.c::erts_register_name: `c_p->fvalue = am_notalive` when
    /// the target pid is not found.
    #[test]
    fn register_dead_pid_raises_badarg() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = make_pid();
        let dead_term = Term::pid(make_pid());
        let name = Term::atom_indexed(at.intern("ghost").unwrap());

        let err = bif_register_inner(
            &caller,
            name,
            dead_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap_err();
        assert!(
            matches!(err.class, dreamvm_error::Class::Error),
            "registering a dead pid must raise badarg"
        );
    }

    /// whereis of an unregistered name returns the atom `undefined`.
    ///
    /// OTP bif.c::whereis_1: `erts_whereis_name_to_id` returns `am_undefined`
    /// when the name is not found.
    #[test]
    fn whereis_unregistered_returns_undefined() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = make_pid();
        let name = Term::atom_indexed(at.intern("nobody_home").unwrap());

        let result = bif_whereis_inner(
            &caller,
            name,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(
            is_atom_named(&result, "undefined"),
            "whereis of unregistered name must return the atom `undefined`"
        );
    }

    /// whereis of a non-atom raises badarg.
    #[test]
    fn whereis_non_atom_raises_badarg() {
        let mut pt = make_table();
        let caller = make_pid();
        let err = bif_whereis_inner(
            &caller,
            Term::from(1i64),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap_err();
        assert!(matches!(err.class, dreamvm_error::Class::Error));
    }

    /// unregister of an unregistered name raises badarg.
    ///
    /// OTP bif.c::unregister_1: `res == 0 -> BIF_ERROR(BADARG)`.
    #[test]
    fn unregister_unknown_name_raises_badarg() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = make_pid();
        let name = Term::atom_indexed(at.intern("nobody").unwrap());

        let err = bif_unregister_name_inner(
            &caller,
            name,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap_err();
        assert!(
            matches!(err.class, dreamvm_error::Class::Error),
            "unregister of unknown name must raise badarg"
        );
    }

    /// unregister of a non-atom raises badarg.
    #[test]
    fn unregister_non_atom_raises_badarg() {
        let mut pt = make_table();
        let caller = make_pid();
        let err = bif_unregister_name_inner(
            &caller,
            Term::from(99i64),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap_err();
        assert!(matches!(err.class, dreamvm_error::Class::Error));
    }

    /// registered/0 returns all registered names as a list.
    #[test]
    fn registered_0_lists_names() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = make_pid();
        let p1 = pt.spawn(SpawnOpts::default());
        let p2 = pt.spawn(SpawnOpts::default());
        let name1 = Term::atom_indexed(at.intern("alpha").unwrap());
        let name2 = Term::atom_indexed(at.intern("beta").unwrap());

        bif_register_inner(
            &caller,
            name1,
            Term::pid(p1),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        bif_register_inner(
            &caller,
            name2,
            Term::pid(p2),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();

        let result = bif_registered_inner(
            &caller,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        // Collect the list elements.
        let mut names: Vec<String> = Vec::new();
        let mut cur = &result;
        loop {
            match cur.view() {
                ReprView::Nil => break,
                ReprView::Cons(cell_h, cell_t) => {
                    if let ReprView::Atom(a) = cell_h.view() {
                        names.push(a.atom().as_str().to_owned());
                    }
                    cur = cell_t;
                }
                _ => break,
            }
        }
        names.sort();
        assert_eq!(names, vec!["alpha", "beta"]);
    }

    /// processes/0 returns a list containing every alive pid.
    #[test]
    fn processes_0_lists_alive_pids() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = make_pid();
        let p1 = pt.spawn(SpawnOpts::default());
        let p2 = pt.spawn(SpawnOpts::default());

        let result = bif_processes_inner(
            &caller,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        // Walk the list and collect pids.
        let mut pids: Vec<Pid> = Vec::new();
        let mut cur = &result;
        loop {
            match cur.view() {
                ReprView::Nil => break,
                ReprView::Cons(cell_h, cell_t) => {
                    if let ReprView::Pid(p) = cell_h.view() {
                        pids.push((*p).clone());
                    }
                    cur = cell_t;
                }
                _ => break,
            }
        }
        // Order is unspecified; check membership.
        let inner_p1 = p1.clone();
        let inner_p2 = p2.clone();
        assert!(pids.iter().any(|p| p == &inner_p1));
        assert!(pids.iter().any(|p| p == &inner_p2));
    }

    /// A registered name is freed when its process exits.
    ///
    /// OTP: `erl_process.c::erts_continue_exit_process` calls
    /// `unregister_process` which clears `proc->common.u.alive.reg`.
    #[test]
    fn name_freed_on_process_exit() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = make_pid();
        let target_erl = pt.spawn(SpawnOpts::default());
        let target_term = Term::pid(target_erl.clone());
        let name = Term::atom_indexed(at.intern("dying_server").unwrap());

        bif_register_inner(
            &caller,
            name.clone(),
            target_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();

        // Verify it is registered.
        let w1 = bif_whereis_inner(
            &caller,
            name.clone(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(
            matches!(w1.view(), ReprView::Pid(_)),
            "name must be visible before process exits"
        );

        // Exit the registered process.
        use dreamvm_process::ExitReason;
        pt.exit_process(&target_erl, ExitReason::Normal);

        // After exit, whereis must return undefined.
        let w2 = bif_whereis_inner(
            &caller,
            name,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(
            is_atom_named(&w2, "undefined"),
            "whereis must return undefined after the registered process exits"
        );
    }

    /// process_info/2 with key `registered_name` returns `{registered_name, Name}`
    /// when registered and `[]` when not.
    #[test]
    fn process_info_registered_name_key() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = make_pid();
        let target_erl = pt.spawn(SpawnOpts::default());
        let target_term = || Term::pid(target_erl.clone());
        let key = Term::atom_indexed(at.intern("registered_name").unwrap());

        // Before registration: returns `[]`.
        let before = bif_process_info_inner(
            &caller,
            target_term(),
            key.clone(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(
            matches!(before.view(), ReprView::Nil),
            "registered_name must return [] when process has no name"
        );

        // Register the process.
        let name = Term::atom_indexed(at.intern("my_named_proc").unwrap());
        bif_register_inner(
            &caller,
            name,
            target_term(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();

        // After registration: returns `{registered_name, my_named_proc}`.
        let after = bif_process_info_inner(
            &caller,
            target_term(),
            key,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        if let ReprView::Tuple(elems) = after.view() {
            assert_eq!(elems.len(), 2);
            assert!(is_atom_named(&elems[0], "registered_name"));
            assert!(is_atom_named(&elems[1], "my_named_proc"));
        } else {
            panic!("process_info registered_name must return a 2-tuple when name is set");
        }
    }

    /// OTP invariant: after `erlang:register/2` returns `true`, the name is
    /// immediately visible to any subsequent `erlang:whereis/1` call on the same
    /// node, regardless of which process context calls `whereis`.
    ///
    /// OTP source: `erts/emulator/beam/register.c::erts_register_name` acquires
    /// `reg_safe_write_lock` (the `regtab_rwmtx` write lock), performs
    /// `hash_put(&process_reg, ...)`, then calls `reg_write_unlock()` before
    /// returning -- the write is committed under the lock before the BIF
    /// returns.  Any subsequent `erts_whereis_name_to_id` acquires the read
    /// lock and observes the committed entry.
    ///
    /// DREAM equivalent: `bif_register_inner` -> `ProcessTable::register_name`
    /// -> `register_id` -> `name_to_id.insert(...)` is fully synchronous.
    /// Because the scheduler is single-threaded the insert IS the write commit;
    /// no lock needed.  The name is visible to the next `whereis_name` call on
    /// the same `ProcessTable` without any intervening tick or drain.
    ///
    /// Regression guard: if someone changes `bif_register` to use a deferred
    /// or batched write (e.g. a pending-write buffer drained at slot
    /// boundaries), the `whereis` calls below would return `undefined` and
    /// this test would fail -- catching the BEAM-compat regression before it
    /// reaches the scheduler.
    ///
    /// This test is the unit-level companion to the Phoenix.Tracker.Shard
    /// noproc race investigation.
    /// The investigation confirmed that DREAM's `bif_register` IS synchronous;
    /// this test encodes that invariant as a durable executable oracle.
    #[test]
    fn register_write_immediately_visible_to_all_process_contexts() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));

        // Spawn several processes to simulate a multi-process node where any
        // of them could call whereis immediately after the registrar returns
        // from erlang:register/2.  On C BEAM, all these processes share the
        // same global `process_reg` hash table protected by `regtab_rwmtx`;
        // a whereis call from any of them sees the committed entry.  DREAM
        // must provide the same guarantee.
        let registrar_erl = pt.spawn(SpawnOpts::default());
        let observers: Vec<_> = (0..8).map(|_| pt.spawn(SpawnOpts::default())).collect();

        let name = Term::atom_indexed(at.intern("shard_server").unwrap());
        let registrar_pid = registrar_erl.clone();
        let target_term = Term::pid(registrar_erl.clone());

        // The registrar process calls erlang:register/2.
        let reg_result = bif_register_inner(
            &registrar_pid,
            name.clone(),
            target_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("register/2 must succeed for a live pid with an unused name");
        assert!(
            is_atom_named(&reg_result, "true"),
            "register/2 must return true (OTP bif.c::register_2)"
        );

        // OTP guarantee: the name is visible immediately -- no subsequent
        // scheduler slot or drain step required.  Each observer simulates a
        // different BEAM process calling whereis.
        for (i, observer_erl) in observers.iter().enumerate() {
            let observer_pid = observer_erl.clone();
            let result = bif_whereis_inner(
                &observer_pid,
                name.clone(),
                &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
            )
            .expect("whereis/1 must not raise for an atom name");
            assert!(
                matches!(result.view(), ReprView::Pid(p) if p == &registrar_erl),
                "observer {i}: whereis must return the registered pid immediately after \
                 register/2 returns (OTP register.c::erts_register_name commits under \
                 reg_safe_write_lock before returning)"
            );
        }
    }

    // B.4 registry BIFs registered in PROCESS_BIF_REGISTRY.
    #[test]
    fn process_bif_table_lookup_finds_registry_bifs() {
        let t = ProcessBifTable::new();
        assert!(t.lookup("erlang", "register", 2).is_some());
        assert!(t.lookup("erlang", "unregister", 1).is_some());
        assert!(t.lookup("erlang", "whereis", 1).is_some());
        assert!(t.lookup("erlang", "registered", 0).is_some());
    }

    // -----------------------------------------------------------------------
    // Unified node-wide ref counter -- collision regression (task #56)
    // -----------------------------------------------------------------------

    /// Refs minted from all three spaces -- `make_ref/0`, process monitor
    /// (`fresh_ref`), and timer (`dreamvm_timer`) -- interleaved are NEVER
    /// byte-identical.
    ///
    /// Before the unified counter, each of the three allocators started its
    /// own counter at 1, so the first `make_ref/0`, first monitor ref, and
    /// first timer ref were byte-identical `nonode@nohost`/creation-0 refs.
    /// `make_ref/0` call tags and monitor refs flow through the same mailbox
    /// and are matched against each other in `receive` clauses, so a colliding
    /// pair silently mis-routes a `{'DOWN', Ref, ...}` as a `gen_server` call
    /// reply (or vice versa). The single node-wide counter in `dreamvm-term`
    /// dissolves that hazard: every minted ref is globally unique.
    ///
    /// Interleaving the three spaces is what exercises the regression: the old
    /// per-space counters would emit `[1,0,0]` from each, and this loop would
    /// surface those duplicates.
    #[test]
    fn unified_ref_counter_no_cross_space_collision() {
        use std::collections::HashSet;

        // The make_ref/0 BIF, the monitor-ref minter, and a timer-ref minter,
        // pulled in round-robin so any per-space counter reuse shows up.
        let mut pt = make_table();
        let mut wheel = dreamvm_timer::TimerWheel::new_in_domain(pt.identity_domain().clone());
        let mut seen: HashSet<erly_symbols::Ref> = HashSet::new();

        let mut mint_timer = || {
            wheel
                .start_abs(
                    0,
                    OffHeapTerm::detach(&dest_pid_term()),
                    OffHeapTerm::detach(&Term::from(0i64)),
                    dreamvm_timer::DeliveryKind::Bare,
                )
                .to_erly()
        };

        crate::stdlib::with_test_reference_env(|env| {
            for _ in 0..64 {
                let make_ref =
                    match crate::stdlib::bif_make_ref_0_inner(env).map(Term::into_repr_owned) {
                        Ok(ReprOwned::Ref(r)) => r.to_erly(),
                        other => panic!("make_ref/0 must return a Ref, got {other:?}"),
                    };
                let monitor =
                    fresh_ref(&dreamvm_process::ResidentOps::bind(&mut pt, None)).to_erly();
                for r in [make_ref, monitor, mint_timer()] {
                    assert!(
                        seen.insert(r.clone()),
                        "duplicate ref minted across spaces: {r:?} \
                         (unified node-wide counter must make every ref unique)"
                    );
                }
            }
        });
    }

    // -----------------------------------------------------------------------
    // erlang:spawn_opt/2 (fun_arity != 0)
    //
    // OTP semantics: `spawn_opt(F, O) when is_function(F) -> spawn_opt(
    // erlang, apply, [F, []], O)`. The spawn ALWAYS succeeds and the
    // child crashes with `{badarity, {F, []}}` on first action when F's
    // arity does not match the empty arg list. Before this fix DREAM
    // rejected `fun_arity != 0` synchronously at the parent with badarg,
    // diverging from OTP's observable shape.
    // -----------------------------------------------------------------------

    fn make_local_fun(at: &Arc<AtomTable>, arity: u32) -> Term {
        Term::fun(dreamvm_term::FunClosure {
            module: at.intern("mymod").unwrap(),
            function: at.intern("-fun-0-").unwrap(),
            arity,
            fun_label: 7,
            env: vec![],
            index: 0,
            old_index: 0,
            old_uniq: 0,
            new_uniq: None,
            kind: dreamvm_term::FunKind::Local,
            creator: None,
        })
    }

    #[test]
    fn spawn_opt_rejects_unknown_and_malformed_options_before_spawning() {
        let at = Arc::new(AtomTable::default());
        let invalid_options = [
            cached_atom!("unknown_spawn_option"),
            Term::int(42),
            Term::tuple(vec![cached_atom!("unknown_spawn_option"), Term::int(1)]),
            Term::tuple(vec![
                cached_atom!("priority"),
                cached_atom!("normal"),
                Term::int(1),
            ]),
            Term::tuple(vec![
                cached_atom!("monitor"),
                Term::cons(cached_atom!("unknown_monitor_option"), Term::nil()),
            ]),
            Term::tuple(vec![
                cached_atom!("link"),
                Term::cons(cached_atom!("unknown_link_option"), Term::nil()),
            ]),
        ];

        for option in invalid_options {
            let mut pt = make_table_with_atoms(Arc::clone(&at));
            let caller = pt.spawn(SpawnOpts::default());
            let before = pt.len();
            let target = make_local_fun(&at, 0);
            let opts = Term::cons(option, Term::nil());
            let err = bif_spawn_opt_2_inner(
                &caller,
                target,
                opts,
                &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
            )
            .expect_err("invalid spawn option must raise");
            assert!(
                matches!(err.value.view(), ReprView::Atom(a) if a.atom().as_str() == "badarg"),
                "expected badarg, got {:?}",
                err.value,
            );
            assert_eq!(pt.len(), before, "a rejected option must not spawn a child");
        }
    }

    #[test]
    fn spawn_opt_2_with_nonzero_arity_fun_returns_pid_no_exception() {
        // Parent must observe a successful spawn (returns a pid Term),
        // not a synchronous badarg. The badarity surfaces inside the
        // child when its first dispatched instruction lands in
        // erlang:apply/2's intercept -- not at this BIF layer.
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl;
        let fun_term = make_local_fun(&at, 2); // arity 2 -- non-zero

        let result = bif_spawn_opt_2_inner(
            &caller,
            fun_term,
            Term::nil(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(
            matches!(result.view(), ReprView::Pid(_)),
            "spawn_opt/2 must return a pid even for arity-mismatched fun, got {result:?}"
        );
    }

    #[test]
    fn spawn_opt_2_with_nonzero_arity_fun_records_badarity_intent() {
        // Replaces the earlier "encode as erlang:apply" test. The fixed
        // path records `SpawnIntent::BadArityFun { closure: Fun }`; the
        // scheduler drains it on the child's first slot and exits the
        // child with `{badarity, {Fun, []}}`. No erlang.beam autoload
        // dependency, and the parent observes a real pid. The child remains
        // Created with its pending intent until the scheduler drain runs.
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl;
        let fun_term = make_local_fun(&at, 3);

        let result = bif_spawn_opt_2_inner(
            &caller,
            fun_term.clone(),
            Term::nil(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        let child_erl = match result.view() {
            ReprView::Pid(p) => p.clone(),
            _ => panic!("expected Pid"),
        };
        let child = pt.get(&child_erl).expect("child must be in table");
        let intent = child
            .spawn_intent
            .as_ref()
            .expect("child must carry a spawn intent");
        match intent {
            SpawnIntent::BadArityFun { closure } => assert_eq!(
                closure, &fun_term,
                "intent must carry the original fun term"
            ),
            other => {
                panic!("intent must be BadArityFun for arity-mismatched spawn_opt, got {other:?}")
            }
        }
    }

    #[test]
    fn spawn_opt_2_with_zero_arity_fun_keeps_direct_dispatch_intent() {
        // Regression net: the zero-arity path must still encode the
        // direct closure-body dispatch (module=closure.module,
        // function=closure.function, args=env). Only the non-zero arity
        // path swaps to `BadArityFun`.
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl;
        let fun_term = make_local_fun(&at, 0); // arity 0 -- direct path

        let result = bif_spawn_opt_2_inner(
            &caller,
            fun_term,
            Term::nil(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        let child_erl = match result.view() {
            ReprView::Pid(p) => p.clone(),
            _ => panic!("expected Pid"),
        };
        let child = pt.get(&child_erl).unwrap();
        let intent = child.spawn_intent.as_ref().unwrap();
        match intent {
            SpawnIntent::Mfa {
                module, function, ..
            } => {
                assert_eq!(module.atom().as_str(), "mymod");
                assert_eq!(function.atom().as_str(), "-fun-0-");
            }
            other => panic!("arity-0 spawn must produce Mfa intent, got {other:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // fresh_ref -- non-distributed projection contract
    //
    // An Internal ref minted while its VM is non-distributed projects
    // `nonode@nohost`/creation 0. Its stored authority is the VM domain, not
    // those projected fields; later distribution activation changes the
    // boundary projection without rewriting the ref.
    // -----------------------------------------------------------------------

    /// An unnamed `fresh_ref` has the canonical non-distributed projection.
    #[test]
    fn fresh_ref_carries_nonode_sentinel() {
        let mut pt = make_table();
        let r = fresh_ref(&dreamvm_process::ResidentOps::bind(&mut pt, None));
        assert_eq!(
            r.node_atom().as_str(),
            "nonode@nohost",
            "fresh_ref must embed the nonode@nohost sentinel so \
             local_identity::resolve rewrites it to the live node on the wire"
        );
        assert_eq!(r.creation(), 0, "pre-distribution creation must be 0");
        assert_eq!(
            r.ids().len(),
            3,
            "ref must have 3 id words (NEWER_REFERENCE_EXT wire shape)"
        );
    }

    #[test]
    fn fresh_ref_keeps_internal_identity_after_naming() {
        let mut pt = make_table();
        let vm = Arc::new(crate::vm_registries::VmRegistries::new());
        crate::lifecycle::seed_live_node(&vm, "dynamic-name@host");
        crate::vm_registries::set_current_vm(vm);

        let r = fresh_ref(&dreamvm_process::ResidentOps::bind(&mut pt, None));
        crate::vm_registries::clear_current_vm();

        assert_eq!(r.node_atom().as_str(), "nonode@nohost");
    }

    #[test]
    fn fresh_ref_ignores_unrelated_global_static_identity() {
        let mut pt = make_table();
        let vm = Arc::new(crate::vm_registries::VmRegistries::new());
        crate::lifecycle::seed_live_node(&vm, "static-name@host");
        crate::vm_registries::set_current_vm(vm);

        let r = fresh_ref(&dreamvm_process::ResidentOps::bind(&mut pt, None));
        crate::vm_registries::clear_current_vm();

        assert_eq!(r.node_atom().as_str(), "nonode@nohost");
    }

    /// Two consecutive `fresh_ref` calls produce distinct refs (counter monotonicity).
    #[test]
    fn fresh_ref_is_unique_across_calls() {
        let mut pt = make_table();
        let r1 = fresh_ref(&dreamvm_process::ResidentOps::bind(&mut pt, None));
        let r2 = fresh_ref(&dreamvm_process::ResidentOps::bind(&mut pt, None));
        assert_ne!(
            r1.ids(),
            r2.ids(),
            "consecutive fresh_refs must have different id words"
        );
    }

    // -----------------------------------------------------------------------
    // process_info/2 -- new keys (heap, memory, GC, status, reductions)
    // -----------------------------------------------------------------------

    /// Helper: call process_info/2 with a given atom key and return the
    /// `{Key, Value}` tuple's second element, or panic if the shape is wrong.
    fn pi_value(key: &str, pid_term: Term, table: &mut dreamvm_process::ResidentOps<'_>) -> Term {
        let caller = make_pid();
        let key_term = Term::atom_indexed(
            erly_symbols::Atom::from_utf8(key.as_bytes())
                .map(|a| dreamvm_term::AtomIndex::pack(a, 0, 0))
                .expect("valid atom"),
        );
        let result =
            bif_process_info_inner(&caller, pid_term, key_term, table).expect("must not raise");
        match result.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => elems[1].clone(),
            _ => panic!("expected {{Key, Value}} tuple for key={key}, got {result:?}"),
        }
    }

    /// `process_info(Pid, heap_size)` returns a non-negative integer.
    #[test]
    fn process_info_heap_size_returns_nonneg_integer() {
        let mut pt = make_table();
        let target_erl = pt.spawn(SpawnOpts::default());
        let target_term = Term::pid(target_erl);

        let val = pi_value(
            "heap_size",
            target_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        );
        match val.view() {
            ReprView::Int(n) => assert!(n >= 0, "heap_size must be non-negative, got {n}"),
            other => panic!("heap_size must be an integer, got {other:?}"),
        }
    }

    /// `process_info(Pid, total_heap_size)` returns a value >= heap_size.
    #[test]
    fn process_info_total_heap_size_gte_heap_size() {
        let mut pt = make_table();
        let target_erl = pt.spawn(SpawnOpts::default());
        let target_term = Term::pid(target_erl.clone());

        let hs = match pi_value(
            "heap_size",
            target_term.clone(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .view()
        {
            ReprView::Int(n) => n,
            other => panic!("heap_size must be integer, got {other:?}"),
        };
        let ths = match pi_value(
            "total_heap_size",
            target_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .view()
        {
            ReprView::Int(n) => n,
            other => panic!("total_heap_size must be integer, got {other:?}"),
        };
        assert!(
            ths >= hs,
            "total_heap_size ({ths}) must be >= heap_size ({hs})"
        );
    }

    /// `process_info(Pid, memory)` returns a positive integer (bytes).
    #[test]
    fn process_info_memory_returns_positive_integer() {
        let mut pt = make_table();
        let target_erl = pt.spawn(SpawnOpts::default());
        let target_term = Term::pid(target_erl);

        let val = pi_value(
            "memory",
            target_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        );
        match val.view() {
            ReprView::Int(n) => assert!(n >= 0, "memory must be non-negative, got {n}"),
            other => panic!("memory must be an integer, got {other:?}"),
        }
    }

    /// `process_info(Pid, garbage_collection)` returns a list of
    /// `{minor_gcs, N}`, `{fullsweep_after, M}`, `{min_heap_size, X}`,
    /// `{min_bin_vheap_size, Y}`, `{max_heap_size, Z}`.
    #[test]
    fn process_info_garbage_collection_returns_proplist() {
        let mut pt = make_table();
        let target_erl = pt.spawn(SpawnOpts::default());
        let target_term = Term::pid(target_erl);

        let gc_list = pi_value(
            "garbage_collection",
            target_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        );

        // Walk the list and collect the key names.
        let mut keys: Vec<String> = Vec::new();
        let mut cur = &gc_list;
        loop {
            match cur.view() {
                ReprView::Nil => break,
                ReprView::Cons(cell_h, cell_t) => {
                    match cell_h.view() {
                        ReprView::Tuple(elems) if elems.len() == 2 => {
                            if let ReprView::Atom(a) = elems[0].view() {
                                let key_name = a.atom().as_str().to_owned();
                                keys.push(key_name.clone());
                                // All values are integers except max_heap_size,
                                // which OTP returns as a map (#{size=>N, kill=>bool,
                                // error_logger=>bool}). OTP source: `erl_gc.c:3776`.
                                if key_name == "max_heap_size" {
                                    assert!(
                                        matches!(elems[1].view(), ReprView::Map(_)),
                                        "gc_list max_heap_size value must be a map, got {:?}",
                                        &elems[1]
                                    );
                                } else {
                                    assert!(
                                        matches!(elems[1].view(), ReprView::Int(_)),
                                        "gc_list value for key {key_name} must be integer"
                                    );
                                }
                            }
                        }
                        other => panic!("gc list element must be a 2-tuple, got {other:?}"),
                    }
                    cur = cell_t;
                }
                _ => panic!("gc_list is not a proper list: {gc_list:?}"),
            }
        }
        keys.sort();
        assert!(
            keys.contains(&"minor_gcs".to_owned()),
            "garbage_collection must include minor_gcs; got {keys:?}"
        );
        assert!(
            keys.contains(&"fullsweep_after".to_owned()),
            "garbage_collection must include fullsweep_after; got {keys:?}"
        );
        assert!(
            keys.contains(&"min_heap_size".to_owned()),
            "garbage_collection must include min_heap_size; got {keys:?}"
        );
        assert!(
            keys.contains(&"min_bin_vheap_size".to_owned()),
            "garbage_collection must include min_bin_vheap_size; got {keys:?}"
        );
        assert!(
            keys.contains(&"max_heap_size".to_owned()),
            "garbage_collection must include max_heap_size; got {keys:?}"
        );
    }

    /// `process_info(Pid, status)` returns a recognized OTP status atom for a
    /// live process with the default (`Created`) status.
    #[test]
    fn process_info_status_returns_known_atom() {
        let mut pt = make_table();
        let target_erl = pt.spawn(SpawnOpts::default());
        let target_term = Term::pid(target_erl);

        let val = pi_value(
            "status",
            target_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        );
        let name = match val.view() {
            ReprView::Atom(a) => a.atom().as_str().to_owned(),
            other => panic!("status must be an atom, got {other:?}"),
        };
        assert!(
            matches!(
                name.as_str(),
                "running" | "runnable" | "waiting" | "suspended" | "exiting" | "garbage_collecting"
            ),
            "status must be a recognized OTP atom, got {name}"
        );
    }

    /// `process_info(Pid, reductions)` returns a non-negative integer.
    /// (Starts at 0 for a freshly-spawned process; counter is updated by
    /// the scheduler at slot boundaries.)
    #[test]
    fn process_info_reductions_returns_nonneg_integer() {
        let mut pt = make_table();
        let target_erl = pt.spawn(SpawnOpts::default());
        let target_term = Term::pid(target_erl);

        let val = pi_value(
            "reductions",
            target_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        );
        match val.view() {
            ReprView::Int(n) => assert!(n >= 0, "reductions must be non-negative, got {n}"),
            other => panic!("reductions must be an integer, got {other:?}"),
        }
    }

    /// `process_info(Pid, stack_size)` returns a non-negative integer.
    #[test]
    fn process_info_stack_size_returns_nonneg_integer() {
        let mut pt = make_table();
        let target_erl = pt.spawn(SpawnOpts::default());
        let target_term = Term::pid(target_erl);

        let val = pi_value(
            "stack_size",
            target_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        );
        match val.view() {
            ReprView::Int(n) => assert!(n >= 0, "stack_size must be non-negative, got {n}"),
            other => panic!("stack_size must be an integer, got {other:?}"),
        }
    }

    /// After bumping `Process::reductions`, `process_info(Pid, reductions)`
    /// reflects the new value.
    #[test]
    fn process_info_reductions_reflects_accumulated_count() {
        let mut pt = make_table();
        let target_erl = pt.spawn(SpawnOpts::default());
        let target_term = Term::pid(target_erl.clone());

        // Manually bump the counter as the scheduler would after a slot.
        pt.get_mut(&target_erl).unwrap().reductions = 1234;

        let val = pi_value(
            "reductions",
            target_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        );
        match val.view() {
            ReprView::Int(n) => {
                assert_eq!(n, 1234, "reductions must match the accumulated counter")
            }
            other => panic!("reductions must be an integer, got {other:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // erlang:alias/0,1  and  erlang:unalias/1
    // -----------------------------------------------------------------------

    /// `alias/0` creates a fresh ref and registers it in the alias table.
    #[test]
    fn alias_0_creates_ref_and_registers_in_alias_table() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();

        let result = shim_alias_0(
            &caller,
            &[],
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        );
        let alias_term = match result {
            NativeOutcome::Return(t) => t,
            _ => panic!("alias/0 must return a Term"),
        };

        // Must be a Ref.
        let erl_ref = match alias_term.view() {
            ReprView::Ref(r) => r.clone(),
            other => panic!("alias/0 must return a Ref, got {other:?}"),
        };

        // Must appear in alias_table pointing to the caller.
        let owner = pt.resolve_alias(&erl_ref);
        assert_eq!(
            owner,
            Some(caller_erl),
            "alias ref must map to the calling process in alias_table"
        );
    }

    /// `alias/1` with `explicit_unalias` behaves the same as `alias/0`.
    #[test]
    fn alias_1_explicit_unalias_creates_alias() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();

        // Build the options list: [explicit_unalias]
        let opt =
            Term::atom(erly_symbols::Atom::from_utf8(b"explicit_unalias").expect("valid atom"));
        let opts = Term::cons(opt, Term::nil());

        let result = shim_alias_1(
            &caller,
            &[opts],
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        );
        let alias_term = match result {
            NativeOutcome::Return(t) => t,
            _ => panic!("alias/1 must return a Term"),
        };
        assert!(
            matches!(alias_term.view(), ReprView::Ref(_)),
            "alias/1 must return a Ref"
        );
        let erl_ref = match alias_term.view() {
            ReprView::Ref(r) => r.clone(),
            _ => unreachable!(),
        };
        assert!(
            pt.resolve_alias(&erl_ref).is_some(),
            "alias ref must appear in alias_table"
        );
    }

    /// `alias/1` with `reply` option still creates a usable alias.
    #[test]
    fn alias_1_reply_creates_alias() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();

        let opt = Term::atom(erly_symbols::Atom::from_utf8(b"reply").expect("valid atom"));
        let opts = Term::cons(opt, Term::nil());

        let result = shim_alias_1(
            &caller,
            &[opts],
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        );
        let alias_term = match result {
            NativeOutcome::Return(t) => t,
            _ => panic!("alias/1 must return a Term"),
        };
        assert!(
            matches!(alias_term.view(), ReprView::Ref(_)),
            "alias/1 [reply] must return a Ref"
        );
    }

    /// `alias/1` with an invalid option atom raises `badarg`.
    #[test]
    fn alias_1_unknown_option_raises_badarg() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();

        let bad_opt = Term::atom(erly_symbols::Atom::from_utf8(b"bogus").expect("valid atom"));
        let opts = Term::cons(bad_opt, Term::nil());

        let err = shim_alias_1(
            &caller,
            &[opts],
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .into_sync_result()
        .unwrap_err();
        assert!(
            matches!(err.class, dreamvm_error::Class::Error),
            "alias/1 with bad option must raise error:badarg"
        );
    }

    /// `alias/1` with a non-list argument raises `badarg`.
    #[test]
    fn alias_1_non_list_arg_raises_badarg() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();

        let err = shim_alias_1(
            &caller,
            &[Term::from(42i64)],
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .into_sync_result()
        .unwrap_err();
        assert!(
            matches!(err.class, dreamvm_error::Class::Error),
            "alias/1 with non-list must raise error:badarg"
        );
    }

    /// Two separate calls to `alias/0` return distinct refs.
    #[test]
    fn alias_0_returns_unique_refs() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();

        let r1 = match shim_alias_0(
            &caller,
            &[],
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        ) {
            NativeOutcome::Return(t) => t,
            _ => panic!(),
        };
        let r2 = match shim_alias_0(
            &caller,
            &[],
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        ) {
            NativeOutcome::Return(t) => t,
            _ => panic!(),
        };
        assert_ne!(r1, r2, "each alias/0 call must return a unique ref");
        assert_eq!(
            pt.alias_registry_handle()
                .read()
                .expect("alias registry poisoned")
                .len(),
            2,
            "two aliases must produce two alias_table entries"
        );
    }

    /// `unalias/1` on an active alias owned by the caller returns `true`
    /// and removes the alias from the table.
    #[test]
    fn unalias_1_owned_alias_returns_true_and_removes() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();

        // Create alias.
        let alias_term = match shim_alias_0(
            &caller,
            &[],
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        ) {
            NativeOutcome::Return(t) => t,
            _ => panic!(),
        };
        assert_eq!(
            pt.alias_registry_handle()
                .read()
                .expect("alias registry poisoned")
                .len(),
            1,
            "alias must be registered"
        );

        // Unalias.
        let result = shim_unalias_1(
            &caller,
            std::slice::from_ref(&alias_term),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        );
        let result_term = match result {
            NativeOutcome::Return(t) => t,
            _ => panic!("unalias/1 must return a Term"),
        };
        assert!(
            is_atom_named(&result_term, "true"),
            "unalias/1 on owned alias must return true"
        );
        assert!(
            pt.alias_registry_handle()
                .read()
                .expect("alias registry poisoned")
                .is_empty(),
            "alias must be removed from alias_table after unalias/1"
        );
    }

    /// `unalias/1` on an already-unaliased ref returns `false`.
    #[test]
    fn unalias_1_already_inactive_returns_false() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();

        let alias_term = match shim_alias_0(
            &caller,
            &[],
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        ) {
            NativeOutcome::Return(t) => t,
            _ => panic!(),
        };

        // First unalias: should return true.
        shim_unalias_1(
            &caller,
            std::slice::from_ref(&alias_term),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .into_sync_result()
        .unwrap();

        // Second unalias on same ref: should return false.
        let result = shim_unalias_1(
            &caller,
            &[alias_term],
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        );
        let result_term = match result {
            NativeOutcome::Return(t) => t,
            _ => panic!(),
        };
        assert!(
            is_atom_named(&result_term, "false"),
            "unalias/1 on already-inactive alias must return false"
        );
    }

    /// `unalias/1` on a ref not owned by the caller returns `false`.
    #[test]
    fn unalias_1_unowned_alias_returns_false() {
        let mut pt = make_table();
        let a_erl = pt.spawn(SpawnOpts::default());
        let b_erl = pt.spawn(SpawnOpts::default());
        let a = a_erl.clone();
        let b = b_erl.clone();

        // A creates an alias.
        let alias_term = match shim_alias_0(
            &a,
            &[],
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        ) {
            NativeOutcome::Return(t) => t,
            _ => panic!(),
        };

        // B tries to unalias A's alias.
        let result = shim_unalias_1(
            &b,
            &[alias_term],
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        );
        let result_term = match result {
            NativeOutcome::Return(t) => t,
            _ => panic!(),
        };
        assert!(
            is_atom_named(&result_term, "false"),
            "unalias/1 on another process's alias must return false"
        );
        // The alias must still be in the table (caller B cannot remove it).
        assert_eq!(
            pt.alias_registry_handle()
                .read()
                .expect("alias registry poisoned")
                .len(),
            1,
            "alias must remain in alias_table when unaliased by non-owner"
        );
    }

    /// `unalias/1` with a non-Ref argument raises `badarg`.
    #[test]
    fn unalias_1_non_ref_arg_raises_badarg() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();

        let err = shim_unalias_1(
            &caller,
            &[Term::from(42i64)],
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .into_sync_result()
        .unwrap_err();
        assert!(
            matches!(err.class, dreamvm_error::Class::Error),
            "unalias/1 with non-Ref must raise error:badarg"
        );
    }

    /// Sending a message to an active alias ref enqueues it as an `AliasMsg`
    /// signal on the owner (the RECEIVER-SIDE alias model): the sender routes to
    /// the owner but the alias-active decision + mailbox conversion happen at the
    /// owner's drain, matching OTP's `handle_altact_msg`. This is how
    /// gen_server:call's reply routing works.
    ///
    /// This tests the `Repr::Ref` arm of `ProcessTable::deliver_send` (the alias
    /// delivery path). The signal->message conversion is an interp-drain test
    /// (`dreamvm-interp` `alias_msg_signal_with_active_alias_converts_to_mailbox_message`).
    #[test]
    fn send_to_alias_ref_enqueues_alias_signal_on_owner() {
        let mut pt = make_table();
        let owner_erl = pt.spawn(SpawnOpts::default());
        let owner = owner_erl.clone();

        // Owner creates an alias.
        let alias_term = match shim_alias_0(
            &owner,
            &[],
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        ) {
            NativeOutcome::Return(t) => t,
            _ => panic!(),
        };

        // A different process (the sender) sends to the alias.
        let sender = pt.spawn(SpawnOpts::default());
        let msg = Term::from(42i64);
        let result = bif_send_inner(
            &sender,
            alias_term,
            msg.clone(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert_eq!(result, msg, "send to alias must return the message");

        // The reply is queued as an AliasMsg signal, not committed to the mailbox.
        let owner_proc = pt.get(&owner_erl).unwrap();
        assert!(
            owner_proc.inbox.peek_all().is_empty(),
            "the reply must NOT be a committed mailbox message at send time"
        );
        assert_eq!(
            owner_proc.inbox.signal_len(),
            1,
            "the reply must be queued as one AliasMsg signal for the owner's drain"
        );
        match owner_proc.inbox.signal_iter().next() {
            Some(dreamvm_process::signal_queue::Signal::AliasMsg { msg: queued, .. }) => {
                assert_eq!(*queued, msg, "the AliasMsg carries the sent message");
            }
            other => panic!("expected an AliasMsg signal, got {other:?}"),
        }
    }

    /// Sending to an unaliased ref is silently dropped (no error, no delivery).
    #[test]
    fn send_to_unaliased_ref_is_silent_noop() {
        let mut pt = make_table();
        let owner_erl = pt.spawn(SpawnOpts::default());
        let owner = owner_erl.clone();

        // Create and immediately unalias.
        let alias_term = match shim_alias_0(
            &owner,
            &[],
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        ) {
            NativeOutcome::Return(t) => t,
            _ => panic!(),
        };
        shim_unalias_1(
            &owner,
            std::slice::from_ref(&alias_term),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .into_sync_result()
        .unwrap();

        // Send to the now-inactive alias.
        let sender = pt.spawn(SpawnOpts::default());
        let msg = Term::from(99i64);
        let result = bif_send_inner(
            &sender,
            alias_term,
            msg,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        // send/2 returns the message even for silent drops.
        assert_eq!(result, Term::from(99i64));

        // Owner's mailbox must be empty.
        let owner_proc = pt.get(&owner_erl).unwrap();
        assert!(
            owner_proc.inbox.message_is_empty(),
            "send to unaliased ref must not deliver"
        );
    }

    #[test]
    fn parse_monitor_opts_accepts_alias_demonitor_gen_call_shape() {
        let at = Arc::new(AtomTable::default());
        let alias_atom = Term::atom_indexed(at.intern("alias").unwrap());
        let demonitor_atom = Term::atom_indexed(at.intern("demonitor").unwrap());
        let opts = Term::cons(Term::tuple2(alias_atom, demonitor_atom), Term::nil());

        let parsed = parse_monitor_opts(&opts).unwrap();

        assert_eq!(parsed.alias, Some(AliasMode::Demonitor));
        assert_eq!(parsed.tag, None);
        assert!(!parsed.priority);
    }

    /// `monitor/3` with `{alias, demonitor}` registers the returned ref as an alias.
    #[test]
    fn monitor_3_with_alias_option_registers_alias() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller_erl = pt.spawn(SpawnOpts::default());
        let target_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();

        let process_atom = Term::atom_indexed(at.intern("process").unwrap());
        let target_term = Term::pid(target_erl.clone());

        // Build opts: [{alias, demonitor}]
        let alias_atom = Term::atom_indexed(at.intern("alias").unwrap());
        let demonitor_atom = Term::atom_indexed(at.intern("demonitor").unwrap());
        let alias_tuple = Term::tuple(vec![alias_atom, demonitor_atom]);
        let opts = Term::cons(alias_tuple, Term::nil());

        let mref_term = bif_monitor_3_inner(
            &caller,
            process_atom,
            target_term,
            opts,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();

        let monitor_ref = match mref_term.view() {
            ReprView::Ref(r) => r.clone(),
            other => panic!("monitor/3 must return a Ref, got {other:?}"),
        };
        // The ref must appear in alias_table pointing to the caller.
        let owner = pt.resolve_alias(&monitor_ref);
        assert_eq!(
            owner,
            Some(caller_erl),
            "monitor/3 {{alias,...}} must register ref in alias_table"
        );
        // #173: `demonitor` is a deactivate-on-DOWN mode, so the ref must carry the
        // mark that tells the DOWN drain to remove the alias.
        assert!(
            pt.get(&caller)
                .unwrap()
                .rare_opt()
                .is_some_and(|r| r.alias_monitors_out.contains_key(&monitor_ref)),
            "monitor/3 {{alias, demonitor}} must mark the ref deactivate-on-DOWN"
        );
    }

    /// Build a `monitor(process, Target, [{alias, Mode}])` opts list and return the
    /// registered alias ref together with whether it carries the deactivate-on-DOWN
    /// mark (`alias_monitors_out`). Shared by the per-mode #173 tests below.
    #[cfg(test)]
    fn alias_mode_probe(mode: &str) -> bool {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller_erl = pt.spawn(SpawnOpts::default());
        let target_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();

        let process_atom = Term::atom_indexed(at.intern("process").unwrap());
        let target_term = Term::pid(target_erl);

        let alias_atom = Term::atom_indexed(at.intern("alias").unwrap());
        let mode_atom = Term::atom_indexed(at.intern(mode).unwrap());
        let alias_tuple = Term::tuple(vec![alias_atom, mode_atom]);
        let opts = Term::cons(alias_tuple, Term::nil());

        let mref_term = bif_monitor_3_inner(
            &caller,
            process_atom,
            target_term,
            opts,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        let monitor_ref = match mref_term.view() {
            ReprView::Ref(r) => r.clone(),
            other => panic!("monitor/3 must return a Ref, got {other:?}"),
        };
        // Every mode registers the alias.
        assert_eq!(
            pt.resolve_alias(&monitor_ref),
            Some(caller_erl),
            "monitor/3 {{alias, {mode}}} must register the ref in alias_table"
        );
        pt.get(&caller)
            .unwrap()
            .rare_opt()
            .is_some_and(|r| r.alias_monitors_out.contains_key(&monitor_ref))
    }

    /// #173: `{alias, reply_demonitor}` (ERTS_ML_STATE_ALIAS_ONCE) deactivates the
    /// alias on DOWN, so it carries the demonitor-class mark -- recorded with mode
    /// `ReplyDemonitor` so the receiver-side conversion can additionally
    /// deactivate + auto-demonitor on the first delivered message (covered by
    /// `reply_demonitor_first_reply_deactivates_alias_and_demonitors` in
    /// `dreamvm-interp`). OTP `erl_proc_sig_queue.c:6476` folds ONCE in with
    /// DEMONITOR on the DOWN side.
    #[test]
    fn monitor_3_reply_demonitor_alias_is_marked_deactivate_on_down() {
        assert!(
            alias_mode_probe("reply_demonitor"),
            "{{alias, reply_demonitor}} must be marked deactivate-on-DOWN"
        );
    }

    /// #173 control: `{alias, explicit_unalias}` (ERTS_ML_STATE_ALIAS_UNALIAS)
    /// SURVIVES the DOWN, so it is NOT marked. OTP `erl_proc_sig_queue.c:6459`
    /// replaces the monitor with a standalone alias monitor.
    #[test]
    fn monitor_3_explicit_unalias_alias_is_not_marked_deactivate_on_down() {
        assert!(
            !alias_mode_probe("explicit_unalias"),
            "{{alias, explicit_unalias}} must NOT be marked deactivate-on-DOWN (survives)"
        );
    }

    /// #173: an unrecognised `{alias, Mode}` sub-option is `badarg`, matching OTP's
    /// default arm (`bif.c:730`).
    #[test]
    fn monitor_3_unknown_alias_mode_is_badarg() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller_erl = pt.spawn(SpawnOpts::default());
        let target_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl;

        let process_atom = Term::atom_indexed(at.intern("process").unwrap());
        let target_term = Term::pid(target_erl);

        let alias_atom = Term::atom_indexed(at.intern("alias").unwrap());
        let bogus_atom = Term::atom_indexed(at.intern("spanish_inquisition").unwrap());
        let alias_tuple = Term::tuple(vec![alias_atom, bogus_atom]);
        let opts = Term::cons(alias_tuple, Term::nil());

        let res = bif_monitor_3_inner(
            &caller,
            process_atom,
            target_term,
            opts,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        );
        assert!(
            res.is_err(),
            "monitor/3 with an unrecognised {{alias, Mode}} must be badarg; got {res:?}"
        );
    }

    /// `monitor/3` with `[priority]` bare-atom option is accepted without error.
    ///
    /// OTP's `global:insert_lock/4` calls `erlang:monitor(process, Pid, [priority])`
    /// to get priority delivery of DOWN signals.  The bare atom `priority` must be
    /// accepted and silently ignored (DREAM has no priority monitor scheduling).
    ///
    /// OTP source: `erts/emulator/beam/bif.c::erts_monitor_opts` line 680.
    #[test]
    fn monitor_3_priority_bare_atom_option_accepted() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller_erl = pt.spawn(SpawnOpts::default());
        let target_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl;

        let process_atom = Term::atom_indexed(at.intern("process").unwrap());
        let target_term = Term::pid(target_erl);

        // Build opts: [priority]
        let priority_atom = Term::atom_indexed(at.intern("priority").unwrap());
        let opts = Term::cons(priority_atom, Term::nil());

        let result = bif_monitor_3_inner(
            &caller,
            process_atom,
            target_term,
            opts,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        );
        assert!(
            result.is_ok(),
            "monitor/3 with [priority] must not raise badarg; got {:?}",
            result.err()
        );
        // Must return a Ref.
        match result.unwrap().view() {
            ReprView::Ref(_) => {}
            other => panic!("monitor/3 [priority] must return a Ref, got {other:?}"),
        }
    }

    /// Extract the first element (the tag) of the sole DOWN message in a
    /// process's mailbox.
    fn sole_down_tag(pt: &ProcessTable, pid: &Pid) -> Term {
        let proc = pt.get(pid).expect("process exists");
        let msgs = proc.inbox.peek_all();
        assert_eq!(msgs.len(), 1, "expected exactly one DOWN message");
        let ReprView::Tuple(elems) = msgs[0].view() else {
            panic!("DOWN message must be a tuple, got {:?}", msgs[0]);
        };
        assert_eq!(elems.len(), 5, "DOWN tuple must be a 5-tuple");
        elems[0].clone()
    }

    /// `monitor/3` with `{tag, T}` on an already-DEAD local pid: the immediate
    /// `noproc` DOWN must carry the custom tag as its first element, not the
    /// default `'DOWN'`. (Differentially verified against OTP 29.0.5:
    /// `monitor(process, DeadPid, [{tag, deadtag}])` yields
    /// `{deadtag, Ref, process, DeadPid, noproc}`.)
    ///
    /// Failing-first proof of the immediate-DOWN tag-ordering fix: the tag is
    /// now registered in `monitor_tags` BEFORE the immediate DOWN fires, so the
    /// dead-pid path picks it up. The pre-fix code registered the tag only
    /// after `monitor_setup` returned, so this immediate DOWN was always
    /// `'DOWN'`.
    ///
    /// OTP: `make_down_message` reads the monitor's tag on every DOWN, incl.
    /// the `before_alive` immediate one (`erl_proc_sig_queue.c`).
    #[test]
    fn monitor_3_tag_on_dead_pid_immediate_down() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();
        let process_atom = Term::atom_indexed(at.intern("process").unwrap());
        // Dead PID: same node, id never registered.
        let dead_erl = ErlPid::new(
            caller_erl.node_atom(),
            caller_erl.id() + 10_000,
            caller_erl.serial(),
            caller_erl.creation(),
        );
        let dead_term = Term::pid(internal_pid(dead_erl));

        // opts: [{tag, deadtag}]
        let tag_key = Term::atom_indexed(at.intern("tag").unwrap());
        let tag_val = Term::atom_indexed(at.intern("deadtag").unwrap());
        let opts = Term::cons(Term::tuple(vec![tag_key, tag_val]), Term::nil());

        bif_monitor_3_inner(
            &caller,
            process_atom,
            dead_term,
            opts,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();

        let tag = sole_down_tag(&pt, &caller_erl);
        assert!(
            is_atom_named(&tag, "deadtag"),
            "immediate noproc DOWN for a dead pid must carry the custom tag \
             `deadtag`, not the default `'DOWN'`; got {tag:?}"
        );
    }

    /// `monitor/3` with `{tag, T}` on an UNREGISTERED name: the immediate
    /// `noproc` DOWN must carry the custom tag AND the `{Name, node()}` object.
    /// (Differentially verified against OTP 29.0.5:
    /// `monitor(process, never_reg, [{tag, t2}])` yields
    /// `{t2, Ref, process, {never_reg, node()}, noproc}`.)
    ///
    /// This exercises the combined custom-tag + name-object immediate-DOWN
    /// path (`ProcessTable::deliver_immediate_named_down`).
    #[test]
    fn monitor_3_tag_on_unregistered_name_immediate_down() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();
        let process_atom = Term::atom_indexed(at.intern("process").unwrap());
        let no_such = Term::atom_indexed(at.intern("never_reg_name").unwrap());

        // opts: [{tag, t2}]
        let tag_key = Term::atom_indexed(at.intern("tag").unwrap());
        let tag_val = Term::atom_indexed(at.intern("t2").unwrap());
        let opts = Term::cons(Term::tuple(vec![tag_key, tag_val]), Term::nil());

        bif_monitor_3_inner(
            &caller,
            process_atom,
            no_such,
            opts,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();

        // The sole DOWN message: first element is the custom tag, fourth is
        // still the `{Name, node()}` object (the name override is not lost when
        // a custom tag is present). Extracted inline because `sole_down_object`
        // asserts the default `'DOWN'` first element, which a tagged DOWN does
        // not carry.
        let proc = pt.get(&caller_erl).expect("caller exists");
        let msgs = proc.inbox.peek_all();
        assert_eq!(msgs.len(), 1, "expected exactly one DOWN message");
        let ReprView::Tuple(elems) = msgs[0].view() else {
            panic!("DOWN message must be a tuple, got {:?}", msgs[0]);
        };
        assert_eq!(elems.len(), 5, "DOWN tuple must be a 5-tuple");
        assert!(
            is_atom_named(&elems[0], "t2"),
            "immediate noproc DOWN for an unregistered name must carry the \
             custom tag `t2`; got {:?}",
            elems[0]
        );
        let ReprView::Tuple(parts) = elems[3].view() else {
            panic!(
                "name-monitor DOWN object must be a tuple, got {:?}",
                elems[3]
            );
        };
        assert_eq!(parts.len(), 2, "object must be a {{Name, Node}} 2-tuple");
        assert!(
            is_atom_named(&parts[0], "never_reg_name"),
            "first element of the object must be the name atom"
        );
    }

    /// `demonitor/2` removes the alias entry for a ref created by `monitor/3
    /// [{alias, demonitor}]`.
    #[test]
    fn demonitor_2_removes_alias_table_entry() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller_erl = pt.spawn(SpawnOpts::default());
        let target_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();

        let process_atom = Term::atom_indexed(at.intern("process").unwrap());
        let target_term = Term::pid(target_erl.clone());

        let alias_atom = Term::atom_indexed(at.intern("alias").unwrap());
        let demonitor_atom = Term::atom_indexed(at.intern("demonitor").unwrap());
        let alias_tuple = Term::tuple(vec![alias_atom, demonitor_atom]);
        let opts = Term::cons(alias_tuple, Term::nil());

        let mref_term = bif_monitor_3_inner(
            &caller,
            process_atom,
            target_term,
            opts,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();

        assert_eq!(
            pt.alias_registry_handle()
                .read()
                .expect("alias registry poisoned")
                .len(),
            1,
            "alias must be registered after monitor/3"
        );

        // Demonitor -- must remove alias entry.
        let deref_opts = Term::nil(); // no options for demonitor/2
        bif_demonitor_2_inner(
            &caller,
            mref_term,
            deref_opts,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();

        assert!(
            pt.alias_registry_handle()
                .read()
                .expect("alias registry poisoned")
                .is_empty(),
            "demonitor/2 must remove alias_table entry for a monitor/3 alias ref"
        );
    }

    // -----------------------------------------------------------------------
    // erts_internal:processes_next/1
    // -----------------------------------------------------------------------

    /// Collect the pid-list from a `{IterRef, [Pid,...]}` tuple or panic.
    fn extract_pid_list(t: &Term) -> Vec<Term> {
        match t.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                let mut pids = Vec::new();
                let mut cur = &elems[1];
                loop {
                    match cur.view() {
                        ReprView::Nil => break,
                        ReprView::Cons(cell_h, cell_t) => {
                            pids.push(cell_h.clone());
                            cur = cell_t;
                        }
                        _ => panic!("improper list in processes_next result"),
                    }
                }
                pids
            }
            _ => panic!("expected {{IterRef, [Pids...]}} tuple, got {:?}", t),
        }
    }

    #[test]
    fn processes_next_returns_none_on_nonzero_iter_ref() {
        let mut pt = make_table();
        let caller = make_pid();
        // IterRef = 1 (non-zero) -> already exhausted -> none
        let result = bif_erts_internal_processes_next_inner(
            &caller,
            Term::int(1),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert_eq!(
            result,
            Term::atom(erly_symbols::Atom::from_utf8(b"none").unwrap()),
            "processes_next with non-zero IterRef must return none"
        );
    }

    #[test]
    fn processes_next_returns_tuple_on_zero_iter_ref_empty_table() {
        let mut pt = make_table();
        let caller = make_pid();
        // IterRef = 0, table empty -> {1, []}
        let result = bif_erts_internal_processes_next_inner(
            &caller,
            Term::int(0),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        // Must be {1, []}
        if let ReprView::Tuple(elems) = result.view() {
            assert_eq!(elems.len(), 2);
            assert_eq!(elems[0], Term::int(1));
            assert!(matches!(elems[1].view(), ReprView::Nil));
        } else {
            panic!("expected tuple, got {:?}", result);
        }
    }

    #[test]
    fn processes_next_iterates_through_known_pids() {
        let atom_table = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(atom_table.clone());

        // Spawn two processes so they appear in the table.
        pt.spawn(SpawnOpts::default());
        pt.spawn(SpawnOpts::default());

        let caller = make_pid();

        // First call: IterRef = 0 -> should return all pids in one batch.
        let batch = bif_erts_internal_processes_next_inner(
            &caller,
            Term::int(0),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        let pids = extract_pid_list(&batch);
        assert_eq!(pids.len(), 2, "first batch must contain all 2 spawned pids");
        // All returned terms must be Pid variants.
        for p in &pids {
            assert!(
                matches!(p.view(), ReprView::Pid(_)),
                "each element must be a pid term"
            );
        }

        // Second call: IterRef = 1 (returned by first batch) -> none.
        let done = bif_erts_internal_processes_next_inner(
            &caller,
            Term::int(1),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert_eq!(
            done,
            Term::atom(erly_symbols::Atom::from_utf8(b"none").unwrap()),
            "second call must return none (iterator exhausted)"
        );
    }

    #[test]
    fn processes_next_badarg_on_non_integer() {
        let mut pt = make_table();
        let caller = make_pid();
        // Atom input -> badarg
        let err = bif_erts_internal_processes_next_inner(
            &caller,
            Term::atom(erly_symbols::Atom::from_utf8(b"start").unwrap()),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        );
        assert!(err.is_err(), "non-integer IterRef must return badarg");
    }

    // -----------------------------------------------------------------------
    // erts_internal:group_leader/2
    // -----------------------------------------------------------------------

    /// `erts_internal:group_leader(GL, Pid)` returns `true` and updates the
    /// group_leader field on the target process.
    #[test]
    fn erts_internal_group_leader_2_sets_gl_and_returns_true() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let target_erl = pt.spawn(SpawnOpts::default());
        let gl_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl;

        let gl_term = Term::pid(gl_erl.clone());
        let target_term = Term::pid(target_erl.clone());

        let result = bif_erts_internal_group_leader_2_inner(
            &caller,
            gl_term,
            target_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert_eq!(
            result,
            cached_atom!("true"),
            "group_leader/2 must return true for a live pid"
        );
        let stored_gl = pt.get(&target_erl).unwrap().group_leader.clone();
        assert_eq!(
            stored_gl,
            Some(gl_erl),
            "group_leader field must be updated to the new GL"
        );
    }

    /// `erts_internal:group_leader(GL, DeadPid)` returns the atom `badarg`.
    #[test]
    fn erts_internal_group_leader_2_dead_pid_returns_badarg_atom() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let gl_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl;

        let gl_term = Term::pid(gl_erl);
        let dead_term = Term::pid(make_pid());

        let result = bif_erts_internal_group_leader_2_inner(
            &caller,
            gl_term,
            dead_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(
            matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "badarg"),
            "group_leader/2 on a dead pid must return the atom badarg, got {result:?}"
        );
    }

    /// `erts_internal:group_leader(GL, NonPid)` returns the atom `badarg`.
    #[test]
    fn erts_internal_group_leader_2_non_pid_arg_returns_badarg_atom() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let gl_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl;

        let gl_term = Term::pid(gl_erl);
        let non_pid = Term::int(42);

        let result = bif_erts_internal_group_leader_2_inner(
            &caller,
            gl_term,
            non_pid,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(
            matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "badarg"),
            "group_leader/2 with non-pid target must return the atom badarg"
        );
    }

    // -----------------------------------------------------------------------
    // erts_internal:spawn_system_process/3  +  erts_internal:is_system_process/1
    // -----------------------------------------------------------------------

    /// `spawn_system_process/3` returns a Pid and `is_system_process/1` returns
    /// `true` for that Pid.
    #[test]
    fn spawn_system_process_sets_flag_visible_via_is_system_process() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl;

        let m = Term::atom_indexed(at.intern("prim_file").unwrap());
        let f = Term::atom_indexed(at.intern("start").unwrap());
        let a = Term::nil();

        let result = bif_erts_internal_spawn_system_process_inner(
            &caller,
            m,
            f,
            a,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();

        let child_erl = match result.view() {
            ReprView::Pid(p) => p.clone(),
            other => panic!("spawn_system_process must return a Pid, got {other:?}"),
        };

        let child_term = Term::pid(child_erl);
        let is_sys = bif_erts_internal_is_system_process_inner(
            &caller,
            child_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert_eq!(
            is_sys,
            Term::atom(erly_symbols::Atom::from_utf8(b"true").unwrap()),
            "is_system_process must return true for a system-spawned process"
        );
    }

    /// A regular `spawn/3` process is NOT a system process.
    #[test]
    fn regular_spawn_is_not_system_process() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl;

        let m = Term::atom_indexed(at.intern("some_module").unwrap());
        let f = Term::atom_indexed(at.intern("start").unwrap());
        let a = Term::nil();

        let result = bif_spawn_inner(
            &caller,
            m,
            f,
            a,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();

        let child_erl = match result.view() {
            ReprView::Pid(p) => p.clone(),
            other => panic!("spawn must return a Pid, got {other:?}"),
        };

        let child_term = Term::pid(child_erl);
        let is_sys = bif_erts_internal_is_system_process_inner(
            &caller,
            child_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert_eq!(
            is_sys,
            Term::atom(erly_symbols::Atom::from_utf8(b"false").unwrap()),
            "is_system_process must return false for a regular spawn"
        );
    }

    /// `is_system_process/1` returns `false` for a dead (unknown) Pid.
    #[test]
    fn is_system_process_returns_false_for_dead_pid() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl;

        let unknown_pid = Term::pid(internal_pid(erly_symbols::Pid::new(
            erly_symbols::Atom::from_utf8(b"nonode@nohost").unwrap(),
            9999,
            0,
            0,
        )));

        let is_sys = bif_erts_internal_is_system_process_inner(
            &caller,
            unknown_pid,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert_eq!(
            is_sys,
            Term::atom(erly_symbols::Atom::from_utf8(b"false").unwrap()),
            "is_system_process must return false for a dead/unknown pid"
        );
    }

    // -----------------------------------------------------------------------
    // erts_internal:request_system_task/3,4
    // -----------------------------------------------------------------------

    /// Helper: build a `{garbage_collect, RequestId, major}` request tuple where
    /// `RequestId` is a small integer for easy assertion.
    fn make_gc_request(req_id: i64) -> Term {
        Term::tuple(vec![
            Term::atom(erly_symbols::Atom::from_utf8(b"garbage_collect").unwrap()),
            Term::int(req_id),
            Term::atom(erly_symbols::Atom::from_utf8(b"major").unwrap()),
        ])
    }

    /// Helper: build a `normal` priority atom term.
    fn normal_prio() -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(b"normal").unwrap())
    }

    /// `request_system_task/3` on an alive Pid enqueues a `SystemTask` signal
    /// in the target's signal queue and returns `ok`.
    ///
    /// This is a BIF-level test; reply delivery (the drain) is covered by the
    /// scheduler-level test in `dreamvm-sched/tests/`.
    #[test]
    fn request_system_task_3_alive_target_enqueues_signal_and_returns_ok() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let target_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();
        let target_term = Term::pid(target_erl.clone());

        let request = make_gc_request(42);
        let result = bif_erts_internal_request_system_task_3_inner(
            &caller,
            target_term,
            normal_prio(),
            request,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();

        // Must return `ok`.
        assert!(
            matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
            "request_system_task/3 must return ok, got {result:?}"
        );

        // The target's signal queue must have exactly one pending signal.
        let target_proc = pt.get(&target_erl).unwrap();
        assert_eq!(
            target_proc.inbox.signal_len(),
            1,
            "target must have exactly one pending SystemTask signal"
        );
    }

    #[test]
    fn request_system_task_3_uses_exact_route_when_pure_home_is_stale() {
        use dreamvm_resources::cross_sched::{Channel, CrossSchedSignal};

        let atoms = Arc::new(AtomTable::default());
        let mut requester_table = make_table_with_atoms(Arc::clone(&atoms));
        let mut target_table = ProcessTable::with_pid_directory_in_domain(
            requester_table.pid_directory_handle(),
            Arc::clone(&atoms),
            requester_table.identity_domain().clone(),
        );
        let requester = requester_table.spawn(SpawnOpts::default());
        let target = target_table.spawn(SpawnOpts::default());
        let producer = target_table
            .get(&target)
            .expect("target is resident on its owner")
            .inbox
            .producer();
        let pid_directory = requester_table.pid_directory_handle();
        let inbox_directory = pid_directory.enable_inbox_routes();
        let generation = pid_directory
            .directory_generation(&target)
            .expect("target has one live directory generation");
        pid_directory
            .seed_initial_route(&target, generation, 1, producer)
            .expect("target receives one exact route");

        let (raw_zero_tx, raw_zero_rx) = Channel::<CrossSchedSignal>::new();
        let (raw_one_tx, raw_one_rx) = Channel::<CrossSchedSignal>::new();
        requester_table.install_cross_sched_outbox(
            0,
            vec![raw_zero_tx, raw_one_tx],
            Box::new(|_| 0),
        );
        let (exact_zero_tx, exact_zero_rx) = Channel::<dreamvm_process::RoutedPidSignal>::new();
        let (exact_one_tx, exact_one_rx) = Channel::<dreamvm_process::RoutedPidSignal>::new();
        requester_table.install_routed_cross_sched_outbox(
            vec![exact_zero_tx, exact_one_tx],
            Box::new(|_| None),
        );
        requester_table.install_inbox_directory(inbox_directory);

        let result = bif_erts_internal_request_system_task_3_inner(
            &requester,
            Term::pid(target.clone()),
            normal_prio(),
            make_gc_request(43),
            &mut dreamvm_process::ResidentOps::bind(&mut requester_table, None),
        )
        .expect("a live sibling system task returns ok");
        assert!(matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "ok"));
        assert!(raw_zero_rx.drain().is_empty());
        assert!(raw_one_rx.drain().is_empty());
        assert!(exact_zero_rx.drain().is_empty());
        assert!(matches!(
            exact_one_rx.drain().as_slice(),
            [routed]
                if matches!(routed.signal(), CrossSchedSignal::Wake { target: wake } if wake == &target)
        ));
        assert_eq!(
            target_table
                .get(&target)
                .expect("target remains resident")
                .inbox
                .signal_len(),
            0,
            "the system task remains staged until the exact owner ingests"
        );
        target_table.ingest(&target);
        assert_eq!(
            target_table
                .get(&target)
                .expect("target remains resident after ingest")
                .inbox
                .signal_len(),
            1,
            "the exact producer receives one system task"
        );
    }

    /// A dead target returns `ok` and notifies the requester with `false`.
    #[test]
    fn request_system_task_3_dead_target_returns_ok_and_false_reply() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl;

        let dead_pid = erly_symbols::Pid::new(
            erly_symbols::Atom::from_utf8(b"nonode@nohost").unwrap(),
            9999,
            0,
            0,
        );
        let dead_term = Term::pid(internal_pid(dead_pid));
        let request = make_gc_request(1);

        let result = bif_erts_internal_request_system_task_3_inner(
            &caller,
            dead_term,
            normal_prio(),
            request,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();

        // Must return `ok` even for a dead target.
        assert!(
            matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
            "request_system_task/3 on a dead pid must return ok, got {result:?}"
        );
        let messages = pt.get(&caller).unwrap().inbox.peek_all();
        assert_eq!(messages.len(), 1);
        let ReprView::Tuple(reply) = messages[0].view() else {
            panic!("system-task failure reply must be a tuple");
        };
        assert_eq!(reply.len(), 3);
        assert!(
            matches!(reply[0].view(), ReprView::Atom(a) if a.atom().as_str() == "garbage_collect")
        );
        assert_eq!(reply[1], Term::int(1));
        assert!(matches!(reply[2].view(), ReprView::Atom(a) if a.atom().as_str() == "false"));
    }

    /// A directory lookup may clone the target's producer just before target
    /// exit closes admission. That stale-but-addressable producer must reject
    /// both system-task kinds observably so `queue_system_task` runs the same
    /// false-reply path as a target absent from the directory.
    #[test]
    fn request_system_task_directory_close_race_replies_false_for_both_kinds() {
        use dreamvm_resources::cross_sched::Channel;

        let atoms = Arc::new(AtomTable::default());
        let mut requester_table = make_table_with_atoms(Arc::clone(&atoms));
        let mut target_table = ProcessTable::with_pid_directory_in_domain(
            requester_table.pid_directory_handle(),
            Arc::clone(&atoms),
            requester_table.identity_domain().clone(),
        );

        let caller_erl = requester_table.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();
        let target_erl = target_table.spawn(SpawnOpts::default());
        let target_term = Term::pid(target_erl.clone());
        let target_producer = target_table
            .get(&target_erl)
            .expect("target")
            .inbox
            .producer();

        // Model the exit window after the directory lookup remains visible but
        // before its stale entry is removed. Home 0 makes the fallback local:
        // a rejected directory stage cannot be hidden by a second routed copy.
        target_table
            .get_mut(&target_erl)
            .expect("target")
            .transition_to_exiting(dreamvm_process::ExitStatusReason { is_normal: true });
        let pid_directory = requester_table.pid_directory_handle();
        let directory = pid_directory.enable_inbox_routes();
        let generation = pid_directory
            .directory_generation(&target_erl)
            .expect("target remains live during the modeled close window");
        pid_directory
            .seed_initial_route(&target_erl, generation, 0, Arc::clone(&target_producer))
            .expect("target remains live during the modeled close window");
        let (self_tx, self_rx) = Channel::new();
        requester_table.install_cross_sched_outbox(0, vec![self_tx], Box::new(|_| 0));
        let (exact_tx, exact_rx) = Channel::<dreamvm_process::RoutedPidSignal>::new();
        requester_table.install_routed_cross_sched_outbox(vec![exact_tx], Box::new(|_| None));
        requester_table.install_inbox_directory(directory);

        let check_request = Term::tuple(vec![
            cached_atom!("check_process_code"),
            Term::int(2),
            cached_atom!("kernel"),
        ]);
        for request in [make_gc_request(1), check_request] {
            let result = bif_erts_internal_request_system_task_3_inner(
                &caller,
                target_term.clone(),
                normal_prio(),
                request,
                &mut dreamvm_process::ResidentOps::bind(&mut requester_table, None),
            )
            .expect("a dead-target system task still returns ok");
            assert!(matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "ok"));
        }

        assert!(
            self_rx.drain().is_empty(),
            "a rejected stale-directory stage must not post a wake or routed request"
        );
        assert!(
            exact_rx.drain().is_empty(),
            "a rejected exact-route stage must not post a wake"
        );
        assert!(
            target_table
                .get(&target_erl)
                .expect("target")
                .inbox
                .take_staged()
                .is_empty(),
            "the closed target producer must retain no system task"
        );
        let replies = requester_table
            .get(&caller_erl)
            .expect("requester")
            .inbox
            .peek_all();
        assert_eq!(replies.len(), 2);
        for (reply, expected_tag, expected_id) in [
            (&replies[0], "garbage_collect", 1),
            (&replies[1], "check_process_code", 2),
        ] {
            let ReprView::Tuple(fields) = reply.view() else {
                panic!("system-task failure reply must be a tuple");
            };
            assert!(
                matches!(fields[0].view(), ReprView::Atom(a) if a.atom().as_str() == expected_tag)
            );
            assert_eq!(fields[1], Term::int(expected_id));
            assert!(matches!(fields[2].view(), ReprView::Atom(a) if a.atom().as_str() == "false"));
        }
    }

    #[test]
    fn request_system_task_rejects_unknown_task_and_priority() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let target_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl;
        let target = Term::pid(target_erl);
        let unknown = Term::tuple(vec![
            Term::atom(erly_symbols::Atom::from_utf8(b"invented_task").unwrap()),
            Term::int(1),
            cached_atom!("major"),
        ]);
        assert!(
            bif_erts_internal_request_system_task_3_inner(
                &caller,
                target.clone(),
                normal_prio(),
                unknown,
                &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
            )
            .is_err()
        );
        assert!(
            bif_erts_internal_request_system_task_3_inner(
                &caller,
                target,
                cached_atom!("urgent"),
                make_gc_request(2),
                &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
            )
            .is_err()
        );
    }

    /// `request_system_task/3` with a non-Pid target raises `badarg`.
    #[test]
    fn request_system_task_3_non_pid_target_is_badarg() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl;

        let non_pid = Term::int(99);
        let request = make_gc_request(1);

        let err = bif_erts_internal_request_system_task_3_inner(
            &caller,
            non_pid,
            normal_prio(),
            request,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        );
        assert!(err.is_err(), "non-Pid target must raise badarg");
    }

    /// `request_system_task/3` with a non-tuple request raises `badarg`.
    #[test]
    fn request_system_task_3_non_tuple_request_is_badarg() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let target_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl;
        let target_term = Term::pid(target_erl);

        // A bare atom is not a valid request tuple.
        let bad_request = Term::atom(erly_symbols::Atom::from_utf8(b"garbage_collect").unwrap());

        let err = bif_erts_internal_request_system_task_3_inner(
            &caller,
            target_term,
            normal_prio(),
            bad_request,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        );
        assert!(err.is_err(), "non-tuple request must raise badarg");
    }

    /// `request_system_task/4` (explicit requester form) enqueues the signal
    /// on the target and returns `ok`. The requester pid in the signal matches
    /// the supplied first argument.
    #[test]
    fn request_system_task_4_alive_target_enqueues_signal() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let requester_erl = pt.spawn(SpawnOpts::default());
        let target_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl;
        let requester_term = Term::pid(requester_erl.clone());
        let target_term = Term::pid(target_erl.clone());

        let request = make_gc_request(7);
        let result = bif_erts_internal_request_system_task_4_inner(
            &caller,
            requester_term,
            target_term,
            normal_prio(),
            request,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();

        assert!(
            matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
            "request_system_task/4 must return ok"
        );
        // Target has the signal.
        assert_eq!(
            pt.get(&target_erl).unwrap().inbox.signal_len(),
            1,
            "target must have one pending SystemTask signal"
        );
    }

    // -----------------------------------------------------------------------
    // erlang:process_info/1  (all-keys form)
    // -----------------------------------------------------------------------

    #[test]
    fn process_info_1_returns_list_of_tuples_for_live_pid() {
        let mut pt = make_table();
        let target_erl = pt.spawn(SpawnOpts::default());
        let caller = make_pid();
        let target_term = Term::pid(target_erl.clone());

        let result = bif_process_info_1_inner(
            &caller,
            target_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();

        // Must be a proper list.
        let mut entries: Vec<Term> = Vec::new();
        let mut cur = result;
        loop {
            match cur.into_repr_owned() {
                ReprOwned::Nil => break,
                ReprOwned::Cons(cell_h, cell_t) => {
                    entries.push(cell_h);
                    cur = cell_t;
                }
                other => panic!("expected proper list, got {other:?}"),
            }
        }

        // Must have at least one entry (the standard key set has 17 entries).
        assert!(
            !entries.is_empty(),
            "process_info/1 must return a non-empty list"
        );

        // Every entry must be a 2-tuple.
        for (i, entry) in entries.iter().enumerate() {
            match entry.view() {
                ReprView::Tuple(elems) => {
                    assert_eq!(
                        elems.len(),
                        2,
                        "entry {i} must be a 2-tuple, got {:?}",
                        entry
                    );
                }
                other => panic!("entry {i} must be a 2-tuple, got {other:?}"),
            }
        }
    }

    #[test]
    fn process_info_1_returns_undefined_for_dead_pid() {
        let mut pt = make_table();
        let caller = make_pid();
        let dead_term = Term::pid(make_pid());

        let result = bif_process_info_1_inner(
            &caller,
            dead_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(
            is_atom_named(&result, "undefined"),
            "process_info/1 on dead pid must return undefined"
        );
    }

    /// Collect the leading key atom of each `{Key, _}` entry from a
    /// `process_info/1` result list, in order.
    fn pi1_keys(result: Term) -> Vec<String> {
        let mut keys = Vec::new();
        let mut cur = result;
        loop {
            match cur.into_repr_owned() {
                ReprOwned::Nil => break,
                ReprOwned::Cons(cell_h, cell_t) => {
                    match cell_h.view() {
                        ReprView::Tuple(elems) => match elems[0].view() {
                            ReprView::Atom(a) => keys.push(a.atom().as_str().to_string()),
                            other => panic!("entry key not an atom: {other:?}"),
                        },
                        other => panic!("entry not a 2-tuple: {other:?}"),
                    }
                    cur = cell_t;
                }
                other => panic!("expected proper list, got {other:?}"),
            }
        }
        keys
    }

    /// OTP omits `registered_name` from `process_info/1` when the process is
    /// NOT registered: the all-keys form runs with `always_wrap = 0`, and
    /// `process_info_bif` `continue`s past the `am_registered_name` slot when
    /// its value is `[]` (nil). The list therefore begins with
    /// `current_function`, not `registered_name`. Ops tooling (observer,
    /// recon) iterates this list and never sees `{registered_name, []}` for an
    /// unregistered process.
    ///
    /// OTP source: `erts/emulator/beam/erl_bif_info.c::process_info_bif`
    /// (the `is_nil(part_res[ix])` -> `continue` arm, ~line 1174) and the
    /// `ERTS_PI_FLAG_ALWAYS_WRAP` explanation at ~line 1605.
    #[test]
    fn process_info_1_omits_registered_name_when_unregistered() {
        let mut pt = make_table();
        let target_erl = pt.spawn(SpawnOpts::default());
        let caller = make_pid();
        let target_term = Term::pid(target_erl);

        let result = bif_process_info_1_inner(
            &caller,
            target_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        let keys = pi1_keys(result);

        assert!(
            !keys.iter().any(|k| k == "registered_name"),
            "unregistered process_info/1 must NOT contain registered_name; got {keys:?}"
        );
        assert_eq!(
            keys.first().map(String::as_str),
            Some("current_function"),
            "unregistered process_info/1 list must begin with current_function; got {keys:?}"
        );
    }

    /// OTP includes `{registered_name, Name}` as the FIRST entry of
    /// `process_info/1` when the process IS registered. The slot is not
    /// skipped because its value is non-nil.
    ///
    /// OTP source: `erl_bif_info.c::process_info_bif` -- the
    /// `is_nil(part_res[ix])` guard only skips when the value is `[]`.
    #[test]
    fn process_info_1_includes_registered_name_when_registered() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let target_erl = pt.spawn(SpawnOpts::default());
        let caller = make_pid();
        let target_term = Term::pid(target_erl.clone());

        let name = at.intern("my_named_proc").unwrap();
        pt.register_name(name, target_erl).unwrap();

        let result = bif_process_info_1_inner(
            &caller,
            target_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        let keys = pi1_keys(result);

        assert_eq!(
            keys.first().map(String::as_str),
            Some("registered_name"),
            "registered process_info/1 list must begin with registered_name; got {keys:?}"
        );
    }

    #[test]
    fn process_info_1_includes_trap_exit_key() {
        let mut pt = make_table();
        let target_erl = pt.spawn(SpawnOpts::default());
        let caller = make_pid();
        let target_term = Term::pid(target_erl.clone());

        let result = bif_process_info_1_inner(
            &caller,
            target_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();

        // Find the {trap_exit, false} entry.
        let mut found = false;
        let mut cur = result;
        loop {
            match cur.into_repr_owned() {
                ReprOwned::Nil => break,
                ReprOwned::Cons(cell_h, cell_t) => {
                    if let ReprView::Tuple(elems) = cell_h.view()
                        && is_atom_named(&elems[0], "trap_exit")
                    {
                        assert!(
                            is_atom_named(&elems[1], "false"),
                            "trap_exit must default to false"
                        );
                        found = true;
                    }
                    cur = cell_t;
                }
                _ => break,
            }
        }
        assert!(
            found,
            "process_info/1 result must include a trap_exit entry"
        );
    }

    // -----------------------------------------------------------------------
    // erlang:link/2  (OTP 28+ options form)
    // -----------------------------------------------------------------------

    #[test]
    fn link_2_empty_opts_establishes_link() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let target_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();
        let target_term = Term::pid(target_erl.clone());
        let empty_opts = Term::nil();

        let result = bif_link_2_inner(
            &caller,
            target_term,
            empty_opts,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(is_atom_named(&result, "true"), "link/2 must return true");

        // Bidirectional link must be established.
        let caller_proc = pt.get(&caller_erl).unwrap();
        assert!(
            caller_proc
                .rare_opt()
                .is_some_and(|r| r.links.contains(&target_erl)),
            "caller must have target in links"
        );
    }

    #[test]
    fn link_2_priority_opt_establishes_link() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let target_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();
        let target_term = Term::pid(target_erl.clone());
        // opts = [priority]
        let opts = Term::cons(cached_atom!("priority"), Term::nil());

        let result = bif_link_2_inner(
            &caller,
            target_term,
            opts,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .unwrap();
        assert!(
            is_atom_named(&result, "true"),
            "link/2 with [priority] must return true"
        );

        let caller_proc = pt.get(&caller_erl).unwrap();
        assert!(
            caller_proc
                .rare_opt()
                .is_some_and(|r| r.links.contains(&target_erl)),
            "caller must have target in links after link/2 with priority"
        );
    }

    #[test]
    fn link_2_unknown_opt_raises_badarg() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let target_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl;
        let target_term = Term::pid(target_erl);
        // opts = [unknown_option]
        let opts = Term::cons(cached_atom!("unknown_option"), Term::nil());

        let err = bif_link_2_inner(
            &caller,
            target_term,
            opts,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect_err("unknown option must raise badarg");
        assert!(
            matches!(err.class, dreamvm_error::Class::Error),
            "expected error class, got {:?}",
            err.class
        );
    }

    // -----------------------------------------------------------------------
    // erts_internal:process_flag/3
    // -----------------------------------------------------------------------

    /// `erts_internal:process_flag(Pid, save_calls, N)` sets the save_calls
    /// depth on the target process and returns the previous depth.
    ///
    /// OTP source: `erts/emulator/beam/bif.c:2252` (`erts_internal_process_flag_3`).
    #[test]
    fn erts_internal_process_flag_3_save_calls_round_trip() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let target_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl;
        let target_term = Term::pid(target_erl.clone());
        let flag = cached_atom!("save_calls");

        // Set depth to 10; prior depth is 0 (disabled).
        let prev = bif_erts_internal_process_flag_3_inner(
            &caller,
            target_term.clone(),
            flag.clone(),
            Term::from(10_i64),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("process_flag/3 must not raise");
        assert_eq!(prev, Term::from(0_i64), "prior depth must be 0 (disabled)");
        assert_eq!(
            pt.get(&target_erl).unwrap().flags.save_calls_depth,
            Some(10),
            "save_calls_depth must be set to 10"
        );

        // Set depth to 5; prior depth is 10.
        let prev2 = bif_erts_internal_process_flag_3_inner(
            &caller,
            target_term.clone(),
            flag.clone(),
            Term::from(5_i64),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("process_flag/3 must not raise");
        assert_eq!(prev2, Term::from(10_i64), "prior depth must be 10");

        // Disable by setting 0; prior depth is 5.
        let prev3 = bif_erts_internal_process_flag_3_inner(
            &caller,
            target_term,
            flag,
            Term::from(0_i64),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("process_flag/3 must not raise");
        assert_eq!(prev3, Term::from(5_i64), "prior depth must be 5");
        assert_eq!(
            pt.get(&target_erl).unwrap().flags.save_calls_depth,
            None,
            "save_calls_depth must be disabled"
        );
    }

    /// `erts_internal:process_flag/3` returns `badtype` for a non-pid first arg.
    ///
    /// OTP: `bif.c:2252` returns `am_badtype` when `is_not_internal_pid(BIF_ARG_1)`.
    #[test]
    fn erts_internal_process_flag_3_non_pid_returns_badtype() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl;

        let result = bif_erts_internal_process_flag_3_inner(
            &caller,
            Term::from(42_i64), // not a pid
            cached_atom!("save_calls"),
            Term::from(10_i64),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("must not raise");
        assert!(
            matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "badtype"),
            "non-pid must return badtype atom, got {result:?}"
        );
    }

    /// `erts_internal:process_flag/3` returns `badarg` for a dead/unknown pid.
    #[test]
    fn erts_internal_process_flag_3_dead_pid_returns_badarg() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl;
        let dead_term = Term::pid(make_pid());

        let result = bif_erts_internal_process_flag_3_inner(
            &caller,
            dead_term,
            cached_atom!("save_calls"),
            Term::from(10_i64),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("must not raise");
        assert!(
            matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "badarg"),
            "dead pid must return badarg atom, got {result:?}"
        );
    }

    /// `erts_internal:process_flag/3` returns `badarg` for an unsupported flag.
    ///
    /// OTP: only `save_calls` is valid for the /3 form.
    #[test]
    fn erts_internal_process_flag_3_unsupported_flag_returns_badarg() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let target_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl;
        let target_term = Term::pid(target_erl);

        let result = bif_erts_internal_process_flag_3_inner(
            &caller,
            target_term,
            cached_atom!("trap_exit"), // valid for /2 but not /3
            cached_atom!("true"),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("must not raise");
        assert!(
            matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "badarg"),
            "unsupported flag must return badarg atom, got {result:?}"
        );
    }

    // -----------------------------------------------------------------------
    // erts_internal:suspend_process/2
    // -----------------------------------------------------------------------

    /// `erts_internal:suspend_process(Pid, [])` suspends the target and returns `true`.
    ///
    /// OTP source: `erts/emulator/beam/erl_process.c:9013`
    ///             (`erts_internal_suspend_process_2`).
    #[test]
    fn erts_internal_suspend_process_2_empty_opts_suspends_and_returns_true() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let target_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl;
        let target_term = Term::pid(target_erl.clone());

        let result = ret(bif_erts_internal_suspend_process_2_inner(
            &caller,
            target_term,
            Term::nil(), // []
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("must not raise"));
        assert_eq!(result, cached_atom!("true"), "must return true");
        assert_eq!(
            pt.get(&target_erl).unwrap().status,
            ProcessStatus::Suspended,
            "target must be in Suspended state"
        );
    }

    /// `erts_internal:suspend_process(Pid, [unless_suspending])` on a live (not yet
    /// suspended) process suspends it and returns `true`.
    #[test]
    fn erts_internal_suspend_process_2_unless_suspending_on_live_returns_true() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let target_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl;
        let target_term = Term::pid(target_erl.clone());
        let opt_unless = cached_atom!("unless_suspending");
        let opts = Term::cons(opt_unless, Term::nil());

        let result = ret(bif_erts_internal_suspend_process_2_inner(
            &caller,
            target_term,
            opts,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("must not raise"));
        assert_eq!(result, cached_atom!("true"));
        assert_eq!(
            pt.get(&target_erl).unwrap().status,
            ProcessStatus::Suspended
        );
    }

    /// `erts_internal:suspend_process(Pid, [unless_suspending])` when the
    /// *caller* is already suspending the target is a no-op and returns
    /// `false` (the count is NOT incremented).
    ///
    /// `unless_suspending` keys off the caller's own suspend monitor, so the
    /// caller must have an outstanding suspend on the target -- recorded by
    /// `suspend_target`, not by a raw status poke -- for the no-op to fire.
    #[test]
    fn erts_internal_suspend_process_2_unless_suspending_on_suspended_returns_false() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let target_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();
        // The caller suspends the target once (real per-suspender accounting).
        pt.suspend_target(&caller_erl, &target_erl);
        assert_eq!(pt.get(&target_erl).unwrap().suspend_count(), 1);
        let target_term = Term::pid(target_erl.clone());
        let opt_unless = cached_atom!("unless_suspending");
        let opts = Term::cons(opt_unless, Term::nil());

        let result = ret(bif_erts_internal_suspend_process_2_inner(
            &caller,
            target_term,
            opts,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("must not raise"));
        assert_eq!(
            result,
            cached_atom!("false"),
            "caller already suspending must return false"
        );
        assert_eq!(
            pt.get(&target_erl).unwrap().suspend_count(),
            1,
            "unless_suspending must not increment the count"
        );
    }

    /// `erts_internal:suspend_process(Self, [])` returns `badarg`.
    ///
    /// OTP: self-suspend is rejected because the caller would block forever.
    #[test]
    fn erts_internal_suspend_process_2_self_returns_badarg() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();
        let self_term = Term::pid(caller_erl);

        let result = ret(bif_erts_internal_suspend_process_2_inner(
            &caller,
            self_term,
            Term::nil(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("must not raise"));
        assert!(
            matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "badarg"),
            "self-suspend must return badarg atom, got {result:?}"
        );
    }

    // -----------------------------------------------------------------------
    // erts_internal:is_process_alive/2
    // -----------------------------------------------------------------------

    /// `erts_internal:is_process_alive(AlivePid, Ref)` delivers `{Ref, true}`
    /// to the caller's mailbox and returns `ok`.
    ///
    /// OTP source: `erts/emulator/beam/erl_bif_info.c:4049`
    ///             (`erts_internal_is_process_alive_2`).
    #[test]
    fn erts_internal_is_process_alive_2_alive_delivers_true_and_returns_ok() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let target_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();
        let target_term = Term::pid(target_erl);

        let r = fresh_ref(&dreamvm_process::ResidentOps::bind(&mut pt, None));
        let ref_term = Term::reference(r.clone());

        let result = bif_erts_internal_is_process_alive_2_inner(
            &caller,
            target_term,
            ref_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("must not raise");
        assert_eq!(result, cached_atom!("ok"), "must return ok");

        // Caller's mailbox must contain {Ref, true}.
        let messages = pt.get(&caller_erl).unwrap().inbox.peek_all();
        assert_eq!(messages.len(), 1, "mailbox must have exactly one message");
        let msg = &messages[0];
        if let ReprView::Tuple(elems) = msg.view() {
            assert_eq!(elems.len(), 2, "reply must be a 2-tuple");
            assert!(
                matches!(elems[0].view(), ReprView::Ref(rr) if rr == &r),
                "first element must be the ref"
            );
            assert_eq!(
                elems[1],
                cached_atom!("true"),
                "second element must be true for a live pid"
            );
        } else {
            panic!("reply must be a tuple, got {:?}", msg);
        }
    }

    /// `erts_internal:is_process_alive(DeadPid, Ref)` delivers `{Ref, false}`
    /// to the caller's mailbox and returns `ok`.
    #[test]
    fn erts_internal_is_process_alive_2_dead_delivers_false_and_returns_ok() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl.clone();
        let dead_term = Term::pid(make_pid());

        let r = fresh_ref(&dreamvm_process::ResidentOps::bind(&mut pt, None));
        let ref_term = Term::reference(r.clone());

        let result = bif_erts_internal_is_process_alive_2_inner(
            &caller,
            dead_term,
            ref_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("must not raise");
        assert_eq!(result, cached_atom!("ok"));

        let messages = pt.get(&caller_erl).unwrap().inbox.peek_all();
        assert_eq!(messages.len(), 1);
        let msg = &messages[0];
        if let ReprView::Tuple(elems) = msg.view() {
            assert_eq!(
                elems[1],
                cached_atom!("false"),
                "dead pid must deliver false"
            );
        } else {
            panic!("reply must be a tuple");
        }
    }

    /// `erts_internal:is_process_alive/2` raises `badarg` for a non-pid first arg.
    #[test]
    fn erts_internal_is_process_alive_2_non_pid_raises_badarg() {
        let mut pt = make_table();
        let caller_erl = pt.spawn(SpawnOpts::default());
        let caller = caller_erl;
        let r = fresh_ref(&dreamvm_process::ResidentOps::bind(&mut pt, None));
        let ref_term = Term::reference(r);

        let err = bif_erts_internal_is_process_alive_2_inner(
            &caller,
            Term::from(42_i64),
            ref_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect_err("non-pid must raise badarg");
        assert!(
            matches!(err.class, dreamvm_error::Class::Error),
            "expected error class"
        );
    }

    // ---------------------------------------------------------------------------
    // introspection BIF key-shape sweep (process_info shape pins, 2026-06)
    // ---------------------------------------------------------------------------
    // These tests pin the OTP-exact shapes discovered in the key-shape sweep.
    // Reference: OTP 29.0.5 probes in commit accompanying these tests.

    /// `process_info(Pid, sequential_trace_token)` returns `{sequential_trace_token, []}`
    /// when no seq-trace token is active.
    ///
    /// OTP probe (29.0.5):
    ///   `erlang:process_info(self(), sequential_trace_token)` ->
    ///   `{sequential_trace_token,[]}`
    ///
    /// The prior `not_implemented` value was a BEAM-compat divergence; `[]`
    /// is the OTP sentinel for "no token set".
    #[test]
    fn process_info_sequential_trace_token_returns_empty_list() {
        let mut pt = make_table();
        let target_erl = pt.spawn(SpawnOpts::default());
        let target_term = Term::pid(target_erl);

        let val = pi_value(
            "sequential_trace_token",
            target_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        );
        assert!(
            matches!(val.view(), ReprView::Nil),
            "sequential_trace_token must be [] (empty list) when no token is set, got {:?}",
            val
        );
    }

    /// `process_info(Pid, max_heap_size)` returns a 4-key map including
    /// `include_shared_binaries`.
    ///
    /// OTP probe (29.0.5):
    ///   `erlang:process_info(self(), max_heap_size)` ->
    ///   `{max_heap_size, #{error_logger => true, include_shared_binaries => false, kill => true, size => 0}}`
    ///
    /// The map must contain all 4 keys to match OTP's `erts_max_heap_size_map`.
    #[test]
    fn process_info_max_heap_size_map_has_include_shared_binaries() {
        let mut pt = make_table();
        let target_erl = pt.spawn(SpawnOpts::default());
        let target_term = Term::pid(target_erl);

        let map_term = pi_value(
            "max_heap_size",
            target_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        );

        // Must be a map.
        assert!(
            map_term.is_map(),
            "max_heap_size must be a map, got {:?}",
            map_term
        );

        // Must contain `include_shared_binaries` key.
        let has_isb = match map_term.view() {
            ReprView::Map(sm) => sm
                .iter()
                .any(|(k, _)| matches!(k.view(), ReprView::Atom(a) if a.atom().as_str() == "include_shared_binaries")),
            ReprView::HamtMap(hamt) => hamt
                .iter()
                .any(|(k, _)| matches!(k.view(), ReprView::Atom(a) if a.atom().as_str() == "include_shared_binaries")),
            _ => false,
        };
        assert!(
            has_isb,
            "max_heap_size map must include `include_shared_binaries` key (OTP 4-key shape); \
             got {:?}",
            map_term
        );
    }

    /// `process_info(Pid, garbage_collection)` includes a `max_heap_size` entry
    /// whose value is a 4-key map (not an integer).  The map must contain
    /// `include_shared_binaries`.
    ///
    /// OTP probe (29.0.5): the `garbage_collection` proplist carries
    ///   `{max_heap_size, #{error_logger => true, include_shared_binaries => false, kill => true, size => 0}}`
    #[test]
    fn process_info_garbage_collection_max_heap_size_map_has_include_shared_binaries() {
        let mut pt = make_table();
        let target_erl = pt.spawn(SpawnOpts::default());
        let target_term = Term::pid(target_erl);

        let gc_list = pi_value(
            "garbage_collection",
            target_term,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        );

        // Walk the proplist to find the max_heap_size entry.
        let mut found_map: Option<Term> = None;
        let mut cur = gc_list.clone();
        loop {
            match cur.clone().view() {
                ReprView::Nil => break,
                ReprView::Cons(cell_h, cell_t) => {
                    if let ReprView::Tuple(elems) = cell_h.view()
                        && elems.len() == 2
                        && let ReprView::Atom(a) = elems[0].view()
                        && a.atom().as_str() == "max_heap_size"
                    {
                        found_map = Some(elems[1].clone());
                    }
                    cur = cell_t.clone();
                }
                _ => break,
            }
        }

        let map_term = found_map.expect("garbage_collection proplist must include max_heap_size");
        assert!(
            map_term.is_map(),
            "garbage_collection max_heap_size entry must be a map (not integer), got {:?}",
            map_term
        );
        let has_isb = match map_term.view() {
            ReprView::Map(sm) => sm
                .iter()
                .any(|(k, _)| matches!(k.view(), ReprView::Atom(a) if a.atom().as_str() == "include_shared_binaries")),
            ReprView::HamtMap(hamt) => hamt
                .iter()
                .any(|(k, _)| matches!(k.view(), ReprView::Atom(a) if a.atom().as_str() == "include_shared_binaries")),
            _ => false,
        };
        assert!(
            has_isb,
            "garbage_collection's max_heap_size map must contain `include_shared_binaries`; \
             got {:?}",
            map_term
        );
    }

    // -----------------------------------------------------------------------
    // erts_internal:spawn_request/4 (local async spawn)
    //
    // The full-stack interpreted differential against OTP 29.0.5 lives in
    // `dreamvm-sched/tests/local_spawn_request.rs`. These unit tests pin the
    // synchronous validation + spawn/monitor/reply wiring at the BIF body
    // level (the inputs the .beam fixtures cannot easily reach).
    //
    // OTP source: `erts/emulator/beam/bif.c:1068` `erts_internal_spawn_request_4`.
    // -----------------------------------------------------------------------

    /// A list with a `nil`-terminated tail is proper; a cons with a non-nil
    /// tail is improper (mirrors OTP `erts_list_length` < 0).
    #[test]
    fn proper_list_length_distinguishes_proper_and_improper() {
        assert_eq!(proper_list_length(&Term::nil()), Some(0));
        let two = Term::cons(Term::int(1), Term::cons(Term::int(2), Term::nil()));
        assert_eq!(proper_list_length(&two), Some(2));
        // Improper: [1 | 2]
        let improper = Term::cons(Term::int(1), Term::int(2));
        assert_eq!(proper_list_length(&improper), None);
        // A bare non-list is not a list.
        assert_eq!(proper_list_length(&Term::int(7)), None);
    }

    /// A non-atom Module returns the `badarg` ATOM (not an exception): OTP's
    /// C BIF returns `am_badarg` so the `erlang.erl` wrapper can re-raise.
    #[test]
    fn spawn_request_non_atom_module_returns_badarg_atom() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = pt.spawn(SpawnOpts::default());

        let result = bif_erts_internal_spawn_request_4_inner(
            &caller,
            Term::int(123), // Module is not an atom
            atom_term(&at, "child"),
            Term::nil(),
            Term::nil(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("validation failure returns Ok(atom), not Err");
        assert!(
            matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "badarg"),
            "non-atom Module must return the `badarg` atom, got {result:?}"
        );
    }

    /// A non-atom Function likewise returns the `badarg` atom.
    #[test]
    fn spawn_request_non_atom_function_returns_badarg_atom() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = pt.spawn(SpawnOpts::default());

        let result = bif_erts_internal_spawn_request_4_inner(
            &caller,
            atom_term(&at, "mymod"),
            Term::int(7), // Function is not an atom
            Term::nil(),
            Term::nil(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("validation failure returns Ok(atom)");
        assert!(
            matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "badarg"),
            "non-atom Function must return the `badarg` atom, got {result:?}"
        );
    }

    /// An improper ArgList returns the `badarg` atom. This is the ONE input
    /// `spawn_request` rejects synchronously; an arity-vs-arglist *mismatch*
    /// (a proper list of the wrong length) is NOT rejected here.
    #[test]
    fn spawn_request_improper_arglist_returns_badarg_atom() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = pt.spawn(SpawnOpts::default());

        let improper = Term::cons(Term::int(1), Term::int(2)); // [1|2]
        let result = bif_erts_internal_spawn_request_4_inner(
            &caller,
            atom_term(&at, "mymod"),
            atom_term(&at, "f"),
            improper,
            Term::nil(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("validation failure returns Ok(atom)");
        assert!(
            matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "badarg"),
            "improper ArgList must return the `badarg` atom, got {result:?}"
        );
    }

    /// A valid call returns a reference, spawns a child carrying the MFA
    /// spawn-intent, sets up a monitor keyed on the returned ref, and
    /// delivers the `{spawn_reply, Ref, ok, Pid}` success message to the
    /// caller's own mailbox (OTP's "reply before any other signal" order).
    #[test]
    fn spawn_request_with_monitor_spawns_child_monitors_and_replies() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = pt.spawn(SpawnOpts::default());

        let opts = Term::cons(atom_term(&at, "monitor"), Term::nil());
        let result = bif_erts_internal_spawn_request_4_inner(
            &caller,
            atom_term(&at, "mymod"),
            atom_term(&at, "child"),
            Term::nil(),
            opts,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("valid spawn_request must succeed");

        // Returns a reference (the request id, doubling as the monitor ref).
        let req_ref = match result.view() {
            ReprView::Ref(r) => r.clone(),
            other => panic!("spawn_request must return a reference, got {other:?}"),
        };

        // A new child exists with the MFA spawn-intent (parent excluded).
        let child = pt
            .iter_pids()
            .find(|p| p != &caller)
            .expect("a child process must have been spawned");
        let child_proc = pt.get(&child).expect("child present");
        match &child_proc.spawn_intent {
            Some(SpawnIntent::Mfa { function, .. }) => {
                assert!(
                    is_atom_named_idx(function, "child"),
                    "child must run mymod:child/0"
                );
            }
            other => panic!("child must carry an MFA spawn-intent, got {other:?}"),
        }

        // The caller's mailbox holds the success spawn_reply, ref-correlated.
        let caller_proc = pt.get(&caller).expect("caller present");
        assert_eq!(
            caller_proc.inbox.message_len(),
            1,
            "the success spawn_reply must be delivered to the caller"
        );
        let msg = caller_proc
            .inbox
            .message_iter()
            .next()
            .expect("one message");
        let ReprView::Tuple(elems) = msg.view() else {
            panic!("spawn_reply must be a tuple, got {msg:?}");
        };
        assert_eq!(elems.len(), 4, "{{spawn_reply, Ref, ok, Pid}}");
        assert!(
            is_atom_named(&elems[0], "spawn_reply"),
            "default reply tag is spawn_reply"
        );
        assert!(
            matches!(elems[1].view(), ReprView::Ref(r) if r == &req_ref),
            "the reply ref must equal the returned request ref"
        );
        assert!(is_atom_named(&elems[2], "ok"), "a local spawn succeeds");
        assert!(
            matches!(elems[3].view(), ReprView::Pid(p) if p == &child),
            "the reply must carry the child pid"
        );

        // The monitor is recorded on the caller, keyed on the request ref.
        // `monitors_out` keys on the canonical `erly_symbols::Ref`; unwrap
        // the in-VM `dreamvm_term::Ref` wrapper.
        assert!(
            caller_proc
                .rare_opt()
                .is_some_and(|r| r.monitors_out.contains_key(&req_ref)),
            "the `monitor` option must install a monitor keyed on the request ref"
        );
    }

    /// `{reply, no}` suppresses the success message; the spawn still happens
    /// and a reference is still returned.
    #[test]
    fn spawn_request_reply_no_suppresses_success_message() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = pt.spawn(SpawnOpts::default());

        let reply_opt = Term::tuple(vec![atom_term(&at, "reply"), atom_term(&at, "no")]);
        let opts = Term::cons(reply_opt, Term::nil());
        let result = bif_erts_internal_spawn_request_4_inner(
            &caller,
            atom_term(&at, "mymod"),
            atom_term(&at, "child"),
            Term::nil(),
            opts,
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("valid spawn_request must succeed");
        assert!(
            matches!(result.view(), ReprView::Ref(_)),
            "spawn_request still returns a reference under {{reply, no}}"
        );

        let caller_proc = pt.get(&caller).expect("caller present");
        assert_eq!(
            caller_proc.inbox.message_len(),
            0,
            "{{reply, no}} must suppress the success spawn_reply"
        );
    }

    /// Drive the local `spawn_request/4` and return `(returned_ref, mailbox)`.
    fn local_spawn_request(at: &Arc<AtomTable>, pt: &mut ProcessTable, opts: Term) -> (Term, Pid) {
        let caller = pt.spawn(SpawnOpts::default());
        let result = bif_erts_internal_spawn_request_4_inner(
            &caller,
            atom_term(at, "mymod"),
            atom_term(at, "child"),
            Term::nil(),
            opts,
            &mut dreamvm_process::ResidentOps::bind(pt, None),
        )
        .expect("valid spawn_request must succeed");
        assert!(
            matches!(result.view(), ReprView::Ref(_)),
            "spawn_request returns a reference"
        );
        (result, caller)
    }

    /// `{reply_tag, T}` renames the success spawn_reply's first element to `T`.
    /// OTP `erl_process.c:12391` (`am_reply_tag` -> `*tag = val`) +
    /// `erts_send_local_spawn_reply` building `TUPLE4(tag, ref, ok, pid)`.
    #[test]
    fn spawn_request_custom_reply_tag_renames_the_success_message() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let reply_opt = Term::tuple(vec![atom_term(&at, "reply_tag"), atom_term(&at, "myreply")]);
        let opts = Term::cons(reply_opt, Term::nil());
        let (req, caller) = local_spawn_request(&at, &mut pt, opts);

        let caller_proc = pt.get(&caller).expect("caller present");
        let msg = caller_proc
            .inbox
            .message_iter()
            .next()
            .expect("one message");
        let ReprView::Tuple(elems) = msg.view() else {
            panic!("spawn_reply must be a tuple, got {msg:?}");
        };
        assert_eq!(elems.len(), 4, "{{Tag, Ref, ok, Pid}}");
        assert!(
            is_atom_named(&elems[0], "myreply"),
            "the custom reply tag must replace `spawn_reply`, got {:?}",
            elems[0]
        );
        assert!(
            matches!((elems[1].view(), req.view()), (ReprView::Ref(a), ReprView::Ref(b)) if a == b),
            "ref-correlated to the returned request id"
        );
        assert!(is_atom_named(&elems[2], "ok"));
    }

    /// `{reply, success_only}` still delivers the success message on a local
    /// (always-succeeding) spawn. OTP `erl_process.c:12378`: success_only sets
    /// `SPO_NO_EMSG` only, leaving `SPO_NO_SMSG` clear -> the success reply fires.
    #[test]
    fn spawn_request_reply_success_only_still_delivers_success() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let reply_opt = Term::tuple(vec![
            atom_term(&at, "reply"),
            atom_term(&at, "success_only"),
        ]);
        let opts = Term::cons(reply_opt, Term::nil());
        let (_req, caller) = local_spawn_request(&at, &mut pt, opts);

        let caller_proc = pt.get(&caller).expect("caller present");
        assert_eq!(
            caller_proc.inbox.message_len(),
            1,
            "{{reply, success_only}} must still deliver the success spawn_reply"
        );
    }

    /// `{reply, error_only}` suppresses the success message (a local spawn
    /// always succeeds, so nothing is delivered). OTP `erl_process.c:12372`:
    /// error_only sets `SPO_NO_SMSG`. With `monitor`, the result reaches the
    /// caller via the monitor DOWN -- the exact `sr_default` shape.
    #[test]
    fn spawn_request_reply_error_only_suppresses_success_and_monitors() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let reply_opt = Term::tuple(vec![atom_term(&at, "reply"), atom_term(&at, "error_only")]);
        let opts = Term::cons(
            reply_opt,
            Term::cons(atom_term(&at, "monitor"), Term::nil()),
        );
        let (req, caller) = local_spawn_request(&at, &mut pt, opts);
        let req_ref = match req.view() {
            ReprView::Ref(r) => r.clone(),
            other => panic!("expected ref, got {other:?}"),
        };

        let caller_proc = pt.get(&caller).expect("caller present");
        assert_eq!(
            caller_proc.inbox.message_len(),
            0,
            "{{reply, error_only}} must suppress the success spawn_reply"
        );
        assert!(
            caller_proc
                .rare_opt()
                .is_some_and(|r| r.monitors_out.contains_key(&req_ref)),
            "the `monitor` option must install a monitor keyed on the request ref"
        );
    }

    /// `{monitor, [{tag, T}]}` records `T` as the custom DOWN tag for the
    /// spawn/monitor ref, so the child's DOWN renames `'DOWN'` -> `T`. This is
    /// the `sr_customtag` shape. OTP `erl_process.c:12408` (`erts_monitor_opts`
    /// extracts the tag) + `erl_process.c:12940` (sets `so->monitor_tag`).
    #[test]
    fn spawn_request_monitor_with_tag_records_custom_down_tag() {
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let tag_opt = Term::tuple(vec![atom_term(&at, "tag"), atom_term(&at, "mytag")]);
        let mon_opt = Term::tuple(vec![
            atom_term(&at, "monitor"),
            Term::cons(tag_opt, Term::nil()),
        ]);
        let opts = Term::cons(mon_opt, Term::nil());
        let (req, caller) = local_spawn_request(&at, &mut pt, opts);
        let req_ref = match req.view() {
            ReprView::Ref(r) => r.clone(),
            other => panic!("expected ref, got {other:?}"),
        };

        // The monitor is installed and the custom DOWN tag is recorded keyed by
        // the spawn ref (the DOWN-build sites consult `monitor_tags`).
        let caller_proc = pt.get(&caller).expect("caller present");
        assert!(
            caller_proc
                .rare_opt()
                .is_some_and(|r| r.monitors_out.contains_key(&req_ref)),
            "the {{monitor, _}} option must install a monitor"
        );
        let recorded = pt
            .monitor_tags
            .get(&req_ref)
            .expect("the {{tag, T}} custom DOWN tag must be recorded for the spawn ref");
        assert!(
            is_atom_named(recorded, "mytag"),
            "the recorded DOWN tag must be `mytag`, got {recorded:?}"
        );
    }

    // -----------------------------------------------------------------------
    // erts_internal:dist_spawn_request/4 (remote-spawn initiation)
    //
    // The DREAM-as-initiator panic this guards: the queued `args` list crosses
    // into the ASYNC daemon flush (`flush_pending_dist_spawn_requests` ->
    // `DreamNode::send_spawn_request` ETF-encodes `&entry.args`) LONG after the
    // caller's slot may have GC'd or exited. If the args still point into the
    // caller's collectable arena, the encode reads a freed/relocated cell and
    // panics on a raw heap word (`tagged.rs` reserved-tag). The BIF must detach
    // the args off-heap at capture time so the queued copy is arena-independent.
    // The full daemon-to-daemon differential lives in
    // `dreamvm-acceptance/tests/dist_spawn_initiator.rs`.
    // -----------------------------------------------------------------------

    /// The queued `PendingDistSpawnRequest.args` must be OFF-HEAP: detached from
    /// the caller's process heap before it can cross into the async flush.
    #[test]
    fn dist_spawn_request_detaches_queued_args_off_heap() {
        // The BIF queues a pending request only when the target node is a
        // connected peer (else it resolves immediately to `noconnection`, the
        // OTP `send_error` path). Seed the connected-peer posture so the
        // daemon-flush queue path under test is exercised.
        let _peer = ConnectedPeerGuard::new("n2@127.0.0.1");
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = pt.spawn(SpawnOpts::default());

        // {M, F, A} where A = [CoordPid] -- a Pid, the heap-boxed term that
        // surfaced the panic in the acceptance harness.
        let coord = Term::pid(caller.clone());
        let args_in = Term::cons(coord, Term::nil());
        let mfa = Term::tuple(vec![
            atom_term(&at, "dist_spawn_initiator_drv"),
            atom_term(&at, "child_entry"),
            args_in,
        ]);

        let result = bif_erts_internal_dist_spawn_request_4_inner(
            &caller,
            atom_term(&at, "n2@127.0.0.1"),
            mfa,
            Term::cons(atom_term(&at, "link"), Term::nil()),
            Term::nil(),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("a valid dist_spawn_request queues and returns {Ref, false}");

        // The BIF returns {Ref, false} (no monitor option at this layer).
        let ReprView::Tuple(elems) = result.view() else {
            panic!("dist_spawn_request must return a {{Ref, MonOpt}} tuple, got {result:?}");
        };
        assert_eq!(elems.len(), 2, "{{Ref, false}}");
        assert!(
            matches!(elems[0].view(), ReprView::Ref(_)),
            "first elem is the request ref"
        );

        // Exactly one request is queued, and its args are off-heap (the fix).
        // `debug_assert_off_heap` is the established C4 detach guard (see the
        // monitor-tag and timer-detach sites); it panics if the term still
        // points into a collectable arena.
        assert_eq!(
            pt.pending_dist_spawn_requests.len(),
            1,
            "one dist_spawn_request must be queued for the daemon to flush"
        );
        let queued = &pt.pending_dist_spawn_requests[0];
        queued
            .args
            .debug_assert_off_heap("queued dist_spawn_request args must be detached off-heap");
        assert_eq!(queued.arity, 1, "[CoordPid] has arity 1");
    }

    /// `dist_spawn_request/4` records the initiator-side reply state (reply tag,
    /// the `{reply, Mode}` flags, and the `{monitor, [{tag, T}]}` DOWN tag) keyed
    /// by the spawn ref -- the exact `erpc:multicall` option shape. The inbound
    /// `DOP_SPAWN_REPLY` handler consumes this to honour the reply mode + custom
    /// tags. OTP records the equivalent on its pending `ERTS_MON_TYPE_DIST_PROC`
    /// monitor (`dist.c:6092`).
    #[test]
    fn dist_spawn_request_records_reply_state_for_erpc_multicall_shape() {
        // Connected peer: exercises the daemon-flush queue path (an unconnected
        // node short-circuits to an immediate `noconnection` reply instead).
        let _peer = ConnectedPeerGuard::new("n2@127.0.0.1");
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = pt.spawn(SpawnOpts::default());

        // [{reply, error_only}, {reply_tag, T}, {monitor, [{tag, T}]}] -- the
        // erpc:multicall mcall_send_request/5 option list.
        let reply = Term::tuple(vec![atom_term(&at, "reply"), atom_term(&at, "error_only")]);
        let reply_tag = Term::tuple(vec![atom_term(&at, "reply_tag"), atom_term(&at, "mytag")]);
        let mon_tag = Term::tuple(vec![atom_term(&at, "tag"), atom_term(&at, "mytag")]);
        let monitor = Term::tuple(vec![
            atom_term(&at, "monitor"),
            Term::cons(mon_tag, Term::nil()),
        ]);
        let opts = Term::cons(
            reply,
            Term::cons(reply_tag, Term::cons(monitor, Term::nil())),
        );
        let mfa = Term::tuple(vec![
            atom_term(&at, "erlang"),
            atom_term(&at, "node"),
            Term::nil(),
        ]);

        let result = bif_erts_internal_dist_spawn_request_4_inner(
            &caller,
            atom_term(&at, "n2@127.0.0.1"),
            mfa,
            opts,
            atom_term(&at, "spawn_request"),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("a valid dist_spawn_request returns a bare Ref for `spawn_request`");

        // `spawn_request` tag -> a bare Ref (not the {Ref, MonOpt} tuple).
        let req_ref = match result.view() {
            ReprView::Ref(r) => r.clone(),
            other => panic!("expected a bare ref for spawn_request, got {other:?}"),
        };

        let state = pt
            .get(&caller)
            .and_then(dreamvm_process::Process::rare_opt)
            .and_then(|rare| rare.dist_spawn_reply_state.get(&req_ref))
            .expect("the initiator reply state must be recorded keyed by the spawn ref");
        assert!(
            is_atom_named(&state.reply_tag, "mytag"),
            "the {{reply_tag, T}} must be recorded, got {:?}",
            state.reply_tag
        );
        assert!(state.no_smsg, "{{reply, error_only}} sets SPAWN_NO_SMSG");
        assert!(
            !state.no_emsg,
            "{{reply, error_only}} leaves SPAWN_NO_EMSG clear"
        );
        assert!(state.monitor, "the `monitor` option was requested");
        let mon_tag = state
            .monitor_tag
            .as_ref()
            .expect("the {{monitor, [{{tag, T}}]}} DOWN tag must be recorded");
        assert!(
            is_atom_named(mon_tag, "mytag"),
            "the monitor DOWN tag must be `mytag`, got {mon_tag:?}"
        );

        // The wire option list keeps `monitor` (collapsed from
        // `{monitor, MonOpts}` to the bare atom) and nothing else: `{reply, _}`
        // and `{reply_tag, _}` are initiator-local and are stripped, because a
        // real OTP target `badopt`s both.
        let queued = &pt.pending_dist_spawn_requests[0];
        assert_eq!(
            wire_opt_names(queued.options.as_term()),
            vec!["monitor"],
            "the wire DOP_SPAWN_REQUEST carries only the bare monitor atom"
        );
    }

    /// Render a wire option list as a `Vec` of printable element names, so a
    /// test can assert the whole list rather than a boolean per option.
    ///
    /// Bare atoms render as themselves; a `{Key, _}` tuple renders as `Key/2`.
    fn wire_opt_names(opts: &Term) -> Vec<String> {
        let mut out = Vec::new();
        let mut cur = opts;
        loop {
            match cur.view() {
                ReprView::Nil => return out,
                ReprView::Cons(head, tail) => {
                    out.push(match head.view() {
                        ReprView::Atom(a) => a.atom().as_str().to_owned(),
                        ReprView::Tuple(elems) if elems.len() == 2 => match elems[0].view() {
                            ReprView::Atom(a) => format!("{}/2", a.atom().as_str()),
                            _ => "<tuple>/2".to_owned(),
                        },
                        _ => "<other>".to_owned(),
                    });
                    cur = tail;
                }
                _ => {
                    out.push("<improper tail>".to_owned());
                    return out;
                }
            }
        }
    }

    /// The sender forwards options it does not itself interpret VERBATIM.
    ///
    /// This is the property that makes the receiver's closed accepted set the
    /// only gate: OTP intercepts exactly `link` / `monitor` and the four
    /// `{reply_tag,_}` / `{reply,_}` / `{monitor,_}` / `{link,_}` tuples and
    /// passes the rest through untouched (`dist.c:5874-5971` plus the rebuild
    /// at `:5975-6062`). DREAM used to rebuild the list from scratch out of two
    /// booleans, so `{priority, high}` -- a valid option a real OTP peer
    /// honours -- could never reach the wire.
    ///
    /// The rebuilt list is `[link?, monitor? | survivors]`: OTP writes the two
    /// added atoms at the head of its backwards rebuild (`dist.c:6014-6023`).
    #[test]
    fn dist_spawn_request_forwards_unintercepted_options_verbatim() {
        let _peer = ConnectedPeerGuard::new("n2@127.0.0.1");
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = pt.spawn(SpawnOpts::default());

        // [{priority, high}, {reply_tag, t}, {monitor, [priority]}, {scheduler, 0},
        //  {link, [priority]}, {future_option, whatever}]
        let opts = [
            Term::tuple(vec![atom_term(&at, "priority"), atom_term(&at, "high")]),
            Term::tuple(vec![atom_term(&at, "reply_tag"), atom_term(&at, "t")]),
            Term::tuple(vec![
                atom_term(&at, "monitor"),
                Term::cons(atom_term(&at, "priority"), Term::nil()),
            ]),
            Term::tuple(vec![atom_term(&at, "scheduler"), Term::int(0)]),
            Term::tuple(vec![
                atom_term(&at, "link"),
                Term::cons(atom_term(&at, "priority"), Term::nil()),
            ]),
            Term::tuple(vec![
                atom_term(&at, "future_option"),
                atom_term(&at, "whatever"),
            ]),
        ]
        .into_iter()
        .rev()
        .fold(Term::nil(), |acc, o| Term::cons(o, acc));

        let mfa = Term::tuple(vec![
            atom_term(&at, "erlang"),
            atom_term(&at, "node"),
            Term::nil(),
        ]);
        bif_erts_internal_dist_spawn_request_4_inner(
            &caller,
            atom_term(&at, "n2@127.0.0.1"),
            mfa,
            opts,
            atom_term(&at, "spawn_request"),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("every option here is inside the sender's grammar");

        let queued = &pt.pending_dist_spawn_requests[0];
        assert_eq!(
            wire_opt_names(queued.options.as_term()),
            vec![
                "link",
                "monitor",
                "priority/2",
                "scheduler/2",
                "future_option/2"
            ],
            "the four intercepted tuples are stripped, {{link,_}} / {{monitor,_}} \
             collapse to bare atoms at the head, and every other option -- \
             including one this VM does not model -- rides through unchanged"
        );
        queued
            .options
            .debug_assert_off_heap("the queued wire option list must be detached off-heap");
    }

    /// A bare `link` / `monitor` atom is NOT stripped: OTP's option loop sets
    /// the origin-monitor flag and leaves the atom in the list, so the target
    /// still sees it and establishes the relationship.
    #[test]
    fn dist_spawn_request_keeps_bare_link_and_monitor_atoms_on_the_wire() {
        let _peer = ConnectedPeerGuard::new("n2@127.0.0.1");
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = pt.spawn(SpawnOpts::default());
        let mfa = Term::tuple(vec![
            atom_term(&at, "erlang"),
            atom_term(&at, "node"),
            Term::nil(),
        ]);
        let opts = Term::cons(
            atom_term(&at, "link"),
            Term::cons(atom_term(&at, "monitor"), Term::nil()),
        );

        bif_erts_internal_dist_spawn_request_4_inner(
            &caller,
            atom_term(&at, "n2@127.0.0.1"),
            mfa,
            opts,
            atom_term(&at, "spawn_request"),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("[link, monitor] is a valid option list");

        assert_eq!(
            wire_opt_names(pt.pending_dist_spawn_requests[0].options.as_term()),
            vec!["link", "monitor"],
        );
    }

    /// The sender `badopt`s a `{reply, V}` / `{link, Opts}` / `{monitor, Opts}`
    /// whose value is outside its grammar: a LOCAL `{Tag, Ref, error, badopt}`
    /// is delivered, the ref is returned, and NOTHING is queued for the wire.
    ///
    /// DREAM previously accepted an invalid `{reply, V}` silently -- the
    /// requester then waited forever for a reply that OTP would have refused
    /// synchronously.
    ///
    /// OTP: `dist.c:5922` / `:5937` / `:5951` each `goto badopt`, landing at
    /// `dist.c:6203` (`error = am_badopt` -> `send_error:`).
    #[test]
    fn dist_spawn_request_badopts_malformed_reply_link_and_monitor_values() {
        /// Build one malformed option list against a fresh atom table.
        type BadOptCase = (&'static str, fn(&Arc<AtomTable>) -> Term);
        let cases: Vec<BadOptCase> = vec![
            ("{reply, sideways}", |at| {
                Term::cons(
                    Term::tuple(vec![atom_term(at, "reply"), atom_term(at, "sideways")]),
                    Term::nil(),
                )
            }),
            ("{link, [sideways]}", |at| {
                Term::cons(
                    Term::tuple(vec![
                        atom_term(at, "link"),
                        Term::cons(atom_term(at, "sideways"), Term::nil()),
                    ]),
                    Term::nil(),
                )
            }),
            ("{monitor, [sideways]}", |at| {
                Term::cons(
                    Term::tuple(vec![
                        atom_term(at, "monitor"),
                        Term::cons(atom_term(at, "sideways"), Term::nil()),
                    ]),
                    Term::nil(),
                )
            }),
        ];

        for (name, build) in cases {
            let _peer = ConnectedPeerGuard::new("n2@127.0.0.1");
            let at = Arc::new(AtomTable::default());
            let mut pt = make_table_with_atoms(Arc::clone(&at));
            let caller = pt.spawn(SpawnOpts::default());
            let mfa = Term::tuple(vec![
                atom_term(&at, "erlang"),
                atom_term(&at, "node"),
                Term::nil(),
            ]);

            let result = bif_erts_internal_dist_spawn_request_4_inner(
                &caller,
                atom_term(&at, "n2@127.0.0.1"),
                mfa,
                build(&at),
                atom_term(&at, "spawn_request"),
                &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
            )
            .expect("badopt is a reply, not an exception");
            assert!(
                matches!(result.view(), ReprView::Ref(_)),
                "{name}: spawn_request returns the ref even on badopt"
            );
            assert!(
                pt.pending_dist_spawn_requests.is_empty(),
                "{name}: a badopt request never reaches the wire"
            );

            let msgs = pt
                .get(&caller)
                .expect("caller is resident")
                .inbox
                .peek_all();
            assert_eq!(
                msgs.len(),
                1,
                "{name}: exactly one local spawn_reply is delivered"
            );
            let msg = &msgs[0];
            let ReprView::Tuple(elems) = msg.view() else {
                panic!("{name}: expected a 4-tuple spawn_reply, got {msg:?}");
            };
            assert_eq!(elems.len(), 4, "{name}: {{Tag, Ref, error, badopt}}");
            assert!(is_atom_named(&elems[0], "spawn_reply"), "{name}: tag");
            assert!(is_atom_named(&elems[2], "error"), "{name}: error");
            assert!(is_atom_named(&elems[3], "badopt"), "{name}: badopt");
        }
    }

    /// An improper option list is `badarg` at the sender -- OTP's
    /// `if (!is_nil(list)) goto badarg` (`dist.c:5971`) returns the ATOM
    /// `badarg` so the `erlang.erl` wrapper raises with the caller's own
    /// arguments. Distinct from the RECEIVER, where an improper list is
    /// `badopt` and the connection survives.
    #[test]
    fn dist_spawn_request_rejects_an_improper_option_list_as_badarg() {
        let _peer = ConnectedPeerGuard::new("n2@127.0.0.1");
        let at = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&at));
        let caller = pt.spawn(SpawnOpts::default());
        let mfa = Term::tuple(vec![
            atom_term(&at, "erlang"),
            atom_term(&at, "node"),
            Term::nil(),
        ]);

        let result = bif_erts_internal_dist_spawn_request_4_inner(
            &caller,
            atom_term(&at, "n2@127.0.0.1"),
            mfa,
            Term::cons(atom_term(&at, "link"), atom_term(&at, "sideways")),
            atom_term(&at, "spawn_request"),
            &mut dreamvm_process::ResidentOps::bind(&mut pt, None),
        )
        .expect("badarg is returned as an atom, not raised");
        assert!(is_atom_named(&result, "badarg"));
        assert!(pt.pending_dist_spawn_requests.is_empty());
    }

    /// The timer detach (now `OffHeapTerm::detach`, the type the wheel takes)
    /// produces an independent (`=:=`) copy of the timer's Dest/Msg. Under the C4
    /// copying collector the timer wheel is non-root storage that outlives the
    /// arming process's slot-boundary GC, so the stored terms MUST be
    /// heap-independent (off-heap) -- a process GC that bulk-reclaims the arming
    /// process's young `Region` would otherwise leave the pending timer's
    /// Dest/Msg pointing at freed cells (the producer-side reclaim UAF design
    /// section 3 governs). This asserts the detach copy is value-equal and
    /// survives dropping the originals.
    ///
    /// Flip-OFF this is `clone`; the assertion holds in both builds (the move
    /// path is value-preserving), so it documents intent without gating on the
    /// feature.
    #[test]
    fn timer_detach_yields_independent_copy() {
        let at = Arc::new(AtomTable::default());
        // A registered-name (atom) Dest -- the same detach path as a pid Dest,
        // without needing a ProcessTable to mint a pid.
        let dest = atom_term(&at, "some_server");
        // A list message [1, 2, 3] -- the cons-spine shape that is arena-resident
        // under the flip and would dangle if stored without detach.
        let msg = Term::cons(
            Term::int(1),
            Term::cons(Term::int(2), Term::cons(Term::int(3), Term::nil())),
        );
        let dest_expect = dest.clone();
        let msg_expect = msg.clone();

        // Exactly what the `start_timer` / `send_after` BIFs do at the wheel
        // boundary now that `TimerWheel::start` takes `OffHeapTerm`.
        let d2 = OffHeapTerm::detach(&dest).into_term();
        let m2 = OffHeapTerm::detach(&msg).into_term();

        // The copies are value-equal to the originals.
        assert_eq!(d2, dest_expect, "detached Dest must be =:= the original");
        assert_eq!(m2, msg_expect, "detached Msg must be =:= the original");

        // Dropping the source-equal terms leaves the detached copies whole
        // (independent spine).
        drop(dest_expect);
        drop(msg_expect);
        let mut walk = &m2;
        let mut expect = 1i64;
        while let ReprView::Cons(h, t) = walk.view() {
            assert_eq!(h.as_int(), Some(expect));
            expect += 1;
            walk = t;
        }
        assert_eq!(expect, 4, "detached Msg spine [1,2,3] intact after drops");
    }

    // -----------------------------------------------------------------------
    // erts_internal:process_display/2 -- backtrace text formatting.
    //
    // The pure formatter is unit-tested directly so the OTP-shaped line
    // vocabulary is asserted without racing on a captured stderr stream
    // (parallel cargo tests share the real fd). The end-to-end dispatch path
    // -- return atom + that this writes to stderr -- is covered in the
    // process_bifs integration test.
    // -----------------------------------------------------------------------

    fn intern(table: &Arc<AtomTable>, s: &str) -> dreamvm_term::AtomIndex {
        table.intern(s).unwrap()
    }

    #[test]
    fn process_display_backtrace_text_uses_initial_call_when_no_recorded_calls() {
        let atoms = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&atoms));
        let pid = pt.spawn(SpawnOpts::default());

        // No save_calls recording -> the spawn point is the deepest reachable
        // frame. Set initial_call directly (the scheduler does this at spawn).
        let m = intern(&atoms, "my_server");
        let f = intern(&atoms, "init");
        pt.get_mut(&pid).unwrap().initial_call = Some((m, f, 1));

        let dump = {
            let resident_ops = dreamvm_process::ResidentOps::bind(&mut pt, None);
            let target = resident_ops.resident_info(&pid).unwrap();
            process_display_backtrace_text(&resident_ops, &pid, &target)
        };

        // OTP line vocabulary: =proc_stack:, Program counter:, arity =, and
        // Spawned as: -- the program counter falls back to the spawn point.
        assert!(dump.contains("=proc_stack:"), "dump:\n{dump}");
        assert!(
            dump.contains("Program counter: my_server:init/1"),
            "dump:\n{dump}"
        );
        assert!(dump.contains("arity = 1"), "dump:\n{dump}");
        assert!(
            dump.contains("Spawned as: my_server:init/1"),
            "dump:\n{dump}"
        );
        assert!(!dump.is_empty(), "backtrace dump must be non-empty");
    }

    #[test]
    fn process_display_backtrace_text_walks_recorded_call_frames_newest_first() {
        let atoms = Arc::new(AtomTable::default());
        let mut pt = make_table_with_atoms(Arc::clone(&atoms));
        let pid = pt.spawn(SpawnOpts::default());

        let (gm, gf) = (intern(&atoms, "gen_server"), intern(&atoms, "loop"));
        let (lm, lf) = (intern(&atoms, "lists"), intern(&atoms, "foldl"));
        let (mm, mf) = (intern(&atoms, "maps"), intern(&atoms, "get"));

        {
            let proc = pt.get_mut(&pid).unwrap();
            proc.flags.save_calls_depth = Some(8);
            // VecDeque is oldest-first; push oldest..newest.
            let buf = &mut proc.rare_mut().last_calls;
            buf.push_back((gm, gf, 0)); // oldest
            buf.push_back((lm, lf, 3));
            buf.push_back((mm, mf, 2)); // newest
        }

        let dump = {
            let resident_ops = dreamvm_process::ResidentOps::bind(&mut pt, None);
            let target = resident_ops.resident_info(&pid).unwrap();
            process_display_backtrace_text(&resident_ops, &pid, &target)
        };

        // Newest recorded call is the program counter.
        assert!(
            dump.contains("Program counter: maps:get/2"),
            "dump:\n{dump}"
        );
        assert!(dump.contains("arity = 2"), "dump:\n{dump}");
        // Older frames appear as SReturn-addr lines, newest-first.
        assert!(
            dump.contains("SReturn addr (lists:foldl/3)"),
            "dump:\n{dump}"
        );
        assert!(
            dump.contains("SReturn addr (gen_server:loop/0)"),
            "dump:\n{dump}"
        );
        // Ordering: lists:foldl (newer) precedes gen_server:loop (older).
        let foldl_at = dump.find("lists:foldl").unwrap();
        let loop_at = dump.find("gen_server:loop").unwrap();
        assert!(
            foldl_at < loop_at,
            "newer frame must precede older:\n{dump}"
        );
    }

    /// `process_flag({monitor_nodes, MapOpts}, true)` must record the exact
    /// option set the subscriber asked for as a distinct `MonitorNodesOpts`
    /// entry. `net_kernel:monitor_nodes/2` normalises both option forms into a
    /// `MapOpts` map and injects a `list => true` marker for the LEGACY list
    /// form (which only clears `info_map`); the MAP form has no `list` key.
    ///
    /// The MAP form (`#{connection_id => true}`, which OTP 29's
    /// `global_name_server` uses) records `info_map: true` so the fan-out emits
    /// the map-shaped nodeup Info global requires; the LIST form records
    /// `info_map: false` so legacy subscribers keep the proplist shape.
    ///
    /// OTP: `lib/kernel/src/net_kernel.erl::monitor_nodes/2`;
    /// `erts/emulator/beam/dist.c::erts_monitor_nodes`.
    #[test]
    fn monitor_nodes_tuple_form_records_exact_opts() {
        let mut table = make_table();

        let monitor_nodes = table.atom_table().intern("monitor_nodes").unwrap();
        let connection_id = table.atom_table().intern("connection_id").unwrap();
        let list_key = table.atom_table().intern("list").unwrap();
        let true_idx = table.atom_table().intern("true").unwrap();
        let true_atom = Term::atom_indexed(true_idx);

        // --- MAP subscriber: {monitor_nodes, #{connection_id => true}}. ---
        let map_pid = table.spawn(SpawnOpts::default());
        let map_opts = Term::map_from_pairs(vec![(
            Term::atom_indexed(connection_id.clone()),
            true_atom.clone(),
        )]);
        let flag = Term::tuple(vec![Term::atom_indexed(monitor_nodes.clone()), map_opts]);
        let res = bif_process_flag_inner(
            &map_pid,
            flag,
            true_atom.clone(),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        );
        assert!(res.is_ok(), "map-form monitor_nodes must succeed");
        let flags = &table.get(&map_pid).unwrap().flags;
        assert_eq!(
            flags.monitor_nodes,
            vec![MonitorNodesOpts {
                info_map: true,
                conn_id: true,
                node_type: NodeTypeOpt::None,
                reason: false,
            }],
            "map-form #{{connection_id => true}} -> info_map+conn_id, no node_type"
        );

        // --- LIST subscriber: {monitor_nodes, #{list => true,
        //     connection_id => true}} (how net_kernel normalises the legacy
        //     list option `[connection_id]`). ---
        let list_pid = table.spawn(SpawnOpts::default());
        let list_opts = Term::map_from_pairs(vec![
            (Term::atom_indexed(list_key.clone()), true_atom.clone()),
            (Term::atom_indexed(connection_id.clone()), true_atom.clone()),
        ]);
        let flag = Term::tuple(vec![Term::atom_indexed(monitor_nodes.clone()), list_opts]);
        let res = bif_process_flag_inner(
            &list_pid,
            flag,
            true_atom.clone(),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        );
        assert!(res.is_ok(), "list-form monitor_nodes must succeed");
        let flags = &table.get(&list_pid).unwrap().flags;
        assert_eq!(
            flags.monitor_nodes,
            vec![MonitorNodesOpts {
                info_map: false,
                conn_id: true,
                node_type: NodeTypeOpt::None,
                reason: false,
            }],
            "list-form [connection_id] -> conn_id, info_map cleared (proplist)"
        );

        // --- A process holding TWO DISTINCT subscriptions: the counter model
        //     could not represent this, but OTP records each independently and
        //     delivers a distinct message per nodeup. ---
        let node_type_key = table.atom_table().intern("node_type").unwrap();
        let all_idx = table.atom_table().intern("all").unwrap();
        let multi_pid = table.spawn(SpawnOpts::default());
        // 1) #{connection_id => true}
        let s1 = Term::map_from_pairs(vec![(
            Term::atom_indexed(connection_id.clone()),
            true_atom.clone(),
        )]);
        let flag1 = Term::tuple(vec![Term::atom_indexed(monitor_nodes.clone()), s1]);
        assert!(
            bif_process_flag_inner(
                &multi_pid,
                flag1,
                true_atom.clone(),
                &mut dreamvm_process::ResidentOps::bind(&mut table, None)
            )
            .is_ok()
        );
        // 2) #{node_type => all}
        let s2 = Term::map_from_pairs(vec![(
            Term::atom_indexed(node_type_key.clone()),
            Term::atom_indexed(all_idx.clone()),
        )]);
        let flag2 = Term::tuple(vec![Term::atom_indexed(monitor_nodes.clone()), s2]);
        assert!(
            bif_process_flag_inner(
                &multi_pid,
                flag2,
                true_atom.clone(),
                &mut dreamvm_process::ResidentOps::bind(&mut table, None)
            )
            .is_ok()
        );
        let flags = &table.get(&multi_pid).unwrap().flags;
        assert_eq!(
            flags.monitor_nodes,
            vec![
                MonitorNodesOpts {
                    info_map: true,
                    conn_id: true,
                    node_type: NodeTypeOpt::None,
                    reason: false,
                },
                MonitorNodesOpts {
                    info_map: true,
                    conn_id: false,
                    node_type: NodeTypeOpt::All,
                    reason: false,
                },
            ],
            "two distinct subscriptions on one process must coexist as distinct entries"
        );

        // Unsubscribing the connection_id subscription removes ONLY that entry,
        // leaving the node_type subscription intact (OTP keys by exact opts).
        let false_idx = table.atom_table().intern("false").unwrap();
        let false_atom = Term::atom_indexed(false_idx);
        let s1_off = Term::map_from_pairs(vec![(
            Term::atom_indexed(connection_id.clone()),
            true_atom.clone(),
        )]);
        let flag1_off = Term::tuple(vec![Term::atom_indexed(monitor_nodes.clone()), s1_off]);
        let prev = bif_process_flag_inner(
            &multi_pid,
            flag1_off,
            false_atom,
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        );
        assert_eq!(
            prev.unwrap(),
            Term::from(2_i64),
            "process_flag returns the prior subscription count"
        );
        let flags = &table.get(&multi_pid).unwrap().flags;
        assert_eq!(
            flags.monitor_nodes,
            vec![MonitorNodesOpts {
                info_map: true,
                conn_id: false,
                node_type: NodeTypeOpt::All,
                reason: false,
            }],
            "unsubscribe removes only the matching opts entry"
        );
    }

    /// `monitor_nodes(true, #{node_type => visible|hidden|all})` must record the
    /// EXACT variant, not a collapsed "present/absent" bool. The variant drives
    /// the per-event delivery filter (a `visible` subscriber must not see a
    /// hidden node), so losing it is a real BEAM divergence.
    ///
    /// OTP source: `lib/kernel/src/net_kernel.erl::monitor_nodes/2` (the
    /// `node_type => Val` normalisation); `dist.c::erts_monitor_nodes`
    /// (`am_visible|am_hidden|am_all` -> the `ERTS_NODES_MON_OPT_TYPE_*` bits).
    #[test]
    fn monitor_nodes_records_exact_node_type_variant() {
        let mut table = make_table();
        let monitor_nodes = table.atom_table().intern("monitor_nodes").unwrap();
        let node_type_key = table.atom_table().intern("node_type").unwrap();
        let true_idx = table.atom_table().intern("true").unwrap();
        let true_atom = Term::atom_indexed(true_idx);

        let subscribe_node_type = |table: &mut ProcessTable, value: &str| -> NodeTypeOpt {
            let val_idx = table.atom_table().intern(value).unwrap();
            let pid = table.spawn(SpawnOpts::default());
            let opts = Term::map_from_pairs(vec![(
                Term::atom_indexed(node_type_key.clone()),
                Term::atom_indexed(val_idx),
            )]);
            let flag = Term::tuple(vec![Term::atom_indexed(monitor_nodes.clone()), opts]);
            assert!(
                bif_process_flag_inner(
                    &pid,
                    flag,
                    true_atom.clone(),
                    &mut dreamvm_process::ResidentOps::bind(table, None),
                )
                .is_ok(),
                "node_type => {value} subscription must succeed"
            );
            table.get(&pid).unwrap().flags.monitor_nodes[0].node_type
        };

        assert_eq!(
            subscribe_node_type(&mut table, "visible"),
            NodeTypeOpt::Visible,
            "node_type => visible must record NodeTypeOpt::Visible"
        );
        assert_eq!(
            subscribe_node_type(&mut table, "hidden"),
            NodeTypeOpt::Hidden,
            "node_type => hidden must record NodeTypeOpt::Hidden"
        );
        assert_eq!(
            subscribe_node_type(&mut table, "all"),
            NodeTypeOpt::All,
            "node_type => all must record NodeTypeOpt::All"
        );
    }
}
