//! General-purpose `erlang:` BIFs needed by OTP stdlib modules.
//!
//! Covers list operations, map accessors, logical guards, exception raise,
//! and process-dictionary stubs. These are all used by gen_server, gen,
//! proc_lib, supervisor, gen_statem, and application.beam files.
//!
//! ## OTP sources
//!
//! - `erts/emulator/beam/bif.c` -- hd/1, tl/1, length/1, element/2,
//!   max/2, min/2, and/2, or/2, get/1, put/2, raise/2, node/1.
//! - `erts/emulator/beam/erl_map.c` -- map_size/1, map_get/2, is_map_key/2.
//!
//! ## Process dictionary stubs (v0.4)
//!
//! `erlang:get/1` and `erlang:put/2` are process-context BIFs that need
//! access to the calling process's dictionary. At v0.4, these are registered
//! in the static `BIF_REGISTRY` (for IR lowering) as stubs that return
//! `undefined`/`ok` respectively. The interpreter's `Bif1`/`Bif2` dispatch
//! arms check `proc_ctx` and override these stubs with real process-dict
//! access when a `ProcessBifCtx` is available.
//!
//! ## Node stub (v0.4)
//!
//! `erlang:node/1` returns `nonode@nohost` for all inputs. Real distribution
//! support lands at v0.5.

use std::sync::OnceLock;

use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};

/// Reduction cost for list, map, and general stdlib BIFs.
pub const STDLIB_COST: u32 = 1;

// ---------------------------------------------------------------------------
// Atom helpers
// ---------------------------------------------------------------------------

#[inline]
fn atom_nonode() -> Term {
    static NONODE: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let a = NONODE
        .get_or_init(|| {
            erly_symbols::Atom::from_utf8(b"nonode@nohost").expect("nonode@nohost is valid atom")
        })
        .clone();
    Term::atom(a)
}

#[inline]
fn atom_undefined() -> Term {
    static UNDEF: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let a = UNDEF
        .get_or_init(|| {
            erly_symbols::Atom::from_utf8(b"undefined").expect("undefined is valid atom")
        })
        .clone();
    Term::atom(a)
}

#[inline]
fn atom_true() -> Term {
    static TRUE: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let a = TRUE
        .get_or_init(|| erly_symbols::Atom::from_utf8(b"true").expect("true is valid atom"))
        .clone();
    Term::atom(a)
}

#[inline]
fn atom_false() -> Term {
    static FALSE: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let a = FALSE
        .get_or_init(|| erly_symbols::Atom::from_utf8(b"false").expect("false is valid atom"))
        .clone();
    Term::atom(a)
}

#[inline]
fn bool_term(b: bool) -> Term {
    if b { atom_true() } else { atom_false() }
}

// ---------------------------------------------------------------------------
// erlang:hd/1
// ---------------------------------------------------------------------------

/// `erlang:hd/1` -- return the head element of a list.
///
/// Raises `error:badarg` if the argument is not a non-empty list (cons cell).
///
/// OTP source: `bif.c` `hd_1`: `if (is_nil(BIF_ARG_1) || is_not_list(BIF_ARG_1))
/// BIF_ERROR(BIF_P, BADARG); BIF_RET(CAR(list_val(BIF_ARG_1)));`
#[dreamvm_bif_macro::bif(module = "erlang", name = "hd", arity = 1, cost = 1)]
pub fn bif_hd(list: Term) -> Result<Term, Exception> {
    match &list.0 {
        Repr::Cons(cell) => Ok(cell.0.clone()),
        _ => Err(Exception::badarg_no_interner()),
    }
}

// ---------------------------------------------------------------------------
// erlang:tl/1
// ---------------------------------------------------------------------------

/// `erlang:tl/1` -- return the tail of a list.
///
/// Raises `error:badarg` if the argument is not a non-empty list.
///
/// OTP source: `bif.c` `tl_1`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "tl", arity = 1, cost = 1)]
pub fn bif_tl(list: Term) -> Result<Term, Exception> {
    match &list.0 {
        Repr::Cons(cell) => Ok(cell.1.clone()),
        _ => Err(Exception::badarg_no_interner()),
    }
}

// ---------------------------------------------------------------------------
// erlang:length/1
// ---------------------------------------------------------------------------

/// `erlang:length/1` -- return the length of a proper list.
///
/// Raises `error:badarg` on improper lists or non-list arguments.
///
/// OTP source: `bif.c` `length_1`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "length", arity = 1, cost = 1)]
pub fn bif_length(list: Term) -> Result<Term, Exception> {
    let mut count: i64 = 0;
    let mut cur = list;
    loop {
        match cur.0 {
            Repr::Nil => return Ok(Term::from(count)),
            Repr::Cons(cell) => {
                count += 1;
                cur = cell.1;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
}

// ---------------------------------------------------------------------------
// erlang:element/2
// ---------------------------------------------------------------------------

/// `erlang:element/2` -- return the N-th element of a tuple (1-indexed).
///
/// Raises `error:badarg` if N is out of range or the second arg is not a tuple.
///
/// OTP source: `bif.c` `element_2`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "element", arity = 2, cost = 1)]
pub fn bif_element(index: Term, tuple: Term) -> Result<Term, Exception> {
    let n = match &index.0 {
        Repr::Int(n) => *n,
        _ => return Err(Exception::badarg_no_interner()),
    };
    if n < 1 {
        return Err(Exception::badarg_no_interner());
    }
    match &tuple.0 {
        Repr::Tuple(elems) => {
            let idx = (n - 1) as usize;
            elems
                .get(idx)
                .cloned()
                .ok_or_else(Exception::badarg_no_interner)
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

// ---------------------------------------------------------------------------
// erlang:map_size/1
// ---------------------------------------------------------------------------

/// `erlang:map_size/1` -- return the number of key-value pairs in a map.
///
/// Raises `error:badarg` on non-map arguments.
///
/// OTP source: `erl_map.c` `map_size_1`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "map_size", arity = 1, cost = 1)]
pub fn bif_map_size(map: Term) -> Result<Term, Exception> {
    match &map.0 {
        Repr::Map(pairs) => Ok(Term::from(pairs.len() as i64)),
        _ => Err(Exception::badarg_no_interner()),
    }
}

// ---------------------------------------------------------------------------
// erlang:map_get/2
// ---------------------------------------------------------------------------

/// `erlang:map_get/2` -- return the value associated with a key in a map.
///
/// Raises `error:{badkey, Key}` if the key is not present.
/// Raises `error:badarg` if the second argument is not a map.
///
/// OTP source: `erl_map.c` `map_get_2`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "map_get", arity = 2, cost = 1)]
pub fn bif_map_get(key: Term, map: Term) -> Result<Term, Exception> {
    match &map.0 {
        Repr::Map(pairs) => {
            for (k, v) in pairs {
                if k == &key {
                    return Ok(v.clone());
                }
            }
            Err(Exception::badkey_no_interner(key))
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

// ---------------------------------------------------------------------------
// erlang:is_map_key/2
// ---------------------------------------------------------------------------

/// `erlang:is_map_key/2` -- return `true` if key exists in map, `false` otherwise.
///
/// Raises `error:badarg` if the second argument is not a map.
///
/// OTP source: `erl_map.c` `is_map_key_2`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "is_map_key", arity = 2, cost = 1)]
pub fn bif_is_map_key(key: Term, map: Term) -> Result<Term, Exception> {
    match &map.0 {
        Repr::Map(pairs) => {
            let found = pairs.iter().any(|(k, _)| k == &key);
            Ok(bool_term(found))
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

// ---------------------------------------------------------------------------
// erlang:max/2
// ---------------------------------------------------------------------------

/// `erlang:max/2` -- return the larger of two terms (uses BEAM term order).
///
/// Always succeeds; uses the same ordering as `>`.
///
/// OTP source: `bif.c` `max_2`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "max", arity = 2, cost = 1)]
pub fn bif_max(a: Term, b: Term) -> Result<Term, Exception> {
    if a >= b { Ok(a) } else { Ok(b) }
}

// ---------------------------------------------------------------------------
// erlang:min/2
// ---------------------------------------------------------------------------

/// `erlang:min/2` -- return the smaller of two terms (uses BEAM term order).
///
/// Always succeeds.
///
/// OTP source: `bif.c` `min_2`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "min", arity = 2, cost = 1)]
pub fn bif_min(a: Term, b: Term) -> Result<Term, Exception> {
    if a <= b { Ok(a) } else { Ok(b) }
}

// ---------------------------------------------------------------------------
// erlang:and/2
// ---------------------------------------------------------------------------

/// `erlang:and/2` -- boolean AND.
///
/// Raises `error:badarg` if either argument is not a boolean atom.
///
/// OTP source: `bif.c` `and_2`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "and", arity = 2, cost = 1)]
pub fn bif_and(a: Term, b: Term) -> Result<Term, Exception> {
    let av = bool_val(&a)?;
    let bv = bool_val(&b)?;
    Ok(bool_term(av && bv))
}

// ---------------------------------------------------------------------------
// erlang:or/2
// ---------------------------------------------------------------------------

/// `erlang:or/2` -- boolean OR.
///
/// Raises `error:badarg` if either argument is not a boolean atom.
///
/// OTP source: `bif.c` `or_2`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "or", arity = 2, cost = 1)]
pub fn bif_or(a: Term, b: Term) -> Result<Term, Exception> {
    let av = bool_val(&a)?;
    let bv = bool_val(&b)?;
    Ok(bool_term(av || bv))
}

/// Extract a boolean from a `Term`, raising `badarg` on non-booleans.
#[inline]
fn bool_val(t: &Term) -> Result<bool, Exception> {
    match &t.0 {
        Repr::Atom(idx) => match idx.atom().as_str() {
            "true" => Ok(true),
            "false" => Ok(false),
            _ => Err(Exception::badarg_no_interner()),
        },
        _ => Err(Exception::badarg_no_interner()),
    }
}

// ---------------------------------------------------------------------------
// erlang:raise/2
// ---------------------------------------------------------------------------

/// `erlang:raise/2` -- internal BEAM raise instruction.
///
/// In OTP's BEAM bytecode, the `{bif, raise, Fail, [StacktaceOrClass, Value], Dst}`
/// instruction raises an exception. The two-argument form takes
/// `(Class, Reason)` where Class is one of `error`, `exit`, `throw`.
///
/// This is the BEAM-internal form; the public API is `erlang:raise/3`.
///
/// OTP source: `bif.c` raise implementation.
#[dreamvm_bif_macro::bif(module = "erlang", name = "raise", arity = 2, cost = 1)]
pub fn bif_raise(class: Term, reason: Term) -> Result<Term, Exception> {
    let exc = match &class.0 {
        Repr::Atom(idx) => match idx.atom().as_str() {
            "error" => Exception::error(reason),
            "exit" => Exception::exit(reason),
            "throw" => Exception::throw(reason),
            _ => Exception::error(reason),
        },
        _ => Exception::error(reason),
    };
    Err(exc)
}

// ---------------------------------------------------------------------------
// erlang:node/1
// ---------------------------------------------------------------------------

/// `erlang:node/1` -- return the node name of a Pid, Port, or Ref.
///
/// v0.4 stub: returns `nonode@nohost` for all inputs. Real distribution
/// support lands at v0.5.
///
/// OTP source: `bif.c` `node_1`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "node", arity = 1, cost = 1)]
pub fn bif_node_1(_pid_or_ref: Term) -> Result<Term, Exception> {
    Ok(atom_nonode())
}

// ---------------------------------------------------------------------------
// erlang:get/1 (process-dictionary stub)
// ---------------------------------------------------------------------------

/// `erlang:get/1` -- fetch a value from the process dictionary.
///
/// v0.4 stub: always returns `undefined`. The interpreter's `Bif1` dispatch
/// arm overrides this with real process-dictionary access when `proc_ctx` is
/// available. The stub exists only to satisfy IR lowering's BIF resolver.
///
/// OTP source: `bif.c` `get_1`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "get", arity = 1, cost = 1)]
pub fn bif_get_1(_key: Term) -> Result<Term, Exception> {
    // v0.4: process-dict lookup is overridden by the interpreter when proc_ctx
    // is available. This stub satisfies IR lowering's BIF resolver requirement.
    Ok(atom_undefined())
}

// ---------------------------------------------------------------------------
// erlang:put/2 (process-dictionary stub)
// ---------------------------------------------------------------------------

/// `erlang:put/2` -- store a key-value pair in the process dictionary.
///
/// v0.4 stub: always returns `undefined` (the old value). The interpreter's
/// `Bif2` dispatch arm overrides this with real process-dictionary access when
/// `proc_ctx` is available. The stub exists only to satisfy IR lowering.
///
/// OTP source: `bif.c` `put_2`.
#[dreamvm_bif_macro::bif(module = "erlang", name = "put", arity = 2, cost = 1)]
pub fn bif_put_2(_key: Term, _val: Term) -> Result<Term, Exception> {
    // v0.4: overridden by the interpreter when proc_ctx is available.
    Ok(atom_undefined())
}
