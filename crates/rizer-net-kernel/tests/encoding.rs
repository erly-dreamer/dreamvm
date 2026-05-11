//! Unit tests for `net_kernel` BIF RPC envelope encoding.
//!
//! Verifies that each encoder produces the correct `(module, function, args)`
//! `RpcEnvelope`. All three BIFs are no-arg; the args list must be `Term::Nil`.
//!
//! Per ADR 0017's test-allocation discipline, these tests are pure-function
//! sans-io; no `Adapter`, no `NetKernelLive`. Lifecycle and real-OTP
//! integration tests live in `rizer-net-kernel-live`.

use rizer_etf::Term;
use rizer_net_kernel::{
    RpcEnvelope, encode_get_net_ticktime_call, encode_get_state_call, encode_nodename_call,
};

// ---------------------------------------------------------------------------
// nodename
// ---------------------------------------------------------------------------

#[test]
fn nodename_module_and_function() {
    let env = encode_nodename_call();
    assert_eq!(env.module.as_str(), "net_kernel");
    assert_eq!(env.function.as_str(), "nodename");
}

#[test]
fn nodename_args_is_nil() {
    let env = encode_nodename_call();
    assert_eq!(env.args, Term::Nil, "nodename/0 takes no args");
}

#[test]
fn nodename_label() {
    let env = encode_nodename_call();
    assert_eq!(env.label, "net_kernel:nodename");
}

// ---------------------------------------------------------------------------
// get_state
// ---------------------------------------------------------------------------

#[test]
fn get_state_module_and_function() {
    let env = encode_get_state_call();
    assert_eq!(env.module.as_str(), "net_kernel");
    assert_eq!(env.function.as_str(), "get_state");
}

#[test]
fn get_state_args_is_nil() {
    let env = encode_get_state_call();
    assert_eq!(env.args, Term::Nil, "get_state/0 takes no args");
}

#[test]
fn get_state_label() {
    let env = encode_get_state_call();
    assert_eq!(env.label, "net_kernel:get_state");
}

// ---------------------------------------------------------------------------
// get_net_ticktime
// ---------------------------------------------------------------------------

#[test]
fn get_net_ticktime_module_and_function() {
    let env = encode_get_net_ticktime_call();
    assert_eq!(env.module.as_str(), "net_kernel");
    assert_eq!(env.function.as_str(), "get_net_ticktime");
}

#[test]
fn get_net_ticktime_args_is_nil() {
    let env = encode_get_net_ticktime_call();
    assert_eq!(env.args, Term::Nil, "get_net_ticktime/0 takes no args");
}

#[test]
fn get_net_ticktime_label() {
    let env = encode_get_net_ticktime_call();
    assert_eq!(env.label, "net_kernel:get_net_ticktime");
}

// ---------------------------------------------------------------------------
// Distinct encoders: module/function combinations differ
// ---------------------------------------------------------------------------

#[test]
fn three_encoders_produce_distinct_function_names() {
    let e1 = encode_nodename_call();
    let e2 = encode_get_state_call();
    let e3 = encode_get_net_ticktime_call();
    assert_eq!(e1.module.as_str(), "net_kernel");
    assert_eq!(e2.module.as_str(), "net_kernel");
    assert_eq!(e3.module.as_str(), "net_kernel");
    assert_ne!(e1.function.as_str(), e2.function.as_str());
    assert_ne!(e1.function.as_str(), e3.function.as_str());
    assert_ne!(e2.function.as_str(), e3.function.as_str());
}

// ---------------------------------------------------------------------------
// RpcEnvelope is Clone
// ---------------------------------------------------------------------------

#[test]
fn nodename_envelope_is_clone() {
    let env: RpcEnvelope = encode_nodename_call();
    let _clone = env.clone();
}

#[test]
fn get_state_envelope_is_clone() {
    let env: RpcEnvelope = encode_get_state_call();
    let _clone = env.clone();
}

#[test]
fn get_net_ticktime_envelope_is_clone() {
    let env: RpcEnvelope = encode_get_net_ticktime_call();
    let _clone = env.clone();
}
