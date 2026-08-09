//! `records:*` -- OTP 29's native-record accessors.
//!
//! OTP 29 added typed records as a first-class term (`-record #point{...}`),
//! and `lib/stdlib/src/records.erl` exposes them through eight NIF stubs.
//! DREAM's [`dreamvm_term::NativeRecord`] already carries everything the
//! read-side five need -- module, name, export flag, and the fields in
//! declaration order -- so they are direct answers rather than new state.
//!
//! ## Why these came first
//!
//! Not for their own sake. `io_lib:write_record/4` calls `records:get_module/1`,
//! `records:get_name/1` and `records:get_field_names/1` to render `#Mod:Name{...}`,
//! so with the stubs unimplemented every `~p`, `~w`, `io_lib:write/1` and
//! Elixir `inspect/1` of a native record raised `undefined`.
//!
//! That was not a cosmetic gap. Elixir's ExUnit inspects values when it reports
//! a failure, so a suite containing ONE failing native-record test crashed the
//! Logger formatter (`DEFAULT FORMATTER CRASHED`,
//! `simple_handler_process_dead`) and aborted the whole run -- leaving every
//! later case unrun. It is the single mechanism behind the largest cluster of
//! divergences in DREAM's Elixir conformance tier.
//!
//! ## What is not here
//!
//! `create/4`, `update/4` and `get_definition/2` need a module's record
//! DEFINITIONS rather than an instance's contents, which is loader state this
//! module does not have. They keep their `undefined` stubs.
//!
//! OTP source: `lib/stdlib/src/records.erl`, `lib/stdlib/src/io_lib.erl`
//! (`write_record/4`), OTP 29.0.5.

use dreamvm_error::Exception;
use dreamvm_term::{ReprView, Term};

/// The record argument, or `badarg` for anything else.
///
/// OTP raises `badarg` -- not `{badrecord, T}` -- from these NIFs when handed a
/// non-record: `records:get_module({x,y})` is `error:badarg`, verified against
/// OTP 29.0.5.
fn record_arg(term: &Term) -> Result<&dreamvm_term::NativeRecord, Exception> {
    match term.view() {
        ReprView::NativeRecord(record) => Ok(record),
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// `records:get_module(Record) -> module()`.
#[dreamvm_bif_macro::bif(module = "records", name = "get_module", arity = 1, cost = 1)]
pub fn bif_records_get_module(record: Term) -> Result<Term, Exception> {
    Ok(Term::atom_indexed(record_arg(&record)?.module.clone()))
}

/// `records:get_name(Record) -> atom()`.
#[dreamvm_bif_macro::bif(module = "records", name = "get_name", arity = 1, cost = 1)]
pub fn bif_records_get_name(record: Term) -> Result<Term, Exception> {
    Ok(Term::atom_indexed(record_arg(&record)?.name.clone()))
}

/// `records:get_field_names(Record) -> [atom()]`.
///
/// Declaration order, which is the order `NativeRecord::fields` preserves and
/// the order `write_record/4` prints.
#[dreamvm_bif_macro::bif(module = "records", name = "get_field_names", arity = 1, cost = 1)]
pub fn bif_records_get_field_names(record: Term) -> Result<Term, Exception> {
    let record = record_arg(&record)?;
    Ok(record
        .fields
        .iter()
        .rev()
        .fold(Term::nil(), |acc, (name, _)| {
            Term::cons(Term::atom_indexed(name.clone()), acc)
        }))
}

/// `records:is_exported(Record) -> boolean()`.
#[dreamvm_bif_macro::bif(module = "records", name = "is_exported", arity = 1, cost = 1)]
pub fn bif_records_is_exported(record: Term) -> Result<Term, Exception> {
    let exported = record_arg(&record)?.is_exported;
    Ok(Term::atom(
        erly_symbols::Atom::from_utf8(if exported { b"true" } else { b"false" })
            .expect("static atom"),
    ))
}

/// `records:get(Key, Record) -> dynamic()`.
///
/// An absent field is `badarg`, matching OTP: `records:get(y, #test:a{x = 1})`
/// raises rather than answering `undefined`.
#[dreamvm_bif_macro::bif(module = "records", name = "get", arity = 2, cost = 1)]
pub fn bif_records_get(key: Term, record: Term) -> Result<Term, Exception> {
    let record = record_arg(&record)?;
    let ReprView::Atom(field) = key.view() else {
        return Err(Exception::badarg_no_interner());
    };
    record
        .field(field)
        .cloned()
        .ok_or_else(Exception::badarg_no_interner)
}
