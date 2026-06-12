//! jiffy-faithful error reasons for `encode/1` and `decode/1`.
//!
//! Real jiffy is a C NIF. Its Erlang wrapper (`src/jiffy.erl`) unwraps the
//! `{error, Reason}` tuple the NIF returns and raises `error(Reason)` -- so a
//! pure-BEAM `try/catch error:{invalid_string, _}` matches the *inner* reason
//! term, never `badarg`. DREAM previously raised a flat `error(badarg)` for
//! every failure, which a jiffy-aware `try/catch` would silently fail to catch.
//!
//! These constructors build the reason terms the BEAM observes, matching the
//! shapes in davisp/jiffy:
//!
//! - `c_src/encoder.c` `make_error`     -> `{error, ReasonAtom}` -> `error(ReasonAtom)`
//! - `c_src/encoder.c` `make_obj_error` -> `{error, {ReasonAtom, Term}}` -> `error({ReasonAtom, Term})`
//! - `src/jiffy.erl` `encode/2` / `decode/2`: `{error, Error} -> error(Error)`
//!
//! Encode error atoms come from `encoder.c` (`invalid_string`,
//! `invalid_object_member_key`, `invalid_ejson`). Decode malformed-JSON errors
//! take jiffy's `{Position, invalid_json}` shape (`decoder.c`); DREAM is
//! serde_json-backed and cannot reproduce jiffy's exact byte offset, so the
//! position is best-effort -- the *shape* and reason atom are what a `try/catch`
//! pattern matches on.

use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};

/// Build a cached atom term by name. The names here are all valid ASCII.
fn atom(name: &str) -> Term {
    let a: erly_symbols::Atom = name.parse().expect("static jiffy reason atoms are valid");
    Term::atom(a)
}

/// `error({invalid_string, Binary})` -- a value (or map key) binary was not
/// valid UTF-8 and so cannot be emitted as a JSON string.
///
/// jiffy: `encoder.c` emits `{error, {invalid_string, Bin}}`; the wrapper
/// raises `error({invalid_string, Bin})`.
pub fn invalid_string(bytes: Vec<u8>) -> Exception {
    let reason = Term(Repr::Tuple(Box::new(vec![
        atom("invalid_string"),
        Term(Repr::Binary(Box::new(bytes))),
    ])));
    Exception::error(reason)
}

/// `error({invalid_object_member_key, Key})` -- a map key was not a string-like
/// term (binary or atom) and so cannot be a JSON object key.
///
/// jiffy: `encoder.c` `make_obj_error` with `invalid_object_member_key`.
pub fn invalid_object_member_key(key: Term) -> Exception {
    let reason = Term(Repr::Tuple(Box::new(vec![
        atom("invalid_object_member_key"),
        key,
    ])));
    Exception::error(reason)
}

/// `error({invalid_ejson, Term})` -- a term has no JSON representation
/// (tuple, fun, pid, ref, port, resource, bignum, improper-list tail).
///
/// jiffy: `encoder.c` `make_obj_error` with the offending term as detail.
pub fn invalid_ejson(term: Term) -> Exception {
    let reason = Term(Repr::Tuple(Box::new(vec![atom("invalid_ejson"), term])));
    Exception::error(reason)
}

/// `error({Position, invalid_json})` -- malformed JSON on decode.
///
/// jiffy: `decoder.c` returns `{error, {Pos, invalid_json}}`; the wrapper
/// raises `error({Pos, invalid_json})`. `position` is best-effort (serde_json
/// column); the reason atom and tuple shape are the stable contract.
pub fn invalid_json(position: i64) -> Exception {
    let reason = Term(Repr::Tuple(Box::new(vec![
        Term::from(position),
        atom("invalid_json"),
    ])));
    Exception::error(reason)
}

/// `error({Position, invalid_json})` with a zero position -- used where DREAM
/// has no byte offset to report (e.g. non-UTF-8 input bytes that never reach
/// the JSON parser). jiffy would report position 0 for a leading-byte fault.
pub fn invalid_json_at_start() -> Exception {
    invalid_json(0)
}

/// `error(invalid_argument)` -- the decode argument was not iodata (a binary).
///
/// jiffy's `decode/1` requires iodata; a non-binary argument fails the NIF's
/// input check. DREAM reports this as `error(invalid_argument)` rather than a
/// flat `badarg`, keeping decode failures inside the `error` class with a
/// descriptive reason atom.
pub fn invalid_argument() -> Exception {
    Exception::error(atom("invalid_argument"))
}
