//! Per-VM isolation contract for the lifecycle + trace registries
//! (task #39 -- Phase 1.5).
//!
//! Two `VmRegistries` instances installed alternately into the per-thread
//! `CURRENT_VM` slot must never see each other's state. This file is the
//! direct correctness probe the task brief calls for: it spins up two
//! independent registries, drives writes against each, and verifies the
//! cookie store, `is_alive` override, live-node atom, and trace registry
//! all isolate cleanly.
//!
//! # Why a standalone test binary
//!
//! `vm_registries::CURRENT_VM` is a thread-local. Running this in the
//! main test binary would interact with whatever other tests left
//! installed. A standalone binary is the same isolation pattern
//! `ref_node_atom.rs` already uses.

use std::sync::Arc;

use dreamvm_bif_erlang::{
    VmRegistries, clear_current_vm,
    lifecycle::{get_default_cookie, seed_default_cookie, seed_live_node, seed_node_alive},
    set_current_vm,
};
use dreamvm_trace::registry::{MatchSpecValue, MfaKey, SESSION_DEFAULT};

#[test]
fn an_unrepresentable_cookie_seed_leaves_the_original_value() {
    let vm = Arc::new(VmRegistries::new().expect("qualified test VM clock"));
    seed_default_cookie(&vm, "original_cookie").unwrap();
    assert_eq!(
        seed_default_cookie(&vm, &"x".repeat(256)),
        Err(dreamvm_bif_erlang::vm_registries::CookieProjectionError::InvalidCookie)
    );
    assert_eq!(
        dreamvm_bif_erlang::lifecycle::get_default_cookie_for(&vm)
            .unwrap()
            .as_deref(),
        Some("original_cookie")
    );
}

#[test]
fn cookie_store_isolates_per_vm() {
    let vm_a = Arc::new(VmRegistries::new().expect("qualified test VM clock"));
    let vm_b = Arc::new(VmRegistries::new().expect("qualified test VM clock"));

    seed_default_cookie(&vm_a, "alpha_cookie").unwrap();
    seed_default_cookie(&vm_b, "beta_cookie").unwrap();

    // Install VM A's Arc and read through the slot-scoped path.
    set_current_vm(Arc::clone(&vm_a));
    assert_eq!(
        get_default_cookie().unwrap().as_deref(),
        Some("alpha_cookie")
    );
    clear_current_vm();

    // Install VM B's Arc and read through the slot-scoped path.
    set_current_vm(Arc::clone(&vm_b));
    assert_eq!(
        get_default_cookie().unwrap().as_deref(),
        Some("beta_cookie")
    );
    clear_current_vm();

    // Direct read via the Arc also isolates.
    assert_eq!(
        vm_a.cookies
            .read()
            .unwrap()
            .default_cookie
            .as_ref()
            .and_then(dreamvm_term::OwnedTerm::as_portable_atom)
            .map(erly_symbols::Atom::as_str),
        Some("alpha_cookie"),
        "VM A's cookie store retains its own value after switching"
    );
    assert_eq!(
        vm_b.cookies
            .read()
            .unwrap()
            .default_cookie
            .as_ref()
            .and_then(dreamvm_term::OwnedTerm::as_portable_atom)
            .map(erly_symbols::Atom::as_str),
        Some("beta_cookie"),
        "VM B's cookie store retains its own value after switching"
    );
}

#[test]
fn per_node_cookie_bridge_publishes_only_selected_atom_values() {
    use dreamvm_term::{PersistentRoot, PortableImmediate};

    let vm = VmRegistries::new().expect("qualified test VM clock");
    let peer = erly_symbols::Atom::from_utf8(b"peer@localhost").unwrap();
    let cookie = erly_symbols::Atom::from_utf8(b"peer_cookie").unwrap();
    let key = || PersistentRoot::inline(PortableImmediate::atom(peer.clone()));
    let mut store = vm.cookies.write().unwrap();
    store.default_cookie = Some(dreamvm_term::OwnedTerm::portable_atom(
        erly_symbols::Atom::from_utf8(b"default_cookie").unwrap(),
    ));
    let selected = store
        .per_node
        .prepare_independent_put(
            key(),
            PersistentRoot::inline(PortableImmediate::atom(cookie.clone())),
        )
        .unwrap_or_else(|_| panic!("prepare exact atom override"));
    assert_eq!(
        store
            .cookie_for(peer.clone())
            .unwrap()
            .unwrap()
            .as_portable_atom()
            .unwrap()
            .as_str(),
        "default_cookie"
    );
    let (next, unused, unused_key) = selected.into_point_parts();
    let old = std::mem::replace(&mut store.per_node, next);
    assert_eq!(
        store
            .cookie_for(peer.clone())
            .unwrap()
            .unwrap()
            .as_portable_atom(),
        Some(&cookie)
    );
    drop(store);
    drop((old, unused, unused_key));

    let mut store = vm.cookies.write().unwrap();
    let invalid = store
        .per_node
        .prepare_independent_put(
            key(),
            PersistentRoot::inline(PortableImmediate::small(7).unwrap()),
        )
        .unwrap_or_else(|_| panic!("prepare invalid cookie projection control"));
    let (next, unused, unused_key) = invalid.into_point_parts();
    let old = std::mem::replace(&mut store.per_node, next);
    assert!(matches!(
        store.cookie_for(peer),
        Err(dreamvm_bif_erlang::vm_registries::CookieProjectionError::InvalidCookie)
    ));
    drop(store);
    drop((old, unused, unused_key));
}

#[test]
fn is_alive_override_isolates_per_vm() {
    let vm_a = Arc::new(VmRegistries::new().expect("qualified test VM clock"));
    let vm_b = Arc::new(VmRegistries::new().expect("qualified test VM clock"));

    seed_node_alive(&vm_a, true);
    seed_node_alive(&vm_b, false);

    assert!(
        vm_a.is_alive.load(std::sync::atomic::Ordering::Relaxed),
        "VM A is alive after seeding"
    );
    assert!(
        !vm_b.is_alive.load(std::sync::atomic::Ordering::Relaxed),
        "VM B is not alive -- the other VM's seed does not bleed across"
    );
}

#[test]
fn live_node_atom_isolates_per_vm() {
    let vm_a = Arc::new(VmRegistries::new().expect("qualified test VM clock"));
    let vm_b = Arc::new(VmRegistries::new().expect("qualified test VM clock"));

    seed_live_node(&vm_a, "alpha@host");
    seed_live_node(&vm_b, "beta@host");

    let a_node = vm_a
        .live_node
        .read()
        .unwrap()
        .clone()
        .expect("VM A live node seeded");
    let b_node = vm_b
        .live_node
        .read()
        .unwrap()
        .clone()
        .expect("VM B live node seeded");

    assert_eq!(a_node.as_str(), "alpha@host");
    assert_eq!(b_node.as_str(), "beta@host");
}

#[test]
fn trace_registry_isolates_per_vm() {
    let vm_a = Arc::new(VmRegistries::new().expect("qualified test VM clock"));
    let vm_b = Arc::new(VmRegistries::new().expect("qualified test VM clock"));

    // Write distinct patterns into each VM's trace registry.
    let key_a = MfaKey {
        module: "mod_a".to_string(),
        function: "f".to_string(),
        arity: 1,
    };
    let key_b = MfaKey {
        module: "mod_b".to_string(),
        function: "g".to_string(),
        arity: 2,
    };

    // Insert patterns via the default session in each VM's SessionMap.
    vm_a.trace
        .write()
        .unwrap()
        .get_or_default_mut(SESSION_DEFAULT)
        .patterns
        .insert(key_a.clone(), MatchSpecValue::Enable);
    vm_b.trace
        .write()
        .unwrap()
        .get_or_default_mut(SESSION_DEFAULT)
        .patterns
        .insert(key_b.clone(), MatchSpecValue::Enable);

    // VM A sees only A's pattern; VM B sees only B's pattern.
    let a_view = vm_a.trace.read().unwrap();
    let a_reg = a_view
        .get(SESSION_DEFAULT)
        .expect("VM A default session must exist");
    assert!(a_reg.patterns.contains_key(&key_a));
    assert!(
        !a_reg.patterns.contains_key(&key_b),
        "VM A must not see VM B's trace pattern"
    );
    drop(a_view);

    let b_view = vm_b.trace.read().unwrap();
    let b_reg = b_view
        .get(SESSION_DEFAULT)
        .expect("VM B default session must exist");
    assert!(b_reg.patterns.contains_key(&key_b));
    assert!(
        !b_reg.patterns.contains_key(&key_a),
        "VM B must not see VM A's trace pattern"
    );
}
