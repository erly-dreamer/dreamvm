//! The os_mon public-API BIFs, authored with `#[bif]` (ADR 0003).
//!
//! These reproduce the term the corresponding `:os_mon` gen_server would have
//! returned on Linux, reading the host `/proc` directly instead of driving the
//! os_mon C port program (which DREAM does not ship). Each return-shape claim
//! is cited to OTP source inline.
//!
//! Sources read (OTP 29.0.1, `~/github/erlang/otp/lib/os_mon/`):
//!
//! - `cpu_sup.erl`:
//!   - `get_uint32_measurement/2` (`{unix, linux}` clause) opens
//!     `/proc/loadavg` and `fread`s `{Load1, Load5, Load15, PRun, PTotal}`;
//!     `?avg1 -> sunify(Load1)` ... `?nprocs -> PTotal`.
//!   - `sunify(Val) -> round(Val * 256)`.
//! - `memsup.erl`:
//!   - `init/1` builds `?EXT_MEM_MAP` mapping the C tags to the atoms
//!     `system_total_memory`/`total_memory`/`available_memory`/`free_memory`/
//!     `buffered_memory`/`cached_memory`/`total_swap`/`free_swap`.
//!   - `get_os_wordsize_with_uname/0` -> 64 on x86_64/aarch64.
//! - `memsup.c`:
//!   - `extended_show_mem` emits, per present field, the tag + the value
//!     scaled by `pagesize`; `get_mem_procfs` reads `/proc/meminfo` and sets
//!     `pagesize = 1024`, so every emitted size is `kB * 1024` = bytes.
//!   - `get_basic_mem` -> `{MemTotal, MemTotal - MemAvailable}` (or `- MemFree`
//!     fallback) for `get_memory_data/0`.
//!
//! See `docs/crates/dreamvm-bif-os-mon.md` + `docs/design/os-mon.md`.

use dreamvm_error::Exception;
use dreamvm_term::Term;
use erly_symbols::Atom;

use crate::proc;

// ---------------------------------------------------------------------------
// Term helpers
// ---------------------------------------------------------------------------

/// Intern an atom term. Atom names here are fixed ASCII proplist keys.
fn atom(name: &'static str) -> Term {
    Term::atom(Atom::from_utf8(name.as_bytes()).expect("os_mon atom is valid ASCII"))
}

/// kB (as `/proc/meminfo` reports) -> bytes, matching `memsup.c::send`'s
/// `value * pagesize` with `pagesize = 1024`.
fn kb_to_bytes(kb: u64) -> i64 {
    // /proc values fit comfortably in i64 after the *1024 scale on any real
    // host (max ~9.2 EiB); saturate defensively rather than panic.
    (kb as i128 * 1024).min(i64::MAX as i128) as i64
}

/// Build a `{Key, Bytes}` proplist pair term.
fn mem_pair(key: &'static str, kb: u64) -> Term {
    Term::tuple(vec![atom(key), Term::int(kb_to_bytes(kb))])
}

/// Build a proper list term from a vector of element terms.
fn list_of(elems: Vec<Term>) -> Term {
    elems
        .into_iter()
        .rev()
        .fold(Term::nil(), |acc, e| Term::cons(e, acc))
}

// ===========================================================================
// cpu_sup -- load averages (O-2)
// ===========================================================================

/// Read the host `/proc/loadavg`, or `None` if unreadable / non-Linux.
fn loadavg() -> Option<proc::LoadAvg> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    proc::read_loadavg().ok()
}

/// `cpu_sup:avg1() -> integer()` = `round(Load1 * 256)`
/// (`cpu_sup.erl::sunify/1` + `get_uint32_measurement/2`). On a read failure
/// returns the `dummy_reply(?avg1)` value `0` (`cpu_sup.erl::dummy_reply/1`).
#[dreamvm_bif_macro::bif(module = "cpu_sup", name = "avg1", arity = 0, cost = 5)]
pub fn bif_cpu_sup_avg1_0() -> Result<Term, Exception> {
    Ok(Term::int(loadavg().map_or(0, |la| proc::sunify(la.load1))))
}

/// `cpu_sup:avg5() -> integer()` = `round(Load5 * 256)`.
#[dreamvm_bif_macro::bif(module = "cpu_sup", name = "avg5", arity = 0, cost = 5)]
pub fn bif_cpu_sup_avg5_0() -> Result<Term, Exception> {
    Ok(Term::int(loadavg().map_or(0, |la| proc::sunify(la.load5))))
}

/// `cpu_sup:avg15() -> integer()` = `round(Load15 * 256)`.
#[dreamvm_bif_macro::bif(module = "cpu_sup", name = "avg15", arity = 0, cost = 5)]
pub fn bif_cpu_sup_avg15_0() -> Result<Term, Exception> {
    Ok(Term::int(loadavg().map_or(0, |la| proc::sunify(la.load15))))
}

/// `cpu_sup:nprocs() -> integer()` = the `/`-denominator field of
/// `/proc/loadavg` (`cpu_sup.erl`, `?nprocs -> PTotal`). On a read failure
/// returns the `dummy_reply(?nprocs)` value `0`.
#[dreamvm_bif_macro::bif(module = "cpu_sup", name = "nprocs", arity = 0, cost = 5)]
pub fn bif_cpu_sup_nprocs_0() -> Result<Term, Exception> {
    Ok(Term::int(loadavg().map_or(0, |la| la.total as i64)))
}

// ===========================================================================
// memsup -- system memory (O-3)
// ===========================================================================

/// `memsup:get_system_memory_data() -> [{atom(), bytes::integer()}]`.
///
/// The proplist `memsup.c::extended_show_mem` emits + `memsup.erl`'s
/// `?EXT_MEM_MAP` maps. All sizes in bytes (`kB * 1024`). Only fields the
/// kernel exposes are included (`extended_show_mem` guards each `send` on the
/// field's presence flag). `cached_memory` folds `Cached + SReclaimable` (OTP
/// maps both `MEM_CACHED` and `MEM_CACHED_X` to the same atom and sums equal
/// keys in `get_ext_memory_usage/4`). On a read failure returns the
/// `dummy_reply` shape `[]`.
///
/// OTP emits the proplist in C-emitter order; the docs guarantee neither order
/// nor a fixed key set, so DREAM emits a stable order (total, free, available,
/// buffered, cached, total_swap, free_swap, system_total) -- callers
/// pattern-match by key, not position.
#[dreamvm_bif_macro::bif(
    module = "memsup",
    name = "get_system_memory_data",
    arity = 0,
    cost = 10
)]
pub fn bif_memsup_get_system_memory_data_0() -> Result<Term, Exception> {
    let Some(mi) = read_meminfo_opt() else {
        return Ok(Term::nil());
    };
    let mut pairs = Vec::with_capacity(8);
    if let Some(v) = mi.total {
        pairs.push(mem_pair("total_memory", v));
    }
    if let Some(v) = mi.free {
        pairs.push(mem_pair("free_memory", v));
    }
    if let Some(v) = mi.available {
        pairs.push(mem_pair("available_memory", v));
    }
    if let Some(v) = mi.buffers {
        pairs.push(mem_pair("buffered_memory", v));
    }
    // cached_memory = Cached + SReclaimable (both tags fold to one atom). If
    // only one is present, emit that one; OTP sums equal keys.
    match (mi.cached, mi.sreclaimable) {
        (Some(c), Some(s)) => pairs.push(mem_pair("cached_memory", c + s)),
        (Some(c), None) => pairs.push(mem_pair("cached_memory", c)),
        (None, Some(s)) => pairs.push(mem_pair("cached_memory", s)),
        (None, None) => {}
    }
    if let Some(v) = mi.swap_total {
        pairs.push(mem_pair("total_swap", v));
    }
    if let Some(v) = mi.swap_free {
        pairs.push(mem_pair("free_swap", v));
    }
    // system_total_memory repeats MemTotal on Linux (memsup.c emits
    // MEM_SYSTEM_TOTAL = me.total).
    if let Some(v) = mi.total {
        pairs.push(mem_pair("system_total_memory", v));
    }
    Ok(list_of(pairs))
}

/// `memsup:get_memory_data() -> {Total, Allocated, Worst}`
/// (`memsup.c::get_basic_mem`): `Total = MemTotal*1024`,
/// `Allocated = (MemTotal - MemAvailable)*1024` (or `- MemFree` fallback).
/// `Worst` is `undefined` here -- DREAM serves the `memsup_system_only` shape;
/// the largest-process scan is not wired (see the scope doc's known deviation).
/// On a read failure returns `{0, 0, undefined}`.
#[dreamvm_bif_macro::bif(module = "memsup", name = "get_memory_data", arity = 0, cost = 10)]
pub fn bif_memsup_get_memory_data_0() -> Result<Term, Exception> {
    let undefined = atom("undefined");
    let Some(mi) = read_meminfo_opt() else {
        return Ok(Term::tuple(vec![Term::int(0), Term::int(0), undefined]));
    };
    let total_kb = mi.total.unwrap_or(0);
    // get_basic_mem: used = total - available, falling back to total - free.
    let used_kb = match (mi.available, mi.free) {
        (Some(avail), _) => total_kb.saturating_sub(avail),
        (None, Some(free)) => total_kb.saturating_sub(free),
        (None, None) => 0,
    };
    Ok(Term::tuple(vec![
        Term::int(kb_to_bytes(total_kb)),
        Term::int(kb_to_bytes(used_kb)),
        undefined,
    ]))
}

/// `memsup:get_os_wordsize() -> 32 | 64`
/// (`memsup.erl::get_os_wordsize_with_uname/0` maps `x86_64`/`aarch64`/... ->
/// 64). DREAM targets 64-bit headless Linux, so this returns the host pointer
/// width directly rather than shelling out to `uname -m`.
#[dreamvm_bif_macro::bif(module = "memsup", name = "get_os_wordsize", arity = 0, cost = 1)]
pub fn bif_memsup_get_os_wordsize_0() -> Result<Term, Exception> {
    Ok(Term::int((usize::BITS) as i64))
}

/// Read the host `/proc/meminfo`, or `None` if non-Linux / unreadable.
fn read_meminfo_opt() -> Option<proc::MemInfo> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    proc::read_meminfo().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_term::ReprView;

    // --- term-shape helpers driven by the proplist builders -----------------

    fn proplist_pairs(t: &Term) -> Vec<(String, i64)> {
        let mut out = Vec::new();
        let mut cur = t.clone();
        loop {
            match cur.view() {
                ReprView::Nil => return out,
                ReprView::Cons(h, tl) => {
                    let pair = match h.view() {
                        ReprView::Tuple(elems) if elems.len() == 2 => {
                            let key = match elems[0].view() {
                                ReprView::Atom(a) => a.atom().as_str().to_string(),
                                _ => panic!("proplist key is not an atom"),
                            };
                            let val = match elems[1].view() {
                                ReprView::Int(n) => n,
                                _ => panic!("proplist value is not an integer"),
                            };
                            (key, val)
                        }
                        _ => panic!("proplist element is not a 2-tuple"),
                    };
                    out.push(pair);
                    cur = tl.clone();
                }
                _ => panic!("not a proper list"),
            }
        }
    }

    #[test]
    fn avg_bifs_return_non_negative_integers() {
        // These read the live host; pin the SHAPE + invariant (non-negative
        // integer), not an exact load value.
        for v in [
            bif_cpu_sup_avg1_0_inner(),
            bif_cpu_sup_avg5_0_inner(),
            bif_cpu_sup_avg15_0_inner(),
        ] {
            match v.unwrap().view() {
                ReprView::Int(n) => assert!(n >= 0, "avg must be non-negative, got {n}"),
                other => panic!("avg must be an integer, got {other:?}"),
            }
        }
    }

    #[test]
    fn nprocs_returns_a_positive_integer_on_linux() {
        match bif_cpu_sup_nprocs_0_inner().unwrap().view() {
            ReprView::Int(n) => {
                if cfg!(target_os = "linux") {
                    assert!(n >= 1, "a live system has at least one process, got {n}");
                } else {
                    assert_eq!(n, 0, "non-Linux dummy_reply is 0");
                }
            }
            other => panic!("nprocs must be an integer, got {other:?}"),
        }
    }

    #[test]
    fn get_system_memory_data_is_a_byte_proplist_with_required_keys() {
        let term = bif_memsup_get_system_memory_data_0_inner().unwrap();
        let pairs = proplist_pairs(&term);
        if !cfg!(target_os = "linux") {
            assert!(pairs.is_empty(), "non-Linux dummy_reply is []");
            return;
        }
        let keys: Vec<&str> = pairs.iter().map(|(k, _)| k.as_str()).collect();
        for required in ["total_memory", "free_memory", "system_total_memory"] {
            assert!(
                keys.contains(&required),
                "missing key {required} in {keys:?}"
            );
        }
        // Bytes are positive on any live host, and total >= free.
        let get = |k: &str| pairs.iter().find(|(key, _)| key == k).map(|(_, v)| *v);
        let total = get("total_memory").expect("total present");
        let free = get("free_memory").expect("free present");
        assert!(total > 0, "total_memory must be positive");
        assert!(free >= 0, "free_memory must be non-negative");
        assert!(total >= free, "total_memory >= free_memory");
        // system_total_memory repeats total_memory on Linux.
        assert_eq!(get("system_total_memory"), Some(total));
    }

    #[test]
    fn get_memory_data_is_a_triple() {
        let term = bif_memsup_get_memory_data_0_inner().unwrap();
        match term.view() {
            ReprView::Tuple(elems) if elems.len() == 3 => {
                let total = match elems[0].view() {
                    ReprView::Int(n) => n,
                    o => panic!("Total not int: {o:?}"),
                };
                let alloc = match elems[1].view() {
                    ReprView::Int(n) => n,
                    o => panic!("Allocated not int: {o:?}"),
                };
                // Worst is `undefined` (system-only shape).
                match elems[2].view() {
                    ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "undefined"),
                    o => panic!("Worst not undefined atom: {o:?}"),
                }
                if cfg!(target_os = "linux") {
                    assert!(total > 0, "Total must be positive on a live host");
                    assert!(alloc >= 0 && alloc <= total, "0 <= Allocated <= Total");
                }
            }
            o => panic!("get_memory_data must be a 3-tuple, got {o:?}"),
        }
    }

    #[test]
    fn get_os_wordsize_is_64_on_a_64bit_host() {
        match bif_memsup_get_os_wordsize_0_inner().unwrap().view() {
            ReprView::Int(n) => assert!(n == 64 || n == 32, "wordsize is 32 or 64, got {n}"),
            o => panic!("wordsize must be an integer, got {o:?}"),
        }
    }
}
