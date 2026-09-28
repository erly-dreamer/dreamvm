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

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
    NativeOutcome,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::Exception;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{RegionSetTermBuildRejection, RegionSetTermProjectionRejection};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{ReprView, Term};

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_failure<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected record call leaves the exception terminal available")
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_projection_failure(rejection: RegionSetTermProjectionRejection) -> ExceptionSpec {
    match rejection {
        RegionSetTermProjectionRejection::Allocation => ExceptionSpec::SystemLimit,
        _ => ExceptionSpec::RustPanic,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_access_failure(rejection: BifArgAccessRejection) -> ExceptionSpec {
    match rejection {
        BifArgAccessRejection::Projection(rejection) => selected_projection_failure(rejection),
        _ => ExceptionSpec::RustPanic,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_install_failure(rejection: NativeCallInstallRejection) -> ExceptionSpec {
    match rejection {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        _ => ExceptionSpec::RustPanic,
    }
}

/// The record argument, or `badarg` for anything else.
///
/// OTP raises `badarg` -- not `{badrecord, T}` -- from these NIFs when handed a
/// non-record: `records:get_module({x,y})` is `error:badarg`, verified against
/// OTP 29.0.5.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn record_arg(term: &Term) -> Result<&dreamvm_term::NativeRecord, Exception> {
    match term.view() {
        ReprView::NativeRecord(record) => Ok(record),
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// `records:get_module(Record) -> module()`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "records", name = "get_module", arity = 1, cost = 1)]
pub fn bif_records_get_module(record: Term) -> Result<Term, Exception> {
    Ok(Term::atom_indexed(record_arg(&record)?.module.clone()))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "records", name = "get_module", arity = 1, cost = 1)]
pub fn bif_records_get_module_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let module = match args.with_term_ref(0, |value| {
        value.with_native_record(|record| record.module().clone())
    }) {
        Ok(Ok(Some(module))) => module,
        Ok(Ok(None)) => return selected_failure(call, ExceptionSpec::Badarg),
        Ok(Err(rejection)) => {
            return selected_failure(call, selected_projection_failure(rejection));
        }
        Err(rejection) => return selected_failure(call, selected_access_failure(rejection)),
    };
    call.return_atom(args, module)
        .unwrap_or_else(|rejection| selected_failure(call, selected_install_failure(rejection)))
}

/// `records:get_name(Record) -> atom()`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "records", name = "get_name", arity = 1, cost = 1)]
pub fn bif_records_get_name(record: Term) -> Result<Term, Exception> {
    Ok(Term::atom_indexed(record_arg(&record)?.name.clone()))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "records", name = "get_name", arity = 1, cost = 1)]
pub fn bif_records_get_name_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let name = match args.with_term_ref(0, |value| {
        value.with_native_record(|record| record.name().clone())
    }) {
        Ok(Ok(Some(name))) => name,
        Ok(Ok(None)) => return selected_failure(call, ExceptionSpec::Badarg),
        Ok(Err(rejection)) => {
            return selected_failure(call, selected_projection_failure(rejection));
        }
        Err(rejection) => return selected_failure(call, selected_access_failure(rejection)),
    };
    call.return_atom(args, name)
        .unwrap_or_else(|rejection| selected_failure(call, selected_install_failure(rejection)))
}

/// `records:get_field_names(Record) -> [atom()]`.
///
/// Declaration order, which is the order `NativeRecord::fields` preserves and
/// the order `write_record/4` prints.
#[cfg(not(feature = "term-heap-kernel-migration"))]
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

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "records", name = "get_field_names", arity = 1, cost = 1)]
pub fn bif_records_get_field_names_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let fields = match args.with_term_ref(0, |value| {
        value.with_native_record(|record| {
            let mut fields = Vec::new();
            fields
                .try_reserve_exact(record.field_count())
                .map_err(|_| ExceptionSpec::SystemLimit)?;
            for index in 0..record.field_count() {
                let field = record.field_name(index).ok_or(ExceptionSpec::RustPanic)?;
                fields.push(field.clone());
            }
            Ok::<_, ExceptionSpec>(fields)
        })
    }) {
        Ok(Ok(Some(Ok(fields)))) => fields,
        Ok(Ok(Some(Err(exception)))) => return selected_failure(call, exception),
        Ok(Ok(None)) => return selected_failure(call, ExceptionSpec::Badarg),
        Ok(Err(rejection)) => {
            return selected_failure(call, selected_projection_failure(rejection));
        }
        Err(rejection) => return selected_failure(call, selected_access_failure(rejection)),
    };
    call.return_built(args, &[], move |builder| {
        let mut list = builder.nil()?;
        for field in fields.into_iter().rev() {
            let atom = builder.atom(field)?;
            list = builder.cons(atom, list)?;
        }
        builder.select(list)
    })
    .unwrap_or_else(|rejection| selected_failure(call, selected_install_failure(rejection)))
}

/// `records:is_exported(Record) -> boolean()`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "records", name = "is_exported", arity = 1, cost = 1)]
pub fn bif_records_is_exported(record: Term) -> Result<Term, Exception> {
    let exported = record_arg(&record)?.is_exported;
    Ok(Term::atom(
        erly_symbols::Atom::from_utf8(if exported { b"true" } else { b"false" })
            .expect("static atom"),
    ))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "records", name = "is_exported", arity = 1, cost = 1)]
pub fn bif_records_is_exported_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let exported = match args.with_term_ref(0, |value| {
        value.with_native_record(|record| record.is_exported())
    }) {
        Ok(Ok(Some(exported))) => exported,
        Ok(Ok(None)) => return selected_failure(call, ExceptionSpec::Badarg),
        Ok(Err(rejection)) => {
            return selected_failure(call, selected_projection_failure(rejection));
        }
        Err(rejection) => return selected_failure(call, selected_access_failure(rejection)),
    };
    call.return_bool(args, exported)
        .unwrap_or_else(|rejection| selected_failure(call, selected_install_failure(rejection)))
}

/// `records:get(Key, Record) -> dynamic()`.
///
/// An absent field is `badarg`, matching OTP: `records:get(y, #test:a{x = 1})`
/// raises rather than answering `undefined`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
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

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "records", name = "get", arity = 2, cost = 1)]
pub fn bif_records_get_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let terminal = args.with_term_ref_pair(0, 1, |key, record| {
        let Some(field) = key.as_atom()? else {
            return Ok(None);
        };
        record.with_native_record_field(&field, |value| call.return_term(value))
    });
    match terminal {
        Ok(Ok(Some(Ok(outcome)))) => outcome,
        Ok(Ok(Some(Err(rejection)))) => selected_failure(call, selected_install_failure(rejection)),
        Ok(Ok(None)) => selected_failure(call, ExceptionSpec::Badarg),
        Ok(Err(rejection)) => selected_failure(call, selected_projection_failure(rejection)),
        Err(rejection) => selected_failure(call, selected_access_failure(rejection)),
    }
}
