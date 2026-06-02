//! BIF registry and runtime dispatch table for `dreamvm-bif-inet`.
//!
//! [`BIF_REGISTRY`] is a static array of all `gen_tcp:*` and `inet:*` BIFs
//! shipped at v0.4. [`BifTable`] is built once at VM startup by walking the
//! registry and indexing entries by MFA (`(module, function, arity)`).
//!
//! Pattern mirrors `dreamvm-bif-crypto::dispatch` exactly so the interpreter
//! can hold all registries without a shared trait dependency.

use std::collections::HashMap;

use dreamvm_error::Exception;
use dreamvm_term::{BifRef, BifResolver, Term};
use erly_symbols::Atom;

use crate::tcp::{
    bif_accept_1_inner, bif_accept_2_inner, bif_close_1_inner, bif_connect_3_inner,
    bif_controlling_process_2_inner, bif_getopts_2_inner, bif_listen_2_inner, bif_peername_1_inner,
    bif_port_1_inner, bif_recv_2_inner, bif_recv_3_inner, bif_send_2_inner, bif_setopts_2_inner,
    bif_sockname_1_inner,
};

// ---------------------------------------------------------------------------
// BifFn
// ---------------------------------------------------------------------------

/// The v0.4 BIF function pointer type (matches `dreamvm-bif-erlang`'s shape).
pub type BifFn = fn(args: &[Term]) -> Result<Term, Exception>;

// ---------------------------------------------------------------------------
// Reduction costs
// ---------------------------------------------------------------------------

/// `gen_tcp:listen/2` -- bind syscall; moderate cost.
const LISTEN_COST: u32 = 20;

/// `gen_tcp:accept/1,2` -- blocks on OS accept; highest cost (will trap at v0.5).
const ACCEPT_COST: u32 = 50;

/// `gen_tcp:connect/3` -- OS connect syscall; moderate-high cost.
const CONNECT_COST: u32 = 30;

/// `gen_tcp:send/2` -- write syscall; moderate cost.
const SEND_COST: u32 = 15;

/// `gen_tcp:recv/2,3` -- read syscall; moderate-high cost (blocks at v0.4).
const RECV_COST: u32 = 20;

/// `gen_tcp:close/1` -- close syscall; low cost.
const CLOSE_COST: u32 = 5;

/// `gen_tcp:controlling_process/2` -- ownership re-target; low cost.
const CONTROLLING_PROCESS_COST: u32 = 5;

/// `inet:setopts/2` -- setsockopt syscall; low cost.
const SETOPTS_COST: u32 = 5;

/// `inet:getopts/2` -- getsockopt syscall; low cost.
const GETOPTS_COST: u32 = 5;

/// `inet:peername/1` -- getpeername syscall; low cost.
const PEERNAME_COST: u32 = 3;

/// `inet:sockname/1` -- getsockname syscall; low cost.
const SOCKNAME_COST: u32 = 3;

/// `inet:port/1` -- cached local port; minimal cost.
const PORT_COST: u32 = 2;

/// `prim_inet:open/6` -- preloaded NIF stub. v0.5 Phase 3 returns
/// `{error, eafnosupport}` unconditionally; see [`shim_prim_inet_open_6`].
const PRIM_INET_OPEN_COST: u32 = 5;

// ---------------------------------------------------------------------------
// Per-arity shims
// ---------------------------------------------------------------------------

/// `prim_inet:open/{3,4}` -- kernel-on_load boot stub.
///
/// `prim_inet.beam` is the preloaded module that bridges Erlang to the
/// inet port driver; its body ends at `open/6` which calls
/// `erlang:open_port({spawn_driver, Drv}, _)` -- a port-driver primitive
/// DREAM does not implement at v0.5 Phase 3 (port drivers land for real
/// in Phase 5 alongside the Phoenix HTTPS endpoint).
///
/// The cross-module call sites that need shadowing are `open/3` /
/// `open/4` (called from `inet:open_opts/8`, `inet_udp:open/2`, etc.).
/// `open/6` is a *local* call within prim_inet.beam and does not go
/// through the BIF dispatch table, so a stub there would not fire.
///
/// Returning `{error, eafnosupport}` lets `inet_config:set_hostname/0`
/// fall through to its `{ok, []}` branch ("nohost"), so
/// `inet_db:start_link/0` completes initialization without resolver
/// state and the kernel supervisor's child boot continues.
///
/// Honest stub: DNS lookups (`inet:getaddr/2` etc.) and TCP listen /
/// accept will surface the missing-socket reality when they next run.
/// The right replacement is a real port-driver host (Phase 5 work,
/// paired with `gen_tcp:listen` actually binding) -- not a
/// pretend-this-works synthetic socket.
///
/// OTP source: `erts/preloaded/src/prim_inet.erl` `open/{3,4,6}`.
fn shim_prim_inet_open_3(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    let _ = args;
    Ok(eafnosupport_error())
}

fn shim_prim_inet_open_4(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 4);
    let _ = args;
    Ok(eafnosupport_error())
}

/// `rand:seed/2` -- stub for global:init/1's PRNG seeding.
///
/// `global:init/1` calls `_ = rand:seed(default, Seed)` at the end of
/// initialisation to seed the per-process PRNG used for lock-spreading.
/// `rand.beam` uses `bs_get_float2` (opcode 118) which DREAM does not
/// implement at v0.5; the module cannot be loaded.
///
/// The return value is ignored (`_ =`), so returning `ok` is correct
/// for the boot path.  Real `rand:seed/2` returns a `state()` tuple;
/// that shape is needed only if a caller pattern-matches the result,
/// which the global:init/1 boot path does not.
///
/// OTP source: `lib/stdlib/src/rand.erl` `seed/2`.
fn shim_rand_seed_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    let _ = args;
    Ok(Term::atom(crate::atoms::atom_ok()))
}

/// `rand:uniform/1` -- minimal but real PRNG.
///
/// Returns a uniformly-distributed integer in `1..=N`. Iter 56's "stubs
/// that lie" sweep replaced the always-`1` body with a real
/// xorshift64 PRNG seeded from `SystemTime::now()` + thread id on
/// first use. Future consumers (load distribution, jittered timeouts,
/// random keys) now get actual variation. `N` must be a positive
/// integer; non-positive or non-integer raises `error:badarg`.
///
/// Phase-4 expediency: this is NOT cryptographically secure -- use
/// `crypto:rand_uniform/2` for that path. OTP's `rand` is also not
/// crypto-secure; equivalent contract.
///
/// OTP source: `lib/stdlib/src/rand.erl` `uniform/1`.
fn shim_rand_uniform_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    let n = match &args[0].0 {
        dreamvm_term::Repr::Int(n) if *n >= 1 => *n,
        _ => return Err(Exception::badarg_no_interner()),
    };
    Ok(Term::from((next_rand() % (n as u64)) as i64 + 1))
}

/// Thread-local xorshift64 state, seeded lazily from
/// `SystemTime::now().as_nanos()` + the thread's `ThreadId` raw value.
fn next_rand() -> u64 {
    use std::cell::Cell;
    thread_local! {
        static STATE: Cell<u64> = const { Cell::new(0) };
    }
    STATE.with(|s| {
        let mut v = s.get();
        if v == 0 {
            use std::time::{SystemTime, UNIX_EPOCH};
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0xcafef00d_deadbeef);
            // Mix in a thread-distinguisher so per-thread streams diverge.
            let tid = std::thread::current().id();
            // ThreadId's Debug "ThreadId(N)" -- hash for entropy.
            use std::collections::hash_map::DefaultHasher;
            use std::hash::{Hash, Hasher};
            let mut h = DefaultHasher::new();
            format!("{:?}", tid).hash(&mut h);
            v = nanos ^ h.finish();
            if v == 0 {
                v = 0x9E3779B97F4A7C15;
            }
        }
        // xorshift64 step.
        v ^= v << 13;
        v ^= v >> 7;
        v ^= v << 17;
        s.set(v);
        v
    })
}

fn eafnosupport_error() -> Term {
    use crate::atoms::{atom_eafnosupport, atom_error};
    Term(dreamvm_term::Repr::Tuple(vec![
        Term::atom(atom_error()),
        Term::atom(atom_eafnosupport()),
    ]))
}

fn shim_listen_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_listen_2_inner(args[0].clone(), args[1].clone())
}

fn shim_accept_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_accept_1_inner(args[0].clone())
}

fn shim_accept_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_accept_2_inner(args[0].clone(), args[1].clone())
}

fn shim_connect_3(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    bif_connect_3_inner(args[0].clone(), args[1].clone(), args[2].clone())
}

fn shim_send_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_send_2_inner(args[0].clone(), args[1].clone())
}

fn shim_recv_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_recv_2_inner(args[0].clone(), args[1].clone())
}

fn shim_recv_3(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    bif_recv_3_inner(args[0].clone(), args[1].clone(), args[2].clone())
}

fn shim_close_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_close_1_inner(args[0].clone())
}

fn shim_controlling_process_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_controlling_process_2_inner(args[0].clone(), args[1].clone())
}

fn shim_setopts_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_setopts_2_inner(args[0].clone(), args[1].clone())
}

fn shim_getopts_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_getopts_2_inner(args[0].clone(), args[1].clone())
}

fn shim_peername_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_peername_1_inner(args[0].clone())
}

fn shim_sockname_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_sockname_1_inner(args[0].clone())
}

fn shim_port_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_port_1_inner(args[0].clone())
}

// ---------------------------------------------------------------------------
// BifEntry
// ---------------------------------------------------------------------------

/// A single BIF registration entry (mirrors `dreamvm-bif-erlang::BifEntry`).
pub struct BifEntry {
    /// The Erlang module (`"gen_tcp"` or `"inet"`).
    pub module: &'static str,
    /// The function name.
    pub function: &'static str,
    /// The function arity.
    pub arity: u32,
    /// Reduction cost charged to the calling process.
    pub cost: u32,
    /// The BIF body function pointer (via per-arity shim).
    pub func: BifFn,
}

// ---------------------------------------------------------------------------
// BIF_REGISTRY
// ---------------------------------------------------------------------------

/// The v0.4 static BIF registry for `gen_tcp:*` and `inet:*`.
///
/// BIFs shipped at v0.4:
/// - `gen_tcp:listen/2`   -- bind + listen.
/// - `gen_tcp:accept/1`   -- accept (blocks; v0.4 synchronous stance).
/// - `gen_tcp:accept/2`   -- accept with timeout.
/// - `gen_tcp:connect/3`  -- outbound connect.
/// - `gen_tcp:send/2`     -- send bytes.
/// - `gen_tcp:recv/2`     -- receive bytes.
/// - `gen_tcp:recv/3`     -- receive bytes with timeout.
/// - `gen_tcp:close/1`    -- close socket or listener.
/// - `gen_tcp:controlling_process/2` -- record the new controlling pid on the
///   socket (active-message re-target half).
/// - `inet:setopts/2`     -- set socket options (accept-and-ignore at v0.4).
/// - `inet:getopts/2`     -- get socket options (placeholder values at v0.4).
/// - `inet:peername/1`    -- remote address.
/// - `inet:sockname/1`    -- local address.
/// - `inet:port/1`        -- local port number.
///
/// Deferred from v0.4:
/// - `gen_tcp:connect/4`  -- outbound connect with timeout. Engineering reason:
///   the timeout path requires the same async-timeout machinery as accept/2;
///   deferred to keep connect/3 simple at v0.4.
/// - `gen_udp:*`          -- UDP sockets. Not required for Phoenix HTTP/WS.
/// - `gen_sctp:*`         -- SCTP. Out of v0.4 domain.
/// - `:socket` API        -- lower-level NIF socket API; not required for
///   Cowboy/Bandit HTTP accept loops at v0.4.
/// - Full `inet:setopts` enforcement (actually applying `SO_NODELAY`, etc.) --
///   deferred to v0.5 when `SocketState` adds a sync `set_nodelay` accessor.
pub static BIF_REGISTRY: &[BifEntry] = &[
    BifEntry {
        module: "gen_tcp",
        function: "listen",
        arity: 2,
        cost: LISTEN_COST,
        func: shim_listen_2,
    },
    BifEntry {
        module: "gen_tcp",
        function: "accept",
        arity: 1,
        cost: ACCEPT_COST,
        func: shim_accept_1,
    },
    BifEntry {
        module: "gen_tcp",
        function: "accept",
        arity: 2,
        cost: ACCEPT_COST,
        func: shim_accept_2,
    },
    BifEntry {
        module: "gen_tcp",
        function: "connect",
        arity: 3,
        cost: CONNECT_COST,
        func: shim_connect_3,
    },
    BifEntry {
        module: "gen_tcp",
        function: "send",
        arity: 2,
        cost: SEND_COST,
        func: shim_send_2,
    },
    BifEntry {
        module: "gen_tcp",
        function: "recv",
        arity: 2,
        cost: RECV_COST,
        func: shim_recv_2,
    },
    BifEntry {
        module: "gen_tcp",
        function: "recv",
        arity: 3,
        cost: RECV_COST,
        func: shim_recv_3,
    },
    BifEntry {
        module: "gen_tcp",
        function: "close",
        arity: 1,
        cost: CLOSE_COST,
        func: shim_close_1,
    },
    BifEntry {
        module: "gen_tcp",
        function: "controlling_process",
        arity: 2,
        cost: CONTROLLING_PROCESS_COST,
        func: shim_controlling_process_2,
    },
    BifEntry {
        module: "inet",
        function: "setopts",
        arity: 2,
        cost: SETOPTS_COST,
        func: shim_setopts_2,
    },
    BifEntry {
        module: "inet",
        function: "getopts",
        arity: 2,
        cost: GETOPTS_COST,
        func: shim_getopts_2,
    },
    BifEntry {
        module: "inet",
        function: "peername",
        arity: 1,
        cost: PEERNAME_COST,
        func: shim_peername_1,
    },
    BifEntry {
        module: "inet",
        function: "sockname",
        arity: 1,
        cost: SOCKNAME_COST,
        func: shim_sockname_1,
    },
    BifEntry {
        module: "inet",
        function: "port",
        arity: 1,
        cost: PORT_COST,
        func: shim_port_1,
    },
    // v0.5 Phase 3 (iter 44): minimal stub to unblock the kernel
    // on_load chain's downstream child boot via inet_db. Returns
    // `{error, eafnosupport}` so inet_config:set_hostname/0 falls
    // through to "nohost". Real port-driver-backed implementation
    // lands in Phase 5 alongside the Phoenix HTTPS endpoint. Both
    // /3 and /4 arities are shadowed because they're the cross-
    // module entry points (open/6 is a local call within
    // prim_inet.beam and doesn't go through BIF dispatch).
    BifEntry {
        module: "prim_inet",
        function: "open",
        arity: 3,
        cost: PRIM_INET_OPEN_COST,
        func: shim_prim_inet_open_3,
    },
    BifEntry {
        module: "prim_inet",
        function: "open",
        arity: 4,
        cost: PRIM_INET_OPEN_COST,
        func: shim_prim_inet_open_4,
    },
    // v0.5 Phase 3 (iter 46): rand:seed/2 + rand:uniform/1 stubs.
    //
    // `global:init/1` calls `_ = rand:seed(default, Seed)` and
    // `rand:uniform(Range)` at the end of its init sequence.
    // `rand.beam` uses `bs_get_float2` (opcode 118) which DREAM
    // does not implement at v0.5; the module cannot be autoloaded.
    // These stubs shadow the cross-module call sites so global_name_server
    // can complete its init without running rand.beam.
    BifEntry {
        module: "rand",
        function: "seed",
        arity: 2,
        cost: 5,
        func: shim_rand_seed_2,
    },
    BifEntry {
        module: "rand",
        function: "uniform",
        arity: 1,
        cost: 5,
        func: shim_rand_uniform_1,
    },
];

// ---------------------------------------------------------------------------
// BifTable
// ---------------------------------------------------------------------------

/// The runtime BIF dispatch table for `gen_tcp:*` and `inet:*`.
///
/// Built once at VM startup from [`BIF_REGISTRY`]. Maps MFA triples to
/// [`BifRef`] handles.
pub struct BifTable {
    by_mfa: HashMap<(String, String, u32), BifRef>,
}

impl BifTable {
    /// Build the dispatch table from [`BIF_REGISTRY`].
    ///
    /// Panics in debug builds if the same MFA appears twice.
    pub fn new() -> Self {
        let mut by_mfa = HashMap::with_capacity(BIF_REGISTRY.len());
        for (idx, entry) in BIF_REGISTRY.iter().enumerate() {
            let key = (
                entry.module.to_string(),
                entry.function.to_string(),
                entry.arity,
            );
            let bif_ref = BifRef::new(idx as u32);
            let existing = by_mfa.insert(key, bif_ref);
            debug_assert!(
                existing.is_none(),
                "duplicate inet BIF registration for {}:{}/{} at index {idx}",
                entry.module,
                entry.function,
                entry.arity,
            );
        }
        Self { by_mfa }
    }

    /// Look up a BIF by MFA.
    pub fn lookup(&self, module: &str, function: &str, arity: u32) -> Option<BifRef> {
        let key = (module.to_string(), function.to_string(), arity);
        self.by_mfa.get(&key).copied()
    }

    /// Retrieve the `BifEntry` for a resolved [`BifRef`].
    pub fn entry(&self, bif: BifRef) -> Option<&'static BifEntry> {
        BIF_REGISTRY.get(bif.index() as usize)
    }

    /// Dispatch a BIF call by [`BifRef`].
    pub fn dispatch(&self, bif: BifRef, args: &[Term]) -> Result<Term, Exception> {
        let entry = BIF_REGISTRY.get(bif.index() as usize).unwrap_or_else(|| {
            panic!(
                "BifRef({}) out of range (inet registry len {})",
                bif.index(),
                BIF_REGISTRY.len()
            )
        });
        (entry.func)(args)
    }
}

impl Default for BifTable {
    fn default() -> Self {
        Self::new()
    }
}

impl BifResolver for BifTable {
    fn resolve_bif(&self, module: &Atom, function: &Atom, arity: u32) -> Option<BifRef> {
        self.lookup(module.as_str(), function.as_str(), arity)
    }
}
