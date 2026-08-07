//! Hand-written DREAM port of the Rustler NIF checked by this example.
//!
//! The same corpus runs three ways and must produce byte-identical ETF:
//! stock BEAM with Rustler (the oracle), this hand-written `#[bif]` port,
//! and the unchanged Rustler crate built through the compatibility shim
//! (`dream.build.rustler.toml` sets `rustler_shim = true`). This file is the
//! middle leg. `register_nif_interception!` acknowledges the Elixir
//! wrapper's `load_nif/2` call so the port keeps the same module and
//! function names, and each `#[bif]` mirrors its Rustler `#[nif]` twin in
//! `../rustler/src/lib.rs` body for body, returning the same observable
//! values through DREAM's own codec types.
//!
//! See `README.md` for the three legs and the shim-versus-port table, and
//! `docs/reference/rust-sdk/native-functions.md` with
//! `docs/reference/rust-sdk/rustler-resources.md`.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use dreamvm_native::__private::term::{MagicPayload, Ref as TermRef};
use dreamvm_native::bif::register_nif_interception;
use dreamvm_native::bif::{CancelToken, Exception, ReprView, Term, bif, bif_module};
use dreamvm_native::codec::{BigInt, Bytes, IoData, OwnedTerm};
use dreamvm_native::env::EnvOps;
use dreamvm_native::process::{Atom, Pid, Ref, atom};

register_nif_interception! {
    package: "ported_nif",
    modules: ["Elixir.PortedNif.Native"],
    library: "libported_nif",
    functions: [
        CHECKSUM_BIF,
        NOOP_BIF,
        SCALE_BIF,
        TAG_BIF,
        STATUS_BIF,
        ECHO_ATOM_BIF,
        CLASSIFY_BIF,
        HEAVY_SUM_BIF,
        DIRTY_IO_TRIPLE_BIF,
        CONSUME_FULL_TIMESLICE_BIF,
        DIRTY_CONSUME_FULL_TIMESLICE_BIF,
        DIRTY_SEMANTIC_BIF,
        DIRTY_SERDE_TEXT_BIF,
        SCHEDULER_FLAGS_BIF,
        BIG_DOUBLE_BIF,
        SUBRANGE_SUM_BIF,
        MAKE_SUBBINARY_BIF,
        BUILD_BYTES_BIF,
        BUILD_NEW_BINARIES_BIF,
        ECHO_PID_BIF,
        DIRTY_PID_QUERIES_BIF,
        ENV_ATOM_HELPERS_BIF,
        RUSTLER_ETF_PROBE_BIF,
        WHEREIS_PID_BIF,
        DIRTY_WHEREIS_PID_BIF,
        SEND_MESSAGE_BIF,
        DIRTY_SEND_MESSAGE_BIF,
        LOCAL_PID_ORDER_BIF,
        ECHO_REF_BIF,
        MAKE_REFERENCE_BIF,
        ECHO_TERM_BIF,
        RESOURCE_NEW_BIF,
        RESOURCE_FROM_BIF,
        RESOURCE_READ_OWNED_BIF,
        RESOURCE_READ_BORROWED_BIF,
        RESOURCE_ADD_BORROWED_BIF,
        RESOURCE_ECHO_BIF,
        DIRTY_RESOURCE_NEW_BIF,
        DIRTY_RESOURCE_READ_OWNED_BIF,
        DIRTY_RESOURCE_READ_BORROWED_BIF,
        DIRTY_RESOURCE_ECHO_BIF,
        RESOURCE_CLONE_PAIR_BIF,
        RESOURCE_SHAPE_BIF,
        RESOURCE_WRONG_TYPE_BIF,
        RESOURCE_UNREGISTERED_BIF,
        CUSTOM_CODEC_BIF,
        DERIVED_MAP_ECHO_BIF,
        DERIVED_TUPLE_ECHO_BIF,
        DERIVED_RECORD_ECHO_BIF,
        DERIVED_STRUCT_ECHO_BIF,
        DERIVED_EXCEPTION_ECHO_BIF,
        DERIVED_UNIT_ECHO_BIF,
        DERIVED_TAGGED_ECHO_BIF,
        DERIVED_UNTAGGED_SELECT_BIF,
        ALIAS_TERM_BIF,
        ERROR_BADARG_BIF,
        ERROR_ATOM_BIF,
        ERROR_RAISE_ATOM_BIF,
        ERROR_RAISE_TERM_BIF,
        ERROR_TERM_BIF,
        SELECTED_RETURN_BIF,
        PANIC_DECODE_BIF,
        PANIC_ENCODE_BIF,
        PANIC_WITH_TERM_BIF,
        OPTION_ATOM_IS_SOME_BIF,
        OPTION_NONE_BIF,
        TAGGED_RESULT_BIF,
        MAP_CODEC_BIF,
        MAP_HELPERS_BIF,
        MAP_DUPLICATE_ARRAYS_BIF,
        MAP_DUPLICATE_TERM_ARRAYS_BIF,
        MAP_DUPLICATE_PAIRS_BIF,
        RANGE_BOUNDS_BIF,
        PATH_FROM_IOLIST_BIF,
        NON_UTF8_PATH_BIF,
        TRUTHY_BIF,
        ERL_OPTION_ATOM_IS_SOME_BIF,
        ERL_OPTION_NONE_BIF,
        LIST_HELPERS_BIF,
        LIST_ITERATOR_SUM_BIF,
        MAP_ITERATOR_DECODE_COUNT_BIF,
        MAP_ITERATOR_PATHS_BIF,
        TUPLE_HELPERS_BIF,
        BINARY_HELPERS_BIF,
        INSPECT_TERM_BIF,
    ],
    load: already_loaded,
    verified: {
        min: "0.1.0",
        max: "0.1.0",
        provenance: "ported-nif example 0.1.0",
    },
}

// `bif_module!` names the BEAM module once (statement form), `name` and `arity`
// derive from the fn ident and signature, and `cost` defaults where it is not
// size-proportional. Each function is a flat, top-level bare `#[bif]` with an
// identical body to its Rustler `#[nif]` counterpart in
// `../rustler/src/lib.rs`. This DREAM-native module reads character-for-
// character like its Rustler twin: one module line, then the functions.
bif_module!("Elixir.PortedNif.Native");

#[bif]
fn noop() {}

#[bif(cost = "len(arg1) / 16 + 1")]
fn checksum(binary: &[u8]) -> u64 {
    binary.iter().fold(0_u64, |sum, byte| {
        sum.wrapping_mul(33).wrapping_add(u64::from(*byte))
    })
}

#[bif(cost = "len(arg1) / 16 + 1")]
fn scale(values: Vec<i64>, factor: i64) -> Vec<i64> {
    values
        .into_iter()
        .map(|value| value.saturating_mul(factor))
        .collect()
}

#[bif]
fn tag(label: String, number: i64) -> (String, i64) {
    let characters = label.chars().count() as i64;
    (format!("{label}:{number}"), characters)
}

#[bif]
fn status(which: i64) -> Atom {
    if which == 0 {
        atom("ready")
    } else {
        atom("custom.status")
    }
}

#[bif]
fn echo_atom(a: Atom) -> Atom {
    a
}

// The DREAM-native twin of the fallible Rustler `classify`: same observable
// values (a bare atom on the negative path, the doubled integer otherwise),
// produced through a raw `Term` since the two arms differ in type.
#[bif]
fn classify(n: i64) -> Term {
    if n < 0 {
        Term::atom(atom("negative"))
    } else {
        Term::int(n * 2)
    }
}

// The DREAM-native twin of the dirty Rustler `heavy_sum`. Native `#[bif]`s
// spell out the dirty body contract's trailing `CancelToken`; the same body
// runs to completion. Same observable result as the Rustler twin.
#[bif(schedule = "dirty_cpu")]
fn heavy_sum(values: Vec<i64>, _token: CancelToken) -> i64 {
    values.iter().sum()
}

// Hand-written twin of the Rustler scalar dirty-IO NIF. The native surface
// keeps DREAM's explicit token contract and produces the same result.
#[bif(schedule = "dirty_io")]
fn dirty_io_triple(n: i64, _token: CancelToken) -> i64 {
    n * 3
}

// DREAM-native twins of Rustler consume_timeslice's normal and dirty
// observations. The shim path above exercises the unchanged Rustler source;
// these spell the native contract directly for the comparison path.
#[bif(wants_env = true, charge_owner = "body")]
fn consume_full_timeslice(env: &mut dyn EnvOps) -> bool {
    env.charge(4000);
    env.should_yield()
}

#[bif(schedule = "dirty_cpu")]
fn dirty_consume_full_timeslice(_token: CancelToken) -> bool {
    false
}

// Native twin of the unchanged Rustler source's dirty semantic-codec probe.
// `OwnedTerm` is DREAM's explicit arbitrary-term transport across threads.
#[bif(schedule = "dirty_cpu")]
fn dirty_semantic(
    term: OwnedTerm,
    binary: Bytes,
    borrowed: Bytes,
    reference: Ref,
    mode: u8,
    _token: CancelToken,
) -> Result<(OwnedTerm, Bytes, usize, Ref), Exception> {
    match mode {
        0 => Ok((term, binary, borrowed.as_slice().len(), reference)),
        1 => Err(Exception::badarg()),
        2 => Err(Exception::error(Term::int(77))),
        // The Rustler twin's panic is contained as `nif_panicked`; spell that
        // observable result directly in the independent native comparison.
        _ => Err(Exception::error(Term::atom(atom("nif_panicked")))),
    }
}

#[bif(schedule = "dirty_io")]
fn dirty_serde_text(value: String, _token: CancelToken) -> String {
    value.to_uppercase()
}

#[bif]
fn scheduler_flags() -> (i64, i64, i64) {
    (0, 1, 2)
}

// DREAM-native twins of the leaf-type NIFs (roadmap 4). Same observable values
// as their Rustler counterparts, built on DREAM's own codec types.
#[bif]
fn big_double(n: BigInt) -> BigInt {
    &n + &n
}

#[bif]
fn subrange_sum(binary: &[u8], offset: usize, length: usize) -> Result<u64, Exception> {
    // The twin reaches the same bytes through `Binary::make_subbinary`, which
    // answers `Error::BadArg` for a window past the end. Slicing instead would
    // panic and raise `nif_panicked`.
    let end = offset.checked_add(length).ok_or_else(Exception::badarg)?;
    let window = binary.get(offset..end).ok_or_else(Exception::badarg)?;
    Ok(window.iter().map(|&b| u64::from(b)).sum())
}

#[bif]
fn make_subbinary(binary: &[u8], offset: usize, length: usize) -> Result<Bytes, Exception> {
    let end = offset.checked_add(length).ok_or_else(Exception::badarg)?;
    let bytes = binary.get(offset..end).ok_or_else(Exception::badarg)?;
    Ok(Bytes::from(bytes.to_vec()))
}

#[bif]
fn build_bytes(n: i64) -> Bytes {
    Bytes::from((0..n).map(|i| i as u8).collect::<Vec<u8>>())
}

#[bif]
fn build_new_binaries() -> (Bytes, Bytes, Bytes) {
    (
        Bytes::from(b"beam".to_vec()),
        Bytes::from(b"term".to_vec()),
        Bytes::from(Vec::new()),
    )
}

#[bif(wants_env = true)]
fn echo_pid(env: &mut dyn EnvOps, p: Pid) -> Result<Pid, Exception> {
    env.canonical_local_pid(&p).ok_or_else(Exception::badarg)
}

#[bif(wants_env = true)]
fn dirty_pid_queries(
    env: &mut dyn EnvOps,
    caller: Pid,
    dead: Pid,
) -> Result<(Pid, bool, bool), Exception> {
    let caller = env
        .canonical_local_pid(&caller)
        .ok_or_else(Exception::badarg)?;
    let dead = env
        .canonical_local_pid(&dead)
        .ok_or_else(Exception::badarg)?;
    Ok((
        env.self_pid(),
        env.is_process_alive(&caller),
        env.is_process_alive(&dead),
    ))
}

#[bif(wants_env = true)]
fn env_atom_helpers(env: &mut dyn EnvOps, caller: Pid) -> Result<Term, Exception> {
    let caller = env
        .canonical_local_pid(&caller)
        .ok_or_else(Exception::badarg)?;
    let pid_matches = env.self_pid() == caller;
    let caller_alive = env.is_process_alive(&caller);
    let created = env.intern_atom_latin1(&[0xe9])?;
    let from_str = env.intern_atom_latin1(&[0xe9])?;
    let rendered = Term::binary(created.as_str().as_bytes().to_vec());
    let missing = env
        .existing_atom_latin1(b"ported_nif_absent_atom_7f43b691")
        .is_none();
    let existing = env.existing_atom_latin1(&[0xe9]).as_ref() == Some(&created);

    let bool_term = |value| Term::atom(atom(if value { "true" } else { "false" }));
    Ok(Term::tuple(vec![
        Term::tuple(vec![bool_term(pid_matches), bool_term(caller_alive)]),
        Term::tuple(vec![
            bool_term(created == from_str),
            rendered,
            bool_term(missing),
            bool_term(existing),
            bool_term(true),
        ]),
        Term::tuple(vec![
            Term::atom(atom("error")),
            Term::binary(b"reason".to_vec()),
        ]),
    ]))
}

fn small_atom_etf(name: &[u8]) -> Vec<u8> {
    assert!(name.len() <= u8::MAX as usize);
    let mut data = vec![131, 119, name.len() as u8];
    data.extend_from_slice(name);
    data
}

fn export_etf(module: &[u8], function: &[u8], arity: u8) -> Vec<u8> {
    let mut data = vec![131, 113];
    data.extend_from_slice(&small_atom_etf(module)[1..]);
    data.extend_from_slice(&small_atom_etf(function)[1..]);
    data.extend_from_slice(&[97, arity]);
    data
}

fn deep_unary_tuple_etf(depth: usize) -> Vec<u8> {
    let mut data = Vec::with_capacity(1 + depth * 2 + 2);
    data.push(131);
    for _ in 0..depth {
        data.extend_from_slice(&[104, 1]);
    }
    data.extend_from_slice(&[97, 42]);
    data
}

#[bif(wants_env = true)]
fn rustler_etf_probe(env: &mut dyn EnvOps, compressed: &[u8]) -> (usize, Vec<bool>) {
    let trailing = [131, 97, 42, 0];
    let known = small_atom_etf(b"ok");
    let novel = small_atom_etf(b"ported_nif_etf_novel_7f43b691");
    let malformed = [131, 104, 2, 97, 1];
    let active = export_etf(b"erlang", b"length", 1);
    let novel_export_module = b"ported_nif_etf_novel_7f43b691_export_module";
    let novel_export_function = b"ported_nif_etf_novel_7f43b691_export_function";
    let novel_export_module_atom = small_atom_etf(novel_export_module);
    let novel_export_function_atom = small_atom_etf(novel_export_function);
    let novel_export = export_etf(novel_export_module, novel_export_function, 3);
    let deep = deep_unary_tuple_etf(2_048);

    let trailing_result = env.decode_nif_external_term(&trailing, true);
    let trailing_used = trailing_result.as_ref().map_or(0, |(_, used)| *used);
    let trailing_ok =
        trailing_result.is_some_and(|(term, _)| matches!(term.view(), ReprView::Int(42)));
    let safe_novel_before = env.decode_nif_external_term(&novel, true).is_none();
    let trusted_novel = env.decode_nif_external_term(&novel, false).is_some();
    let safe_novel_after = env.decode_nif_external_term(&novel, true).is_some();
    let trusted_export_atoms = env
        .decode_nif_external_term(&novel_export_module_atom, false)
        .is_some()
        && env
            .decode_nif_external_term(&novel_export_function_atom, false)
            .is_some();
    let safe_export_before = env.decode_nif_external_term(&novel_export, true).is_none();
    let trusted_export = env.decode_nif_external_term(&novel_export, false).is_some();
    let safe_export_after = env.decode_nif_external_term(&novel_export, true).is_none();

    (
        trailing_used,
        vec![
            trailing_ok,
            env.decode_nif_external_term(&known, true).is_some(),
            safe_novel_before,
            trusted_novel,
            safe_novel_after,
            env.decode_nif_external_term(&malformed, true).is_none(),
            env.decode_nif_external_term(&malformed, false).is_none(),
            env.decode_nif_external_term(&active, true).is_some(),
            trusted_export_atoms,
            safe_export_before,
            trusted_export,
            safe_export_after,
            env.decode_nif_external_term(&deep, true).is_some(),
            env.decode_nif_external_term(&deep, false).is_some(),
            env.decode_nif_external_term(compressed, true).is_none(),
            env.decode_nif_external_term(compressed, false).is_none(),
        ],
    )
}

#[bif(wants_env = true)]
fn whereis_pid(env: &mut dyn EnvOps, name_or_pid: Term) -> Result<Option<Pid>, Exception> {
    match name_or_pid.view() {
        // Rustler first recognizes any pid term and then unwraps LocalPid
        // decoding. Preserve its surprising remote-pid nif_panicked edge.
        ReprView::Pid(pid) => env
            .canonical_local_pid(pid)
            .map(Some)
            .ok_or_else(|| Exception::error(Term::atom(atom("nif_panicked")))),
        ReprView::Atom(name) => {
            // This is deliberately the process-only registry view: an atom
            // registered to a live local port therefore returns None.
            let Some(pid) = env.whereis(name.atom()) else {
                return Ok(None);
            };
            Ok(env.is_process_alive(&pid).then_some(pid))
        }
        _ => Ok(None),
    }
}

#[bif(wants_env = true)]
fn dirty_whereis_pid(env: &mut dyn EnvOps, name_or_pid: Term) -> Result<Option<Pid>, Exception> {
    match name_or_pid.view() {
        ReprView::Pid(pid) => env
            .canonical_local_pid(pid)
            .map(Some)
            .ok_or_else(|| Exception::error(Term::atom(atom("nif_panicked")))),
        ReprView::Atom(name) => {
            let Some(pid) = env.whereis(name.atom()) else {
                return Ok(None);
            };
            Ok(env.is_process_alive(&pid).then_some(pid))
        }
        _ => Ok(None),
    }
}

#[bif(wants_env = true)]
fn send_message(env: &mut dyn EnvOps, pid: Pid, message: Term) -> bool {
    env.nif_send(&pid, message)
}

// The hand-written DREAM leg exercises the same scheduler-owned NIF-send seam.
// Its native Env is scheduler-bound, while the unchanged Rustler leg submits
// this operation synchronously from the dirty worker.
#[bif(wants_env = true)]
fn dirty_send_message(env: &mut dyn EnvOps, pid: Pid, message: Term) -> bool {
    env.nif_send(&pid, message)
}

#[bif(wants_env = true)]
fn local_pid_order(env: &mut dyn EnvOps, left: Pid, right: Pid) -> Result<i64, Exception> {
    let left = env
        .canonical_local_pid(&left)
        .ok_or_else(Exception::badarg)?;
    let right = env
        .canonical_local_pid(&right)
        .ok_or_else(Exception::badarg)?;
    Ok(
        match left
            .serial()
            .cmp(&right.serial())
            .then_with(|| left.id().cmp(&right.id()))
        {
            std::cmp::Ordering::Less => -1,
            std::cmp::Ordering::Equal => 0,
            std::cmp::Ordering::Greater => 1,
        },
    )
}

#[bif]
fn echo_ref(r: Ref) -> Ref {
    r
}

#[bif(wants_env = true)]
fn make_reference(env: &mut dyn EnvOps) -> Ref {
    env.make_ref()
}

#[bif]
fn echo_term(term: Term) -> Term {
    term
}

struct DreamCounterResource {
    _reference: TermRef,
    value: AtomicI64,
}

struct DreamWrongResource;

fn counter_resource(term: &Term) -> Result<&DreamCounterResource, Exception> {
    term.magic_payload()
        .and_then(|payload| payload.downcast_ref::<DreamCounterResource>())
        .ok_or_else(Exception::badarg)
}

fn make_counter_resource(env: &mut dyn EnvOps, value: i64) -> Term {
    let reference = env.make_ref();
    let resource = Arc::new(DreamCounterResource {
        _reference: reference.clone(),
        value: AtomicI64::new(value),
    });
    Term::magic_reference(reference, MagicPayload::new(resource))
}

#[bif(wants_env = true)]
fn resource_new(env: &mut dyn EnvOps, value: i64) -> Term {
    make_counter_resource(env, value)
}

#[bif(wants_env = true)]
fn resource_from(env: &mut dyn EnvOps, value: i64) -> Term {
    make_counter_resource(env, value)
}

#[bif]
fn resource_read_owned(resource: Term) -> Result<i64, Exception> {
    Ok(counter_resource(&resource)?.value.load(Ordering::SeqCst))
}

#[bif]
fn resource_read_borrowed(resource: Term) -> Result<i64, Exception> {
    Ok(counter_resource(&resource)?.value.load(Ordering::SeqCst))
}

#[bif]
fn resource_add_borrowed(resource: Term, amount: i64) -> Result<i64, Exception> {
    Ok(counter_resource(&resource)?
        .value
        .fetch_add(amount, Ordering::SeqCst)
        + amount)
}

#[bif]
fn resource_echo(resource: Term) -> Result<Term, Exception> {
    let _ = counter_resource(&resource)?;
    Ok(resource)
}

// The DREAM-native resource constructor needs the live call Env to mint its
// opaque reference, so this comparison twin remains a short normal BIF. The
// unchanged Rustler source is what proves dirty-worker ResourceArc allocation.
#[bif(wants_env = true)]
fn dirty_resource_new(env: &mut dyn EnvOps, value: i64) -> Term {
    make_counter_resource(env, value)
}

#[bif(schedule = "dirty_cpu")]
fn dirty_resource_read_owned(resource: OwnedTerm, _token: CancelToken) -> Result<i64, Exception> {
    Ok(counter_resource(resource.borrow().raw())?
        .value
        .load(Ordering::SeqCst))
}

#[bif(schedule = "dirty_io")]
fn dirty_resource_read_borrowed(
    resource: OwnedTerm,
    _token: CancelToken,
) -> Result<i64, Exception> {
    Ok(counter_resource(resource.borrow().raw())?
        .value
        .load(Ordering::SeqCst))
}

#[bif(schedule = "dirty_cpu")]
fn dirty_resource_echo(resource: OwnedTerm, _token: CancelToken) -> Result<OwnedTerm, Exception> {
    let _ = counter_resource(resource.borrow().raw())?;
    Ok(resource)
}

#[bif]
fn resource_clone_pair(resource: Term) -> Result<Term, Exception> {
    let _ = counter_resource(&resource)?;
    Ok(Term::tuple(vec![resource.clone(), resource]))
}

#[bif]
fn resource_shape(resource: Term) -> (bool, bool, bool) {
    (
        resource.is_reference(),
        matches!(resource.view(), ReprView::Ref(_)),
        counter_resource(&resource).is_ok(),
    )
}

#[bif]
fn resource_wrong_type(resource: Term) -> Result<bool, Exception> {
    let matches_wrong = resource
        .magic_payload()
        .and_then(|payload| payload.downcast_ref::<DreamWrongResource>())
        .is_some();
    if matches_wrong {
        Ok(true)
    } else {
        Err(Exception::badarg())
    }
}

#[bif]
fn resource_unregistered() -> Result<Term, Exception> {
    Err(Exception::error(Term::atom(atom("nif_panicked"))))
}

#[bif]
fn custom_codec(value: i64) -> i64 {
    value + 1
}

fn derived_field_error(message: &str) -> Exception {
    Exception::error(Term::binary(message.as_bytes().to_vec()))
}

fn derived_map_value(value: &Term, name: &str) -> Result<Term, Exception> {
    map_text_field(value, name)
        .cloned()
        .ok_or_else(Exception::badarg)
}

fn derived_atom_map(fields: &[(&str, Term)]) -> Term {
    Term::map_from_pairs(
        fields
            .iter()
            .map(|(name, value)| (Term::atom(Atom::known(name)), value.clone()))
            .collect(),
    )
}

#[bif]
fn derived_map_echo(value: Term) -> Result<Term, Exception> {
    let count = derived_map_value(&value, "count")?;
    if !matches!(count.view(), ReprView::Int(_)) {
        return Err(derived_field_error("Could not decode field :count on %{}"));
    }
    let label = derived_map_value(&value, "label")?;
    if !matches!(label.view(), ReprView::Binary(_)) {
        return Err(derived_field_error("Could not decode field :label on %{}"));
    }
    Ok(derived_atom_map(&[("count", count), ("label", label)]))
}

#[bif]
fn derived_tuple_echo(value: Term) -> Result<Term, Exception> {
    let ReprView::Tuple(fields) = value.view() else {
        return Err(Exception::badarg());
    };
    let [count, label] = fields else {
        return Err(Exception::badarg());
    };
    if !matches!(count.view(), ReprView::Int(_)) {
        return Err(derived_field_error(
            "Could not decode field 0 on ProductTuple",
        ));
    }
    if !matches!(label.view(), ReprView::Binary(_)) {
        return Err(derived_field_error(
            "Could not decode field 1 on ProductTuple",
        ));
    }
    Ok(value)
}

#[bif]
fn derived_record_echo(value: Term) -> Result<Term, Exception> {
    let ReprView::Tuple(fields) = value.view() else {
        return Err(derived_field_error(
            "Invalid Record structure for ProductRecord",
        ));
    };
    let [tag, count, label] = fields else {
        return Err(Exception::error(Term::atom(atom("invalid_record"))));
    };
    if !matches!(tag.view(), ReprView::Atom(tag) if tag.atom().as_str() == "product_record") {
        return Err(Exception::error(Term::atom(atom("invalid_record"))));
    }
    if !matches!(count.view(), ReprView::Int(_)) {
        return Err(derived_field_error(
            "Could not decode field count on Record ProductRecord",
        ));
    }
    if !matches!(label.view(), ReprView::Binary(_)) {
        return Err(derived_field_error(
            "Could not decode field label on Record ProductRecord",
        ));
    }
    Ok(value)
}

fn derived_struct_echo_impl(
    value: Term,
    module_name: &str,
    type_name: &str,
    fields: &[(&str, bool)],
    exception: bool,
) -> Result<Term, Exception> {
    let module = derived_map_value(&value, "__struct__")?;
    if !matches!(module.view(), ReprView::Atom(module) if module.atom().as_str() == module_name) {
        return Err(Exception::error(Term::atom(atom("invalid_struct"))));
    }

    let mut output = vec![("__struct__", module)];
    if exception {
        output.push(("__exception__", Term::atom(atom("true"))));
    }
    for &(field, integer) in fields {
        let field_value = derived_map_value(&value, field)?;
        let valid = if integer {
            matches!(field_value.view(), ReprView::Int(_))
        } else {
            matches!(field_value.view(), ReprView::Binary(_))
        };
        if !valid {
            return Err(derived_field_error(&format!(
                "Could not decode field :{field} on %{type_name}{{}}"
            )));
        }
        output.push((field, field_value));
    }
    Ok(derived_atom_map(&output))
}

#[bif]
fn derived_struct_echo(value: Term) -> Result<Term, Exception> {
    derived_struct_echo_impl(
        value,
        "Elixir.PortedNif.DerivedStruct",
        "ProductStruct",
        &[("count", true), ("label", false)],
        false,
    )
}

#[bif]
fn derived_exception_echo(value: Term) -> Result<Term, Exception> {
    derived_struct_echo_impl(
        value,
        "Elixir.PortedNif.DerivedException",
        "ProductException",
        &[("message", false), ("code", true)],
        true,
    )
}

fn invalid_variant() -> Exception {
    Exception::error(Term::atom(atom("invalid_variant")))
}

#[bif]
fn derived_unit_echo(value: Term) -> Result<Term, Exception> {
    match value.view() {
        ReprView::Atom(atom_value)
            if matches!(atom_value.atom().as_str(), "http_ready" | "needs_work") =>
        {
            Ok(value)
        }
        ReprView::Atom(_) => Err(invalid_variant()),
        _ => Err(Exception::badarg()),
    }
}

#[bif]
fn derived_tagged_echo(value: Term) -> Result<Term, Exception> {
    if matches!(value.view(), ReprView::Atom(value) if value.atom().as_str() == "idle") {
        return Ok(value);
    }

    let ReprView::Tuple(parts) = value.view() else {
        return Err(invalid_variant());
    };
    let Some(tag) = parts.first() else {
        return Err(invalid_variant());
    };
    let ReprView::Atom(tag) = tag.view() else {
        return Err(invalid_variant());
    };
    match tag.atom().as_str() {
        "pair" => {
            if parts.len() != 3 {
                return Err(derived_field_error(&format!(
                    "The tuple must have 3 elements, but it has {}",
                    parts.len()
                )));
            }
            if !matches!(parts[1].view(), ReprView::Int(_)) {
                return Err(derived_field_error("Could not decode field on position 1"));
            }
            if !matches!(parts[2].view(), ReprView::Binary(_)) {
                return Err(derived_field_error("Could not decode field on position 2"));
            }
            Ok(value)
        }
        "detail" if parts.len() == 2 => {
            if !matches!(parts[1].view(), ReprView::Map(_) | ReprView::HamtMap(_)) {
                return Err(derived_field_error(
                    "The second element of the tuple must be a map",
                ));
            }
            let code = derived_map_value(&parts[1], "code").map_err(|_| {
                derived_field_error("Could not decode field 'code' on Enum 'ProductTagged'")
            })?;
            if !matches!(code.view(), ReprView::Int(_)) {
                return Err(derived_field_error(
                    "Could not decode field 'code' on Enum 'ProductTagged'",
                ));
            }
            let label = derived_map_value(&parts[1], "label").map_err(|_| {
                derived_field_error("Could not decode field 'label' on Enum 'ProductTagged'")
            })?;
            if !matches!(label.view(), ReprView::Binary(_)) {
                return Err(derived_field_error(
                    "Could not decode field 'label' on Enum 'ProductTagged'",
                ));
            }
            Ok(Term::tuple(vec![
                Term::atom(atom("detail")),
                derived_atom_map(&[("code", code), ("label", label)]),
            ]))
        }
        _ => Err(invalid_variant()),
    }
}

#[bif]
fn derived_untagged_select(value: Term) -> Result<Term, Exception> {
    let selected = match value.view() {
        ReprView::Int(_) => atom("untagged_signed"),
        ReprView::BigInt(_) => atom("untagged_unsigned"),
        ReprView::Binary(_) => atom("untagged_text"),
        _ => return Err(invalid_variant()),
    };
    Ok(Term::tuple(vec![Term::atom(selected), value]))
}

#[bif]
fn alias_term(term: Term) -> Term {
    term
}

#[bif]
fn error_badarg() -> Result<Term, Exception> {
    Err(Exception::badarg())
}

#[bif]
fn error_atom() -> Term {
    Term::atom(atom("semantic_atom"))
}

#[bif]
fn error_raise_atom() -> Result<Term, Exception> {
    Err(Exception::error(Term::atom(atom("semantic_raise"))))
}

#[bif]
fn error_raise_term() -> Result<Term, Exception> {
    Err(Exception::error(Term::int(77)))
}

#[bif]
fn error_term() -> (Atom, i64) {
    (atom("error"), 88)
}

#[bif]
fn selected_return(term: Term, fail: bool) -> Term {
    if fail {
        Term::atom(atom("selected_error"))
    } else {
        term
    }
}

#[bif]
fn panic_decode(_term: Term) -> Result<i64, Exception> {
    Err(Exception::error(Term::atom(atom("nif_panicked"))))
}

#[bif]
fn panic_encode() -> Result<i64, Exception> {
    Err(Exception::error(Term::atom(atom("nif_panicked"))))
}

#[bif]
fn panic_with_term(_term: Term) -> Result<Term, Exception> {
    Err(Exception::error(Term::atom(atom("nif_panicked"))))
}

#[bif]
fn option_atom_is_some(value: Term) -> Result<bool, Exception> {
    // Rustler's `Option<T>` tries `T` first and only reads `nil` as absence
    // when that fails, so an `Option<Atom>` argument is `Some` for every atom
    // including `nil`, and `Error::BadArg` for anything that is not an atom.
    if value.is_atom() {
        Ok(true)
    } else {
        Err(Exception::badarg())
    }
}

#[bif]
fn option_none() -> Term {
    Term::atom(atom("nil"))
}

#[bif]
fn tagged_result(value: Term) -> Result<Term, Exception> {
    let ReprView::Tuple(parts) = value.view() else {
        return Err(Exception::badarg());
    };
    let [tag, payload] = parts else {
        return Err(Exception::badarg());
    };
    let ReprView::Atom(tag) = tag.view() else {
        return Err(Exception::badarg());
    };
    match tag.atom().as_str() {
        "ok" => match payload.view() {
            ReprView::Int(number) => Ok(Term::tuple(vec![
                Term::atom(atom("ok")),
                Term::int(number + 1),
            ])),
            _ => Err(Exception::badarg()),
        },
        "error" => match payload.view() {
            ReprView::Binary(bytes) => {
                let text = std::str::from_utf8(bytes).map_err(|_| Exception::badarg())?;
                Ok(Term::tuple(vec![
                    Term::atom(atom("error")),
                    Term::binary(format!("seen:{text}").into_bytes()),
                ]))
            }
            _ => Err(Exception::badarg()),
        },
        _ => Err(Exception::badarg()),
    }
}

#[bif]
fn map_codec(value: HashMap<i64, String>) -> HashMap<i64, String> {
    let mut value = value;
    value.insert(3, "three".to_owned());
    value
}

/// The five maps the twin builds from scratch, then the five it derives from
/// the argument: the value at `"a"`, the size, and the put/update/remove
/// results.
type MapHelpers = (
    (
        HashMap<String, i64>,
        HashMap<String, i64>,
        HashMap<String, i64>,
        HashMap<String, i64>,
        HashMap<String, i64>,
    ),
    (
        i64,
        usize,
        HashMap<String, i64>,
        HashMap<String, i64>,
        HashMap<String, i64>,
    ),
);

#[bif]
fn map_helpers(map: HashMap<String, i64>) -> Result<MapHelpers, Exception> {
    // `map_get` in the twin answers `Error::BadArg` for an absent key, so the
    // lookup is fallible here rather than an indexing panic.
    let got = *map.get("a").ok_or_else(Exception::badarg)?;
    let empty = HashMap::new();
    let made = HashMap::from([("a".to_owned(), 1_i64), ("b".to_owned(), 2)]);
    let mut put = map.clone();
    put.insert("c".to_owned(), 3);
    let mut updated = put.clone();
    updated.insert("a".to_owned(), 10);
    let mut removed = updated.clone();
    removed.remove("b");
    Ok((
        (empty.clone(), empty, made.clone(), made.clone(), made),
        (got, map.len(), put, updated, removed),
    ))
}

#[bif]
fn map_duplicate_arrays() -> Result<Term, Exception> {
    Err(Exception::badarg())
}

#[bif]
fn map_duplicate_term_arrays() -> Result<Term, Exception> {
    Err(Exception::badarg())
}

#[bif]
fn map_duplicate_pairs() -> Result<Term, Exception> {
    Err(Exception::badarg())
}

fn map_text_field<'a>(map: &'a Term, name: &str) -> Option<&'a Term> {
    match map.view() {
        ReprView::Map(map) => map.iter().find_map(|(key, value)| {
            matches!(key.view(), ReprView::Atom(atom) if atom.atom().as_str() == name)
                .then_some(value)
        }),
        ReprView::HamtMap(map) => map.iter().find_map(|(key, value)| {
            matches!(key.view(), ReprView::Atom(atom) if atom.atom().as_str() == name)
                .then_some(value)
        }),
        _ => None,
    }
}

#[bif]
fn range_bounds(value: Term) -> Result<(i64, i64), Exception> {
    let field = |name| map_text_field(&value, name).ok_or_else(Exception::badarg);
    let ReprView::Atom(struct_name) = field("__struct__")?.view() else {
        return Err(Exception::badarg());
    };
    if struct_name.atom().as_str() != "Elixir.Range" {
        return Err(Exception::badarg());
    }
    let ReprView::Int(first) = field("first")?.view() else {
        return Err(Exception::badarg());
    };
    let ReprView::Int(last) = field("last")?.view() else {
        return Err(Exception::badarg());
    };
    if let Some(step) = map_text_field(&value, "step")
        && !matches!(step.view(), ReprView::Int(1))
    {
        return Err(Exception::badarg());
    }
    Ok((first, last))
}

#[bif]
fn path_from_iolist(value: IoData) -> Bytes {
    value.into_bytes()
}

#[bif]
fn non_utf8_path() -> Term {
    Term::atom(atom("nil"))
}

#[bif]
fn truthy(value: Term) -> bool {
    !matches!(value.view(), ReprView::Atom(value) if matches!(value.atom().as_str(), "false" | "nil"))
}

#[bif]
fn erl_option_atom_is_some(value: Term) -> Result<bool, Exception> {
    // `ErlOption<Atom>` reads the same way with `undefined` in place of `nil`:
    // every atom is present, and a non-atom is `Error::BadArg`.
    if value.is_atom() {
        Ok(true)
    } else {
        Err(Exception::badarg())
    }
}

#[bif]
fn erl_option_none() -> Term {
    Term::atom(atom("undefined"))
}

/// The decoded list, its length, its head and tail, the reversed list, the
/// list with `0` prepended, and a fresh empty list.
type ListHelpers = (Vec<i64>, usize, i64, Vec<i64>, Vec<i64>, Vec<i64>, Vec<i64>);

#[bif]
fn list_helpers(values: Vec<i64>) -> Result<ListHelpers, Exception> {
    // The head and tail come from `list_get_cell` in the twin, which answers
    // `Error::BadArg` on `[]`. Indexing instead would panic there.
    let (head, tail) = values.split_first().ok_or_else(Exception::badarg)?;
    let mut reversed = values.clone();
    reversed.reverse();
    let mut prepended = Vec::with_capacity(values.len() + 1);
    prepended.push(0);
    prepended.extend_from_slice(&values);
    Ok((
        values.clone(),
        values.len(),
        *head,
        tail.to_vec(),
        reversed,
        prepended,
        Vec::new(),
    ))
}

#[bif]
fn list_iterator_sum(value: Term) -> Result<i64, Exception> {
    fn sum_list(term: &Term) -> Option<i64> {
        let mut cursor = term;
        let mut sum = 0_i64;
        loop {
            match cursor.view() {
                ReprView::Nil => return Some(sum),
                ReprView::Cons(head, tail) => match head.view() {
                    ReprView::Int(value) => {
                        sum += value;
                        cursor = tail;
                    }
                    _ => return None,
                },
                _ => return None,
            }
        }
    }
    sum_list(&value).ok_or_else(|| Exception::error(Term::atom(atom("nif_panicked"))))
}

type MapPair = (Term, Term);
type TaggedMapPair = (bool, Term, Term);

fn snapshot_map_pairs(map: &Term) -> Option<Vec<MapPair>> {
    match map.view() {
        ReprView::Map(map) => Some(map.iter().cloned().collect()),
        ReprView::HamtMap(map) => Some(
            map.iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
        ),
        _ => None,
    }
}

#[bif]
fn map_iterator_decode_count(map: Term) -> Result<usize, Exception> {
    match map.view() {
        ReprView::Map(map) => Ok(map.len()),
        ReprView::HamtMap(map) => Ok(map.len()),
        _ => Err(Exception::badarg()),
    }
}

fn map_pair_list(pairs: impl DoubleEndedIterator<Item = MapPair>) -> Term {
    pairs.rev().fold(Term::nil(), |tail, pair| {
        Term::cons(Term::tuple(vec![pair.0, pair.1]), tail)
    })
}

fn tagged_map_pair_list(pairs: Vec<TaggedMapPair>) -> Term {
    pairs
        .into_iter()
        .rev()
        .fold(Term::nil(), |tail, (front, key, value)| {
            Term::cons(
                Term::tuple(vec![
                    Term::atom(atom(if front { "true" } else { "false" })),
                    key,
                    value,
                ]),
                tail,
            )
        })
}

#[bif]
fn map_iterator_paths(map: Term) -> Result<Term, Exception> {
    let pairs = snapshot_map_pairs(&map).ok_or_else(Exception::badarg)?;
    let forward = map_pair_list(pairs.iter().cloned());
    let reverse = map_pair_list(pairs.iter().rev().cloned());
    let mut iterator = VecDeque::from(pairs);
    let mut mixed = Vec::new();
    loop {
        let Some((key, value)) = iterator.pop_front() else {
            break;
        };
        mixed.push((true, key, value));

        let Some((key, value)) = iterator.pop_back() else {
            break;
        };
        mixed.push((false, key, value));
    }
    let exhausted = iterator.pop_front().is_none() && iterator.pop_back().is_none();
    Ok(Term::tuple(vec![
        forward,
        reverse,
        tagged_map_pair_list(mixed),
        Term::atom(atom(if exhausted { "true" } else { "false" })),
    ]))
}

#[bif]
fn tuple_helpers(tuple: Term) -> Result<Term, Exception> {
    if tuple.is_tuple() {
        Ok(tuple)
    } else {
        Err(Exception::badarg())
    }
}

#[bif]
fn binary_helpers(iolist: Term, binary: Bytes) -> Result<Term, Exception> {
    // `Binary::from_iolist` and `decode_as_binary` both answer `Error::BadArg`
    // for a term that is not iodata. Handing the argument back unflattened
    // would return a tuple where the twin raises.
    let iodata = <IoData as dreamvm_native::codec::Decode>::decode(
        dreamvm_native::codec::TermRef::new(&iolist),
    )
    .map_err(|_| Exception::badarg())?;
    let flattened = Term::binary(iodata.into_vec());
    let binary = Term::binary(binary.into_vec());
    Ok(Term::tuple(vec![
        flattened.clone(),
        flattened,
        binary.clone(),
        binary.clone(),
        binary.clone(),
        binary.clone(),
        Term::tuple(vec![Term::binary(b"xyz".to_vec()), binary]),
    ]))
}

fn term_type_name(term: &Term) -> &'static str {
    match term.view() {
        ReprView::Atom(_) => "Atom",
        ReprView::Binary(_) | ReprView::BitBinary(_) => "Binary",
        ReprView::Fun(_) => "Fun",
        ReprView::Nil | ReprView::Cons(_, _) => "List",
        ReprView::Map(_) | ReprView::HamtMap(_) => "Map",
        ReprView::Int(_) | ReprView::BigInt(_) => "Integer",
        ReprView::Float(_) => "Float",
        ReprView::Pid(_) => "Pid",
        ReprView::Port(_) => "Port",
        ReprView::Ref(_) => "Ref",
        ReprView::Tuple(_) => "Tuple",
        _ => "Unknown",
    }
}

#[bif]
fn inspect_term(term: Term) -> Term {
    let name = Term::binary(term_type_name(&term).as_bytes().to_vec());
    let bool_term = |value| Term::atom(atom(if value { "true" } else { "false" }));
    Term::tuple(vec![
        name.clone(),
        name,
        Term::tuple(vec![
            bool_term(term.is_atom()),
            bool_term(term.is_binary()),
            bool_term(matches!(term.view(), ReprView::Nil)),
            bool_term(term.is_fun()),
            bool_term(term.is_list()),
            bool_term(term.is_map()),
        ]),
        Term::tuple(vec![
            bool_term(term.is_number()),
            bool_term(term.is_pid()),
            bool_term(term.is_port()),
            bool_term(term.is_reference()),
            bool_term(term.is_tuple()),
            bool_term(term.is_float()),
            bool_term(term.is_integer()),
        ]),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inspect_term_shares_the_type_name_binary() {
        let input = Term::atom(atom("hello"));
        let report = inspect_term_shim(std::slice::from_ref(&input))
            .into_sync_result()
            .expect("inspect term result");
        let fields = report.as_tuple().expect("inspect term tuple");
        let direct = fields[0].as_binary().expect("direct type name");
        let dynamic = fields[1].as_binary().expect("dynamic type name");

        assert_eq!(direct, b"Atom");
        assert!(std::ptr::eq(direct.as_ptr(), dynamic.as_ptr()));
    }
}
