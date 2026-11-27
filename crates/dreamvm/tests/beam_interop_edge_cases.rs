//! Edge-case regression tests for BEAM/Rust interop through the public
//! `dreamvm` facade:
//! - Opaque store-backed BEAM map containing large binaries and an anonymous
//!   fun surviving round-trip inside a typed `TypedGenServer` reply alongside a
//!   `Resource<T>`,
//! - Rejecting overlong (> 255-byte) dynamic module names with
//!   `EvalError::InvalidModuleName`, and
//! - `dreamvm::register_service!` constructor decode failures and panics
//!   returning typed error tuples while leaving the requested name unregistered.

#![cfg(all(feature = "actors", feature = "beam-core"))]
#![forbid(unsafe_code)]

use std::time::Duration;

use dreamvm::prelude::*;
use dreamvm::process::EvalError;
use dreamvm::resources::{Resource, resource};

const TIMEOUT: Duration = Duration::from_secs(5);

#[resource(name = "beam_interop_edge_session")]
struct Session(usize);

#[derive(Clone, Decode, Encode, Request)]
#[term(tuple)]
#[reply(RetainedReply)]
struct RetainPayload {
    payload: OwnedTerm,
}

#[derive(Decode, Encode)]
#[term(tuple)]
struct RetainedReply {
    session: Resource<Session>,
    payload: OwnedTerm,
}

struct RetainingService;

impl TypedGenServer for RetainingService {
    type Calls = RetainPayload;
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<RetainPayload> for RetainingService {
    fn handle_call(
        &mut self,
        request: RetainPayload,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<RetainedReply, Self> {
        TypedCallReply::Reply(RetainedReply {
            session: Resource::new(Session(7)),
            payload: request.payload,
        })
    }
}

#[derive(Decode)]
#[term(tuple)]
struct CounterInit {
    _initial: i64,
}

fn counter_factory(_init: &CounterInit) -> ServiceSpec {
    ServiceSpec::typed(|| RetainingService)
}

dreamvm::register_service!("edge_case_counter_factory", counter_factory);

fn panicking_constructor(_: &Atom) -> ServiceSpec {
    panic!("constructor_refused")
}

dreamvm::register_service!("edge_case_counter_panics", panicking_constructor);

#[test]
fn opaque_map_and_fun_survive_typed_service_round_trip() {
    let otp = dreamvm_test::toolchain::OtpInstallation::discover().expect("pinned OTP");
    let beam = dreamvm_test_support::fixtures::fixture_bytes("opaque_fun_probe").to_vec();
    let vm = Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(beam),
    )
    .expect("VM boots");
    let node = vm.node();

    let retained = node
        .spawn_service_blocking(ServiceSpec::typed(|| RetainingService))
        .expect("spawn RetainingService");

    let payload: OwnedTerm = node
        .eval_blocking("opaque_fun_probe", "opaque", &[] as &[OwnedTerm], TIMEOUT)
        .expect("opaque_fun_probe:opaque/0");
    let RetainedReply { session, payload } = retained
        .call_blocking(RetainPayload { payload }, TIMEOUT)
        .expect("retain payload");

    let session_id = session.with_value(|s| s.0).expect("read resource");
    assert_eq!(session_id, 7);

    let map_size: usize = node
        .eval_blocking("maps", "size", std::slice::from_ref(&payload), TIMEOUT)
        .expect("maps:size/1");
    assert_eq!(map_size, 41);

    let predicate: OwnedTerm = node
        .eval_blocking(
            "maps",
            "get",
            &[
                OwnedTerm::encode(&atom("predicate")).expect("encode key"),
                payload.clone(),
            ],
            TIMEOUT,
        )
        .expect("maps:get/2");
    drop(payload);
    drop(session);

    let predicate_result: OwnedTerm = node
        .eval_blocking(
            "erlang",
            "apply",
            &[
                predicate,
                OwnedTerm::encode(&vec![atom("retained_fun")]).expect("encode args"),
            ],
            TIMEOUT,
        )
        .expect("erlang:apply/2");
    assert_eq!(
        predicate_result.as_portable_atom(),
        Some(&atom("true")),
        "retained anonymous fun must still evaluate cleanly after map and resource drop"
    );

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn overlong_module_name_returns_invalid_module_name() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let overlong = "m".repeat(300);
    let bad_name: Result<(), EvalError> =
        vm.node()
            .eval_blocking(&overlong, "run", &[] as &[i64], TIMEOUT);
    assert!(
        matches!(bad_name, Err(EvalError::InvalidModuleName { .. })),
        "expected EvalError::InvalidModuleName for 300-char module name, got {bad_name:?}"
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn registered_service_constructor_decode_error_and_panic_leave_name_free() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let node = vm.node();

    let decode_err: (Atom, Atom) = node
        .eval_blocking(
            "dreamvm_native",
            "spawn_link",
            &[
                atom("edge_case_counter_factory"),
                atom("bad_init"),
                atom("rejected_edge_counter"),
            ],
            TIMEOUT,
        )
        .expect("spawn_link bad_init");
    assert_eq!(decode_err, (atom("error"), atom("badarg")));

    let panic_err: (Atom, (Atom, Bytes)) = node
        .eval_blocking(
            "dreamvm_native",
            "spawn_link",
            &[
                atom("edge_case_counter_panics"),
                atom("init"),
                atom("rejected_edge_counter"),
            ],
            TIMEOUT,
        )
        .expect("spawn_link panicking constructor");
    assert_eq!(panic_err.0, atom("error"));
    assert_eq!((panic_err.1).0, atom("rust_panic"));
    assert_eq!(&(panic_err.1).1[..], b"constructor_refused");

    let owner: Atom = node
        .eval_blocking(
            "erlang",
            "whereis",
            &[atom("rejected_edge_counter")],
            TIMEOUT,
        )
        .expect("erlang:whereis/1");
    assert_eq!(owner, atom("undefined"));

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
