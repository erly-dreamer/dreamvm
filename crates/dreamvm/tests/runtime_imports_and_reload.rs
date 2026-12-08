//! `#[beam_module]` declarations with restricted visibility run through every
//! generated route from the scope their visibility grants, and a declaration
//! that only collides with a `#[cfg]`-disabled sibling compiles and runs while
//! that sibling stays off.

#![cfg(feature = "fiber")]

use std::sync::mpsc;
use std::time::Duration;

use dreamvm::codec::OwnedTerm;
use dreamvm::imports::beam_module;
use dreamvm::prelude::*;

const TIMEOUT: Duration = Duration::from_secs(5);

/// A minimal payload type for `ref`-binding import declarations.
#[derive(Encode, Decode)]
#[allow(dead_code)]
pub struct Boom;

// Enclosing bindings named like generated macro idents stay legal beside
// composite-pattern declarations.
#[beam_module("erlang")]
mod restricted {
    #[import]
    pub(super) fn node() -> Atom;

    #[import]
    pub(super) fn is_process_alive(pid: Pid) -> bool;
}

// The disabled `put_prepare` declaration collides with the prepare helper the
// enabled `put` generates; with `put_prepare` cfg-off the module compiles, and
// the enabled declaration stays callable.
// An enclosing binding named like a generated macro ident stays legal
// alongside a declaration whose ordinary parameter name is preserved.
#[allow(non_upper_case_globals)]
const __arg_0: i64 = 0;

#[beam_module("erlang")]
mod ordinary_names {
    #[import]
    pub(super) fn abs(x: i64) -> i64;
}

// Parameter-name hygiene: `ref`/`ref mut` bindings and wrapper-colliding
// names fall back to synthetic idents, kept `mut` is stripped, and a
// caller-scope `const __arg_0` coexists with composite patterns. The module
// denies unused mut so a kept `mut` would fail the build.
#[allow(dead_code)]
#[deny(unused_mut)]
#[beam_module("erlang")]
mod hygiene {
    #[import]
    pub(super) fn borrowed(ref a: Boom) -> Boom;

    #[import]
    pub(super) fn ref_mut(ref mut x: i64) -> i64;

    #[import]
    pub(super) fn mutable(mut x: i64) -> i64;

    #[import]
    pub(super) fn length(raw: Vec<i64>) -> i64;

    #[import]
    pub(super) fn clashing(host: i64, __arg_0: i64) -> i64;

    #[import]
    pub(super) fn locals(__pack: i64, __retire_panic: i64) -> i64;

    #[import]
    pub(super) fn pair((a, b): (i64, i64)) -> i64;
}

// Kept parameter names may collide with declared imports (`id`, `node`),
// use raw identifiers (`r#type`), occupy the synthetic namespace
// (`__arg_0`), match a registration static (`F_1_IMPORT`), and composite
// patterns skip occupied synthetic spellings. Compile-only: the wire
// targets are not real erlang exports.
#[allow(dead_code)]
#[deny(unused_mut)]
#[beam_module("erlang")]
mod occupied_names {
    #[import]
    pub(super) fn check(r#type: Atom) -> bool;

    #[import]
    pub(super) fn id(id: i64) -> i64;

    #[import]
    pub(super) fn node() -> Atom;

    #[import]
    pub(super) fn disconnect(node: Atom) -> bool;

    #[import]
    pub(super) fn __arg_0(x: i64) -> i64;

    #[import]
    pub(super) fn pair((a, b): (i64, i64), (c, d): (i64, i64)) -> i64;

    #[import]
    pub(super) fn f(F_1_IMPORT: String) -> i64;
}

#[beam_module("erlang")]
mod cfg_switched {
    #[import]
    #[cfg(any())]
    pub(super) fn put_prepare(key: Atom, value: i64) -> OwnedTerm;

    #[import]
    pub(super) fn put(key: Atom, value: i64) -> OwnedTerm;
}

#[test]
fn restricted_routes_run_from_the_declaration_scope() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let node = vm.node().clone();

    // Eval routes: the top-level wrapper and the eval submodule, reached from
    // the declaration's own scope through the rebased `pub(in super::super)`
    // visibility.
    let top: Atom = restricted::node_blocking(&node, TIMEOUT).expect("top-level eval route");
    let sub: Atom = restricted::eval::node_blocking(&node, TIMEOUT).expect("eval route");
    assert_eq!(top, sub);

    // Apply, async-eval, and fiber routes run under their own process homes.
    let (async_tx, async_rx) = mpsc::channel();
    let async_node = node.clone();
    let expected = top.clone();
    vm.node()
        .spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
            let via_async: Atom = restricted::eval::node(&async_node, TIMEOUT)
                .await
                .expect("async eval route");
            let pid = ctx.self_pid();
            let alive: bool = restricted::apply::is_process_alive(&mut ctx, pid)
                .await
                .expect("apply route as this process");
            let _ = async_tx.send((via_async == expected, alive));
            Ok(())
        }))
        .expect("async process starts");
    assert_eq!(
        async_rx.recv_timeout(TIMEOUT).expect("async routes report"),
        (true, true)
    );

    let (fiber_tx, fiber_rx) = mpsc::channel();
    let expected = top.clone();
    vm.node()
        .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
            let same_pid: Atom = restricted::fiber::node(fiber).expect("fiber same-PID route");
            let isolated: Atom =
                restricted::fiber::node_isolated(fiber, TIMEOUT).expect("fiber isolated route");
            let top_fiber: Atom =
                restricted::node_fiber(fiber, TIMEOUT).expect("top-level fiber route");
            let _ = fiber_tx.send((
                same_pid == expected,
                isolated == expected,
                top_fiber == expected,
            ));
            Ok(())
        }))
        .expect("fiber starts");
    assert_eq!(
        fiber_rx.recv_timeout(TIMEOUT).expect("fiber routes report"),
        (true, true, true)
    );
    let _ = vm.stop_blocking();
}

#[test]
fn a_cfg_disabled_duplicate_leaves_the_enabled_declaration_usable() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let node = vm.node().clone();
    let previous: OwnedTerm = cfg_switched::put_blocking(&node, atom("k"), 9, TIMEOUT)
        .expect("the enabled declaration runs through its blocking route");
    assert_eq!(previous.as_atom(), Some(atom("undefined")));
    let _ = vm.stop_blocking();
}

#[test]
fn an_ordinary_parameter_name_survives_a_generated_ident_binding() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let node = vm.node().clone();
    let magnitude: i64 = ordinary_names::abs_blocking(&node, -3, TIMEOUT).expect("eval route");
    assert_eq!(magnitude, 3);
    let _ = vm.stop_blocking();
}

#[test]
fn parameter_hygiene_routes_still_run() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let node = vm.node().clone();
    let length: i64 = hygiene::length_blocking(&node, vec![3, 4, 5], TIMEOUT).expect("kept route");
    assert_eq!(length, 3);
    let _ = vm.stop_blocking();
}
