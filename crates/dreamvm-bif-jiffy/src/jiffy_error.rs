//! jiffy-faithful error reasons for `encode/1,2` and `decode/1,2`.
//!
//! Real jiffy is a C NIF. Its Erlang wrapper (`src/jiffy.erl`) unwraps the
//! `{error, Reason}` tuple the NIF returns and raises `error(Reason)` -- so a
//! pure-BEAM `try/catch error:{invalid_string, _}` matches the *inner* reason
//! term, never a bare `badarg`.
//!
//! These constructors build the reason terms the BEAM observes. Shapes are
//! verified against the pinned jiffy 2.0.1 NIF (built from source in the
//! scratchpad and driven via escript) and against `c_src/encoder.c` /
//! `c_src/decoder.c`:
//!
//! - Encode value errors (`encoder.c`): `{invalid_string, Bin}`,
//!   `{invalid_object_member_key, Key}`, `{invalid_object_member, Item}`,
//!   `{invalid_object_member_arity, Item}`, `{invalid_ejson, Term}`.
//! - Decode parse errors (`decoder.c` `dec_error`): `{error, {Pos, Atom}}`
//!   where `Pos` is a 1-based byte offset and `Atom` is one of
//!   `invalid_literal`, `invalid_string`, `invalid_number`, `invalid_json`,
//!   `invalid_trailing_data`, `truncated_json`. serde_json does not expose
//!   jiffy's literal/string/number distinction, so on a serde parse error the
//!   [`crate::decode_scan`] locator re-walks the input with jiffy's own decoder
//!   state machine to recover the exact `{Pos, Atom}` byte-for-byte (verified
//!   against the pinned jiffy 2.0.1 NIF). The successful-parse trailing-data
//!   path stays serde-driven (its position already matches jiffy).
//! - Big-double range: `{range, Bin}` (`jiffy.erl` `finish_decode`).
//! - Option-list faults and a non-iodata decode argument raise `badarg` /
//!   `function_clause`, matching the jiffy wrapper's guard behaviour.

use dreamvm_error::Exception;
use dreamvm_term::Term;

/// Build a cached atom term by name. The names here are all valid ASCII.
fn atom(name: &str) -> Term {
    let a: erly_symbols::Atom = name.parse().expect("static jiffy reason atoms are valid");
    Term::atom(a)
}

/// `error({invalid_string, Binary})` -- a value (or map key) binary was not
/// valid UTF-8 and so cannot be emitted as a JSON string (encode).
pub fn invalid_string(bytes: Vec<u8>) -> Exception {
    Exception::error(Term::tuple(vec![
        atom("invalid_string"),
        Term::binary(bytes),
    ]))
}

/// `error({invalid_object_member_key, Key})` -- an object key was not a
/// stringifiable term (binary, atom, integer or float).
pub fn invalid_object_member_key(key: Term) -> Exception {
    Exception::error(Term::tuple(vec![atom("invalid_object_member_key"), key]))
}

/// `error({invalid_object_member, Item})` -- an EJSON object member was not a
/// tuple at all (e.g. `{[1]}`).
pub fn invalid_object_member(item: Term) -> Exception {
    Exception::error(Term::tuple(vec![atom("invalid_object_member"), item]))
}

/// `error({invalid_object_member_arity, Item})` -- an EJSON object member was a
/// tuple of the wrong arity (not a 2-tuple, e.g. `{[{a}]}`).
pub fn invalid_object_member_arity(item: Term) -> Exception {
    Exception::error(Term::tuple(vec![atom("invalid_object_member_arity"), item]))
}

/// `error({invalid_ejson, Term})` -- a term has no JSON representation
/// (an arbitrary tuple, fun, pid, ref, port, resource, ...).
pub fn invalid_ejson(term: Term) -> Exception {
    Exception::error(Term::tuple(vec![atom("invalid_ejson"), term]))
}

/// `error({Position, invalid_json})` -- generic malformed-JSON decode fault.
pub fn invalid_json(position: i64) -> Exception {
    Exception::error(Term::tuple(vec![
        Term::from(position),
        atom("invalid_json"),
    ]))
}

/// `error({Position, invalid_literal})` -- a bare word beginning `t` / `f` / `n`
/// that does not complete `true` / `false` / `null` (`decoder.c` `st_value`).
pub fn invalid_literal(position: i64) -> Exception {
    Exception::error(Term::tuple(vec![
        Term::from(position),
        atom("invalid_literal"),
    ]))
}

/// `error({Position, invalid_string})` -- a malformed string literal on the
/// *decode* path: an unterminated string, a control byte, a bad `\` escape, a
/// bad `\u` sequence, or invalid UTF-8 (`decoder.c` `dec_string`).
///
/// Distinct from the encode-side [`invalid_string`] (`{invalid_string, Bin}`):
/// the decode fault carries a byte position, not the offending binary.
pub fn invalid_string_decode(position: i64) -> Exception {
    Exception::error(Term::tuple(vec![
        Term::from(position),
        atom("invalid_string"),
    ]))
}

/// `error({Position, invalid_number})` -- a malformed numeric token: a stray
/// sign, a leading zero followed by a digit, or a missing fraction / exponent
/// digit (`decoder.c` `dec_number` / the ffc number grammar).
pub fn invalid_number(position: i64) -> Exception {
    Exception::error(Term::tuple(vec![
        Term::from(position),
        atom("invalid_number"),
    ]))
}

/// `error({Position, truncated_json})` -- the input ended before a complete
/// JSON term was parsed (serde EOF). jiffy uses this atom for empty / truncated
/// input.
pub fn truncated_json(position: i64) -> Exception {
    Exception::error(Term::tuple(vec![
        Term::from(position),
        atom("truncated_json"),
    ]))
}

/// `error({Position, invalid_trailing_data})` -- a complete JSON term was
/// parsed but non-whitespace bytes follow it, and `return_trailer` was not set.
pub fn invalid_trailing_data(position: i64) -> Exception {
    Exception::error(Term::tuple(vec![
        Term::from(position),
        atom("invalid_trailing_data"),
    ]))
}

/// `error({range, Bin})` -- a numeric token was a "big double" whose magnitude
/// overflows an Erlang float (e.g. `1e400`). `Bin` is the source token bytes.
pub fn range(source: Vec<u8>) -> Exception {
    Exception::error(Term::tuple(vec![atom("range"), Term::binary(source)]))
}

/// `error(badarg)` -- an unrecognised or malformed option in the option list.
/// jiffy's option parser (`util.c` `should_encode` / the opts loop) returns
/// `{error, badarg}` for any option it does not understand.
pub fn badarg() -> Exception {
    Exception::error(atom("badarg"))
}

/// `error(function_clause)` -- the decode argument was neither a binary nor an
/// iolist. jiffy's `decode/2` has no matching clause (`is_binary` and
/// `is_list` both fail), so the BEAM raises `function_clause`.
pub fn function_clause() -> Exception {
    Exception::error(atom("function_clause"))
}
