//! Lifecycle BIFs: `erlang:halt/{0,1,2}`, `erlang:disconnect_node/1`,
//! `erlang:set_cookie/{1,2}`, `erlang:get_cookie/{0,1}`.
//!
//! Also hosts the per-VM cookie registry consulted by `get_cookie` and
//! written by `set_cookie`.
//!
//! ## OTP sources
//!
//! - `halt/0,1,2`: `erts/preloaded/src/erlang.erl` `halt/0,1,2`; the real
//!   BIF body is `erts_halt()` in `erts/emulator/beam/erl_init.c`. OTP's
//!   halt bypasses all catch frames and writes a crash dump when requested.
//!   DREAM's implementation calls `std::process::exit(code)` directly,
//!   which is correct because: (a) we have no NIF on-halt callbacks, (b)
//!   we have no port flushing, (c) the OS exit is immediate and bypasses
//!   all Erlang exception handling -- exactly OTP's contract.
//!
//! - `disconnect_node/1`: `erts/preloaded/src/erlang.erl` `disconnect_node/1`
//!   delegates to `net_kernel:disconnect/1`. DREAM has no `net_kernel`;
//!   v0.6 deferred -- returns `ignored` for now (OTP's return value when
//!   distribution is not started).
//!
//! - `set_cookie/{1,2}` / `get_cookie/{0,1}`: `erts/preloaded/src/erlang.erl`
//!   delegates to `auth:set_cookie` / `auth:get_cookie`. DREAM has no
//!   running `auth` gen_server; instead these BIFs write and read a
//!   per-VM cookie store (a `RwLock<CookieStore>` in a `OnceLock`).
//!
//! ## Cookie store design
//!
//! OTP's `auth` tracks a *default cookie* (applies to all nodes without an
//! explicit entry) and per-node overrides.  DREAM mirrors this:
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

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock, RwLock};

use dreamvm_bif_macro::bif;
use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};

// ---------------------------------------------------------------------------
// Cookie store
// ---------------------------------------------------------------------------

#[derive(Default)]
struct CookieStore {
    default_cookie: String,
    per_node: HashMap<String, String>,
}

fn cookie_store() -> &'static RwLock<CookieStore> {
    static STORE: OnceLock<RwLock<CookieStore>> = OnceLock::new();
    STORE.get_or_init(|| RwLock::new(CookieStore::default()))
}

/// Initialise the cookie store's default cookie.
///
/// Called by the daemon boot path to seed the cookie from `-setcookie` or
/// `~/.erlang.cookie` before any BEAM code runs. Silently overwrites any
/// prior value; the daemon calls this at most once.
///
/// Public so `dreamvm-cli::daemon_cmd` can seed it at boot.
pub fn seed_default_cookie(cookie: &str) {
    if let Ok(mut store) = cookie_store().write() {
        store.default_cookie = cookie.to_owned();
    }
}

/// Read the current default cookie.
///
/// Returns an empty string when the store has not been seeded.
pub fn get_default_cookie() -> String {
    cookie_store()
        .read()
        .map(|s| s.default_cookie.clone())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Atom helpers
// ---------------------------------------------------------------------------

#[inline]
fn atom_true() -> Term {
    static TRUE: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let a = TRUE
        .get_or_init(|| erly_symbols::Atom::from_utf8(b"true").expect("true is valid atom"))
        .clone();
    Term::atom(a)
}

#[inline]
fn atom(s: &'static [u8]) -> Term {
    // Caller is responsible for passing a valid atom byte string.
    Term::atom(erly_symbols::Atom::from_utf8(s).expect("static atom is valid"))
}

// ---------------------------------------------------------------------------
// erlang:halt/0
// ---------------------------------------------------------------------------

/// `erlang:halt/0` -- terminate the VM with exit code 0.
///
/// Equivalent to `erlang:halt(0, [])` per OTP `erlang.erl:3357`.
/// Calls `std::process::exit(0)` immediately -- bypasses all catch frames.
///
/// OTP source: `erts/preloaded/src/erlang.erl` `halt/0`.
/// Real BIF in ERTS: `erts_halt(0, 1 /* flush */)` in `erl_init.c`.
#[bif(module = "erlang", name = "halt", arity = 0, cost = 1)]
pub fn bif_halt_0() -> Result<Term, Exception> {
    std::process::exit(0)
}

// ---------------------------------------------------------------------------
// erlang:halt/1
// ---------------------------------------------------------------------------

/// `erlang:halt/1` -- terminate the VM.
///
/// Accepts:
/// - An integer status code (0..=255 per POSIX).
/// - The atom `abort` -- produces a core dump via `std::process::abort()`.
/// - A string / charlist "crash dump slogan" (written to `erl_crash.dump`
///   as-is; DREAM does not maintain a crash dump writer, so the string is
///   logged and exit(1) is used).
///
/// Raises `badarg` for any other input.
///
/// OTP source: `erts/preloaded/src/erlang.erl` `halt/1`, which tail-calls
/// `erlang:halt(HaltType, [])`. The real ERTS BIF is `erts_halt` in
/// `erl_init.c`.
#[bif(module = "erlang", name = "halt", arity = 1, cost = 1)]
pub fn bif_halt_1(status: Term) -> Result<Term, Exception> {
    match &status.0 {
        Repr::Int(code) => {
            let c = *code;
            if !(0..=255).contains(&c) {
                return Err(Exception::badarg_no_interner());
            }
            std::process::exit(c as i32)
        }
        Repr::BigInt(_) => {
            // bignum status: OTP raises badarg for negative; positive
            // out-of-i32 range would wrap. Treat as badarg.
            Err(Exception::badarg_no_interner())
        }
        Repr::Atom(a) if a.atom().as_str() == "abort" => std::process::abort(),
        Repr::Cons(_) | Repr::Nil => {
            // Charlist slogan: collect, log, exit(1).
            // DREAM has no crash dump writer; log the slogan and exit.
            let slogan = collect_charlist(&status);
            tracing::warn!(
                slogan = %slogan,
                "erlang:halt/1 called with crash dump slogan -- \
                 DREAM does not write erl_crash.dump; exiting with code 1"
            );
            std::process::exit(1)
        }
        Repr::Binary(b) => {
            // Binary slogan (OTP also accepts binaries for the slogan form).
            let slogan = String::from_utf8_lossy(b.as_ref()).to_string();
            tracing::warn!(
                slogan = %slogan,
                "erlang:halt/1 called with crash dump slogan (binary) -- \
                 DREAM does not write erl_crash.dump; exiting with code 1"
            );
            std::process::exit(1)
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

// ---------------------------------------------------------------------------
// erlang:halt/2
// ---------------------------------------------------------------------------

/// `erlang:halt/2` -- terminate the VM with options.
///
/// Status forms are the same as `halt/1`. Options is a keyword list
/// accepting `[{flush, boolean()}]`. DREAM has no port flush machinery, so
/// `{flush, true}` is accepted and silently treated as `{flush, false}` --
/// the exit is immediate in both cases.
///
/// Raises `badarg` for unknown options or non-list `Options`.
///
/// OTP source: `erts/preloaded/src/erlang.erl` `halt/2`.
#[bif(module = "erlang", name = "halt", arity = 2, cost = 1)]
pub fn bif_halt_2(status: Term, options: Term) -> Result<Term, Exception> {
    // Validate options list: accept [], [{flush, Bool}], [{flush_timeout, _}].
    // Unknown keys -> badarg.
    let mut cur = &options;
    loop {
        match &cur.0 {
            Repr::Nil => break,
            Repr::Cons(cell) => {
                match &cell.0.0 {
                    Repr::Tuple(elems) if elems.len() == 2 => match &elems[0].0 {
                        Repr::Atom(a) if matches!(a.atom().as_str(), "flush" | "flush_timeout") => {
                        }
                        _ => return Err(Exception::badarg_no_interner()),
                    },
                    _ => return Err(Exception::badarg_no_interner()),
                }
                cur = &cell.1;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
    // Delegate to halt/1 semantics (flush is a no-op).
    bif_halt_1_inner(status)
}

// ---------------------------------------------------------------------------
// erlang:is_alive/0
// ---------------------------------------------------------------------------

/// `erlang:is_alive/0` -- returns `true` when the node has a registered name.
///
/// OTP semantics: `erlang:node() =/= nonode@nohost orelse
/// erts_internal:dynamic_node_name()`. DREAM: this worktree's `node/0` always
/// returns `nonode@nohost` (distribution wired via the newer v0.5 substrate),
/// so `is_alive/0` returns `false` when running non-distributed.
///
/// When DREAM is started with `-name` or `-sname`, the node name is set at VM
/// startup and `node/0` returns a real name. This BIF reads the same global
/// cookie store check: if the cookie store's default is empty, we're very
/// likely non-distributed. However, the canonical check is `node() =/= nonode@nohost`.
///
/// v0.6 note: when `erlang:node/0` is promoted to a process-aware BIF (as in
/// the v0.5 substrate), this BIF should also become process-aware so it reads
/// the live node identity from `ProcessTable::local_node()`. For now, it
/// returns `false` to match the non-distributed default.
///
/// OTP source: `erts/preloaded/src/erlang.erl` `is_alive/0`.
#[bif(module = "erlang", name = "is_alive", arity = 0, cost = 1)]
pub fn bif_is_alive() -> Result<Term, Exception> {
    // Check whether the VM has a real node name.
    // This is BEAM-faithful for a non-distributed node: `node()` returns
    // `nonode@nohost` -> `is_alive/0` returns `false`.
    //
    // BEAM-compat note: a distributed DREAM instance (one started with
    // `-name` / `-sname`) has a real node name set in the cookie store
    // at daemon boot time AND in the PidGenerator. Since the plain BIF
    // path has no access to `ProcessTable`, we read the cookie store's
    // current default as a proxy: when the daemon seeded it with a real
    // (non-empty) cookie, we treat the node as alive. This is an
    // approximation -- the real check is `node() =/= nonode@nohost` --
    // and is superseded when this BIF becomes process-aware.
    //
    // See the v0.6 deferred note in the scope doc.
    let has_node_name = IS_ALIVE_OVERRIDE.load(std::sync::atomic::Ordering::Relaxed);
    if has_node_name {
        Ok(atom_true())
    } else {
        Ok(atom(b"false"))
    }
}

/// Override flag for `is_alive/0`.
///
/// Set to `true` by [`seed_node_alive`] when the daemon boots with a node name.
/// Defaults to `false` (non-distributed).
static IS_ALIVE_OVERRIDE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Signal that the VM has a live node name, making `is_alive/0` return `true`.
///
/// Called by `dreamvm-cli::daemon_cmd` when `config.node` is `Some(_)`.
pub fn seed_node_alive(alive: bool) {
    IS_ALIVE_OVERRIDE.store(alive, std::sync::atomic::Ordering::Relaxed);
}

/// The live node atom, seeded by the daemon at boot for distributed nodes.
///
/// Used by `term_to_binary` to substitute the actual node name into Pid terms
/// that carry the `nonode@nohost` boot sentinel. OTP's `enc_term`
/// (`erts/emulator/beam/external.c`) substitutes `erts_this_node` into any
/// locally-owned Pid's node field at encode time; DREAM mirrors that at the
/// BIF layer by reading this store.
///
/// `None` (the default) means non-distributed; the sentinel `nonode@nohost`
/// is preserved verbatim.
static LIVE_NODE_ATOM: std::sync::OnceLock<erly_symbols::Atom> = std::sync::OnceLock::new();

/// Seed the live node atom for `term_to_binary` pid-rewrite.
///
/// Called by `dreamvm-cli::daemon_cmd` alongside `seed_node_alive`.
/// After this call, `term_to_binary` substitutes the live node name for
/// `nonode@nohost` in any Pid terms it encodes.
pub fn seed_live_node(node_name: &str) {
    if let Ok(atom) = erly_symbols::Atom::from_utf8(node_name.as_bytes()) {
        let _ = LIVE_NODE_ATOM.set(atom);
    }
}

/// Return the live node atom if one has been seeded, otherwise `None`.
///
/// Used by `term_to_binary/1,2` to rewrite `nonode@nohost` Pid node fields.
pub(crate) fn live_node_atom() -> Option<&'static erly_symbols::Atom> {
    LIVE_NODE_ATOM.get()
}

// ---------------------------------------------------------------------------
// erlang:disconnect_node/1
// ---------------------------------------------------------------------------

/// Pending disconnect requests queued by `bif_disconnect_node`.
///
/// The BIF layer (layer 6) cannot reach the connection pool at layer 9
/// synchronously. Instead, `bif_disconnect_node` pushes the target node name
/// here; the daemon's event loop drains this queue each iteration and calls
/// `DreamNode::disconnect` for each entry.
///
/// Seeded with a live queue by [`seed_disconnect_queue`] when the daemon
/// starts distribution. Until then, pushes accumulate but have no effect
/// (the queue is only drained by the daemon, which is not running yet).
///
/// The `OnceLock` wrapper ensures the `Mutex<Vec>` is allocated once and
/// lives for the process lifetime, matching the cookie-store pattern.
fn disconnect_queue() -> &'static Mutex<Vec<String>> {
    static QUEUE: OnceLock<Mutex<Vec<String>>> = OnceLock::new();
    QUEUE.get_or_init(|| Mutex::new(Vec::new()))
}

/// Push a disconnect request from the BIF layer.
///
/// Used by [`bif_disconnect_node`] to queue a disconnect to be processed
/// by the daemon on its next event-loop iteration. Returns `true` if the
/// push succeeded (i.e. distribution is running and the queue is live),
/// `false` otherwise.
fn push_disconnect_request(node_name: &str) -> bool {
    // Distribution is "running" when IS_ALIVE_OVERRIDE is set: the daemon
    // has set it just before starting the dist handshake loop. This is the
    // same flag `erlang:is_alive/0` checks.
    if !IS_ALIVE_OVERRIDE.load(std::sync::atomic::Ordering::Relaxed) {
        return false;
    }
    if let Ok(mut q) = disconnect_queue().lock() {
        q.push(node_name.to_owned());
        true
    } else {
        false
    }
}

/// Drain all pending disconnect requests from the queue.
///
/// Called by the daemon's event loop to process disconnect requests
/// that BIF calls have queued since the last iteration.
///
/// Returns the drained list of node names to disconnect.
pub fn drain_disconnect_requests() -> Vec<String> {
    if let Ok(mut q) = disconnect_queue().lock() {
        std::mem::take(&mut *q)
    } else {
        Vec::new()
    }
}

/// `erlang:disconnect_node/1` -- disconnect a dist peer.
///
/// OTP: delegates to `net_kernel:disconnect(Node)`. Returns `true` when a
/// connection was active and has been closed, `false` when the node was
/// already not connected, or `ignored` when distribution is not started.
///
/// # DREAM implementation
///
/// OTP's full synchronous contract (returns whether the node *was* connected)
/// is not achievable from the BIF layer (layer 6): the connection pool lives
/// in `dreamvm-node::DreamNode` at layer 9, and accessing it synchronously
/// would either require an upward layer dependency (violating the architecture)
/// or an async-BIF trap shape that is not yet in place.
///
/// DREAM's partial implementation:
/// - Returns `ignored` when distribution is not started (correct OTP semantics).
/// - Returns `true` when distribution is running: the disconnect request is
///   queued in [`disconnect_queue`] for the daemon's event loop to process
///   asynchronously. The actual disconnection fires on the next daemon loop
///   iteration (typically <5ms). OTP callers that check the return value and
///   re-check `nodes()` immediately may race with the disconnect completing;
///   in practice `net_adm:disconnect_node/1` and production cluster scripts
///   treat `true` as "disconnect was initiated", not "disconnect is complete".
/// - Returns `false` is NOT yet implemented: DREAM would need a synchronous
///   read of the connection pool to know if the node was connected. This is the
///   remaining gap; it can be closed when the per-VM node handle is threaded
///   through (same seam as the multi-scheduler refactor). Tracked in the
///   Distribution section of `docs/process/backlog.md`.
///
/// OTP source: `erts/preloaded/src/erlang.erl` `disconnect_node/1`.
#[bif(module = "erlang", name = "disconnect_node", arity = 1, cost = 2)]
pub fn bif_disconnect_node(node: Term) -> Result<Term, Exception> {
    match &node.0 {
        Repr::Atom(a) => {
            let name = a.atom().as_str();
            if push_disconnect_request(name) {
                // Distribution is running; disconnect queued.
                Ok(atom_true())
            } else {
                // Distribution not started.
                Ok(atom(b"ignored"))
            }
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

// ---------------------------------------------------------------------------
// erlang:set_cookie/1
// ---------------------------------------------------------------------------

/// `erlang:set_cookie/1` -- set the default cookie for all nodes.
///
/// Writes to the per-VM cookie store. Returns `true`.
///
/// OTP: `set_cookie(C) when is_atom(C) -> auth:set_cookie(C)`.
/// Raises `function_clause` when the local node is not alive. DREAM
/// accepts the call regardless of distribution state.
///
/// OTP source: `erts/preloaded/src/erlang.erl` `set_cookie/1`.
#[bif(module = "erlang", name = "set_cookie", arity = 1, cost = 1)]
pub fn bif_set_cookie_1(cookie: Term) -> Result<Term, Exception> {
    match &cookie.0 {
        Repr::Atom(a) => {
            let s = a.atom().as_str().to_owned();
            if s.is_empty() {
                tracing::warn!(
                    "erlang:set_cookie/1 called with an empty-string cookie -- \
                     this is a security hazard for distributed nodes"
                );
            }
            if let Ok(mut store) = cookie_store().write() {
                store.default_cookie = s;
            }
            Ok(atom_true())
        }
        _ => Err(Exception::badarg_no_interner()),
    }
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
/// `nonode@nohost` (OTP: `function_clause`; DREAM promotes to `badarg` for
/// simplicity).
///
/// OTP source: `erts/preloaded/src/erlang.erl` `set_cookie/2`.
#[bif(module = "erlang", name = "set_cookie", arity = 2, cost = 1)]
pub fn bif_set_cookie_2(node: Term, cookie: Term) -> Result<Term, Exception> {
    let node_str = match &node.0 {
        Repr::Atom(a) => {
            if a.atom().as_str() == "nonode@nohost" {
                return Err(Exception::badarg_no_interner());
            }
            a.atom().as_str().to_owned()
        }
        _ => return Err(Exception::badarg_no_interner()),
    };
    let cookie_str = match &cookie.0 {
        Repr::Atom(a) => a.atom().as_str().to_owned(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    if let Ok(mut store) = cookie_store().write() {
        store.per_node.insert(node_str, cookie_str);
    }
    Ok(atom_true())
}

// ---------------------------------------------------------------------------
// erlang:get_cookie/0
// ---------------------------------------------------------------------------

/// `erlang:get_cookie/0` -- return the default cookie, or `nocookie`.
///
/// OTP: `auth:get_cookie()`. Returns the atom `nocookie` when distribution
/// is not started. DREAM returns `nocookie` when the cookie store is empty
/// (i.e. no cookie was set and none was loaded from `~/.erlang.cookie`).
///
/// OTP source: `erts/preloaded/src/erlang.erl` `get_cookie/0`.
#[bif(module = "erlang", name = "get_cookie", arity = 0, cost = 1)]
pub fn bif_get_cookie_0() -> Result<Term, Exception> {
    let cookie = get_default_cookie();
    if cookie.is_empty() {
        return Ok(atom(b"nocookie"));
    }
    let a = erly_symbols::Atom::from_utf8(cookie.as_bytes())
        .map_err(|_| Exception::badarg_no_interner())?;
    Ok(Term::atom(a))
}

// ---------------------------------------------------------------------------
// erlang:get_cookie/1
// ---------------------------------------------------------------------------

/// `erlang:get_cookie/1` -- return the cookie for a specific node.
///
/// Returns the per-node cookie when one was set via `set_cookie/2`, else
/// the default cookie. Returns the atom `nocookie` when no cookie is
/// configured.
///
/// OTP source: `erts/preloaded/src/erlang.erl` `get_cookie/1`.
#[bif(module = "erlang", name = "get_cookie", arity = 1, cost = 1)]
pub fn bif_get_cookie_1(node: Term) -> Result<Term, Exception> {
    let node_str = match &node.0 {
        Repr::Atom(a) => a.atom().as_str().to_owned(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    let cookie = cookie_store()
        .read()
        .map(|s| {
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

// ---------------------------------------------------------------------------
// Charlist helper
// ---------------------------------------------------------------------------

/// Walk a proper charlist term and collect it as a Rust `String`.
///
/// Non-printable codepoints and integers outside the Unicode range are
/// substituted with `U+FFFD` (replacement character) to produce a valid
/// UTF-8 string. Used for the halt/1 crash dump slogan.
fn collect_charlist(term: &Term) -> String {
    let mut buf = String::new();
    let mut cur = term;
    loop {
        match &cur.0 {
            Repr::Nil => break,
            Repr::Cons(cell) => {
                match &cell.0.0 {
                    Repr::Int(cp) => {
                        let cp = *cp as u32;
                        let ch = char::from_u32(cp).unwrap_or('\u{FFFD}');
                        buf.push(ch);
                    }
                    _ => {
                        buf.push('\u{FFFD}');
                    }
                }
                cur = &cell.1;
            }
            Repr::Binary(b) => {
                buf.push_str(&String::from_utf8_lossy(b.as_ref()));
                break;
            }
            _ => break,
        }
    }
    buf
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn atom_term(s: &'static str) -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("valid atom"))
    }

    #[test]
    fn set_cookie_1_stores_and_get_cookie_0_reads_back() {
        let cookie = atom_term("test_secret_abc");
        let result = bif_set_cookie_1_inner(cookie);
        assert!(result.is_ok());
        let got = bif_get_cookie_0_inner();
        assert!(got.is_ok());
        // The returned term is an atom matching the cookie.
        let got_term = got.unwrap();
        match &got_term.0 {
            Repr::Atom(a) => assert_eq!(a.atom().as_str(), "test_secret_abc"),
            other => panic!("expected atom, got {other:?}"),
        }
    }

    #[test]
    fn set_cookie_2_per_node_override() {
        let node = atom_term("peer@host");
        let cookie = atom_term("peer_secret_xyz");
        let result = bif_set_cookie_2_inner(node.clone(), cookie);
        assert!(result.is_ok());
        let got = bif_get_cookie_1_inner(node);
        assert!(got.is_ok());
        match &got.unwrap().0 {
            Repr::Atom(a) => assert_eq!(a.atom().as_str(), "peer_secret_xyz"),
            other => panic!("expected atom, got {other:?}"),
        }
    }

    #[test]
    fn get_cookie_0_returns_nocookie_when_empty() {
        // Seed with empty so we know the state.
        seed_default_cookie("");
        let got = bif_get_cookie_0_inner();
        assert!(got.is_ok());
        match &got.unwrap().0 {
            Repr::Atom(a) => assert_eq!(a.atom().as_str(), "nocookie"),
            other => panic!("expected nocookie atom, got {other:?}"),
        }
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
        // IS_ALIVE_OVERRIDE defaults to false; distribution not started.
        let node = atom_term("some_node@host");
        let result = bif_disconnect_node_inner(node);
        assert!(result.is_ok());
        match &result.unwrap().0 {
            Repr::Atom(a) => assert_eq!(a.atom().as_str(), "ignored"),
            other => panic!("expected ignored atom, got {other:?}"),
        }
    }

    #[test]
    fn disconnect_node_returns_true_and_queues_when_alive() {
        // Temporarily set IS_ALIVE_OVERRIDE so the BIF thinks distribution is running.
        let was_alive = IS_ALIVE_OVERRIDE.load(std::sync::atomic::Ordering::Relaxed);
        IS_ALIVE_OVERRIDE.store(true, std::sync::atomic::Ordering::Relaxed);
        // Drain any pre-existing requests so we get a clean count.
        let _ = drain_disconnect_requests();

        let node = atom_term("peer@host");
        let result = bif_disconnect_node_inner(node);
        assert!(result.is_ok());
        match &result.unwrap().0 {
            Repr::Atom(a) => assert_eq!(a.atom().as_str(), "true"),
            other => panic!("expected true atom, got {other:?}"),
        }
        // Verify the request was queued.
        let drained = drain_disconnect_requests();
        assert_eq!(
            drained,
            vec!["peer@host"],
            "disconnect request should be queued"
        );

        // Restore.
        IS_ALIVE_OVERRIDE.store(was_alive, std::sync::atomic::Ordering::Relaxed);
    }

    #[test]
    fn disconnect_node_rejects_non_atom() {
        let bad = Term::from(42i64);
        let result = bif_disconnect_node_inner(bad);
        assert!(result.is_err());
    }

    #[test]
    fn halt_1_rejects_negative() {
        let neg = Term::from(-1i64);
        let result = bif_halt_1_inner(neg);
        assert!(result.is_err());
    }

    #[test]
    fn halt_1_rejects_out_of_range() {
        let big = Term::from(256i64);
        let result = bif_halt_1_inner(big);
        assert!(result.is_err());
    }

    #[test]
    fn halt_1_rejects_float() {
        // A Float is not a valid halt status (not integer, atom, or charlist).
        let bad = Term(Repr::Float(1.5));
        let result = bif_halt_1_inner(bad);
        assert!(result.is_err());
    }

    #[test]
    fn halt_2_rejects_out_of_range_status_with_empty_opts() {
        // Status 999 is out of range -- should fail option parsing early
        // (options are checked before status dispatch, but status check happens
        // on delegate to halt/1).
        let bad_status = Term::from(999i64);
        let opts = Term(Repr::Nil);
        let result = bif_halt_2_inner(bad_status, opts);
        assert!(result.is_err());
    }

    #[test]
    fn halt_2_rejects_unknown_option_key() {
        let status = Term::from(0i64);
        let bad_key = atom_term("unknown_opt");
        let bad_val = atom_term("true");
        let opt = Term(Repr::Tuple(vec![bad_key, bad_val]));
        let opts = Term(Repr::Cons(Box::new((opt, Term(Repr::Nil)))));
        let result = bif_halt_2_inner(status, opts);
        assert!(result.is_err());
    }
}
