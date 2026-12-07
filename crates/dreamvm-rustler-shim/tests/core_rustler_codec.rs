//! Value-codec, term-helper, and call-scope laws of the Rustler `0.37.4` surface.
//!
//! Each test runs its body inside one real `run_core_nif` call over a
//! `BifCtx`, so every `Env` and `Term` is the one a generated `#[nif]` wrapper
//! sees. Upstream Rustler `0.37.4` source is the authority for each edge.

#![allow(clippy::missing_panics_doc)]

use std::collections::{HashMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use dreamvm_core_bif::RegionOwnerBifExt;
use dreamvm_core_heap::RegionOwner;
use dreamvm_core_word::RawWord;

use rustler::core_rustler::runtime::{
    CoreProcessHost, CoreResourceDomain, SimpleCoreProcessHost, run_core_nif,
};
use rustler::types::{Truthy, atom};
use rustler::{
    Atom, Binary, Decoder, Encoder, Env, ErlOption, Error, LocalPid, MapIterator, NewBinary,
    NifResult, OwnedBinary, Reference, Resource, ResourceArc, Term, TermType,
};

/// Run `body` inside one normal NIF call and return its value.
///
/// The NIF runner turns a body panic into `nif_panicked`; catching it here and
/// resuming after the call keeps assertion failures visible to the test.
fn in_nif<R>(
    domain: &Arc<CoreResourceDomain>,
    host: Option<&mut dyn CoreProcessHost>,
    body: impl for<'a> FnOnce(Env<'a>) -> R,
) -> R {
    let mut outcome = None;
    let mut owner = RegionOwner::with_capacity(1 << 16, 1 << 10);
    let (failed, _) = owner
        .with_bif_ctx(|ctx| {
            run_core_nif(ctx, domain, host, &[], |env, _| {
                outcome = Some(catch_unwind(AssertUnwindSafe(|| body(env))));
                Ok(().encode(env))
            })
            .is_err()
        })
        .expect("with_bif_ctx");
    match outcome.expect("the NIF body ran") {
        Ok(value) => {
            assert!(!failed, "the NIF call itself failed");
            value
        }
        Err(panic) => resume_unwind(panic),
    }
}

fn with_env<R>(body: impl for<'a> FnOnce(Env<'a>) -> R) -> R {
    in_nif(&CoreResourceDomain::with_bootstrap_atoms(), None, body)
}

fn ok<T>(result: NifResult<T>) -> T {
    match result {
        Ok(value) => value,
        Err(err) => panic!("expected a successful Rustler codec result, got {err:?}"),
    }
}

fn is_badarg<T>(result: NifResult<T>) -> bool {
    matches!(result, Err(Error::BadArg))
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> Option<&str> {
    payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
}

fn atom_term<'a>(env: Env<'a>, name: &str) -> Term<'a> {
    ok(Atom::from_str(env, name)).encode(env)
}

fn bytes_term<'a>(env: Env<'a>, bytes: &[u8]) -> Term<'a> {
    let owned: OwnedBinary = bytes.iter().copied().collect();
    owned.release(env).into()
}

/// `[1 | 2]`.
fn improper_list(env: Env<'_>) -> Term<'_> {
    2_i64.encode(env).list_prepend(1_i64)
}

/// Decode an ETF v131 term; the node atom is interned first so a safe decode admits it.
fn etf_term<'a>(env: Env<'a>, node: &str, tag: u8, tail: &[u8]) -> Term<'a> {
    let _ = ok(Atom::from_str(env, node));
    let len = u16::try_from(node.len()).unwrap().to_be_bytes();
    let mut etf = vec![131, tag, 118, len[0], len[1]];
    etf.extend_from_slice(node.as_bytes());
    etf.extend_from_slice(tail);
    let (term, used) = env.binary_to_term(&etf).expect("valid ETF");
    assert_eq!(used, etf.len());
    term
}

/// `NEW_PID_EXT` on `remote@invalid`.
fn remote_pid(env: Env<'_>) -> Term<'_> {
    etf_term(
        env,
        "remote@invalid",
        88,
        &[0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 1],
    )
}

/// `NEWER_REFERENCE_EXT` with three ID words; the length precedes the node.
fn remote_reference(env: Env<'_>) -> Term<'_> {
    let node = "dream@localhost";
    let _ = ok(Atom::from_str(env, node));
    let mut etf = vec![131, 90, 0, 3, 118, 0, u8::try_from(node.len()).unwrap()];
    etf.extend_from_slice(node.as_bytes());
    etf.extend_from_slice(&[0, 0, 0, 9, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, 3]);
    let (term, _) = env.binary_to_term(&etf).expect("valid ETF reference");
    term
}

/// `V4_PORT_EXT` on `remote@invalid`.
fn remote_port(env: Env<'_>) -> Term<'_> {
    etf_term(
        env,
        "remote@invalid",
        120,
        &[0, 0, 0, 0, 0, 0, 0, 5, 0, 0, 0, 1],
    )
}

fn decoded_pairs<'a>(iter: impl Iterator<Item = (Term<'a>, Term<'a>)>) -> Vec<(i64, i64)> {
    iter.map(|(key, value)| (ok(key.decode()), ok(value.decode())))
        .collect()
}

// ============================================================================
// Trait shape
// ============================================================================

#[test]
fn encoder_is_dyn_compatible_but_the_sized_box_impl_is_separate() {
    fn accepts_dyn(_value: &dyn Encoder) {}
    fn assert_encoder<T: Encoder>() {}

    assert_encoder::<Box<i64>>();
    let dynamic: Box<dyn Encoder> = Box::new(7_i64);
    accepts_dyn(dynamic.as_ref());
}

#[test]
fn upstream_trait_signatures_are_object_safe() {
    fn encode_dynamic<'a>(value: &dyn Encoder, env: Env<'a>) -> Term<'a> {
        value.encode(env)
    }

    with_env(|env| {
        assert_eq!(ok(encode_dynamic(&5_i64, env).decode::<i64>()), 5);
    });
}

#[test]
fn application_code_can_define_a_transparent_codec() {
    #[derive(Debug, PartialEq, Eq)]
    struct UserId(i64);

    impl Encoder for UserId {
        fn encode<'a>(&self, env: Env<'a>) -> Term<'a> {
            self.0.encode(env)
        }
    }

    impl<'a> Decoder<'a> for UserId {
        fn decode(term: Term<'a>) -> NifResult<Self> {
            Ok(Self(term.decode()?))
        }
    }

    with_env(|env| {
        let value = UserId(42);
        assert_eq!(ok(value.encode(env).decode::<UserId>()), value);
    });
}

#[test]
fn dynamic_encoder_and_sized_box_encode_through_the_call_env() {
    with_env(|env| {
        let dynamic: Box<dyn Encoder> = Box::new(41_i64);
        assert_eq!(ok(dynamic.as_ref().encode(env).decode::<i64>()), 41);

        let concrete = Box::new(42_i64);
        assert_eq!(ok(concrete.encode(env).decode::<i64>()), 42);
        assert_eq!(ok(concrete.encode(env).decode::<Box<i64>>()), concrete);
    });
}

// ============================================================================
// Scalars
// ============================================================================

#[test]
fn integer_codecs_reject_values_outside_the_upstream_wide_width() {
    with_env(|env| {
        let above_i64 = (i64::MAX as u64 + 1).encode(env);
        assert!(is_badarg(above_i64.decode::<i32>()));
        assert!(is_badarg(above_i64.decode::<i64>()));
        assert_eq!(ok(above_i64.decode::<u64>()), i64::MAX as u64 + 1);
        // `enif_get_int` / `enif_get_uint` reject out-of-range values.
        assert!(is_badarg((1_i64 << 40).encode(env).decode::<i32>()));
        assert!(is_badarg((-1_i64).encode(env).decode::<u8>()));
        assert!(is_badarg((-1_i64).encode(env).decode::<u64>()));

        assert_eq!(ok(u128::MAX.encode(env).decode::<u128>()), u128::MAX);
        assert_eq!(ok(i128::MIN.encode(env).decode::<i128>()), i128::MIN);
        assert_eq!(ok(i64::MIN.encode(env).decode::<i64>()), i64::MIN);
        assert_eq!(ok(u64::MAX.encode(env).decode::<u64>()), u64::MAX);
    });
}

/// Rustler `0.37.4` decodes `i8`/`i16` through `enif_get_int` and `u8`/`u16`
/// through `enif_get_uint`, then casts with `as` (`types/primitive.rs`,
/// `impl_number_transcoder!(i8, i32, ..)`), so an in-range wide value wraps.
#[test]
fn integer_codecs_keep_rustlers_wide_then_cast_edges() {
    with_env(|env| {
        assert_eq!(ok(256_i64.encode(env).decode::<i8>()), 0);
        assert_eq!(ok(256_i64.encode(env).decode::<u8>()), 0);
        assert_eq!(ok(200_i64.encode(env).decode::<i8>()), -56);
        assert_eq!(ok(70_000_i64.encode(env).decode::<i16>()), 4_464);
        assert_eq!(ok(70_000_i64.encode(env).decode::<u16>()), 4_464);
    });
}

#[test]
fn float_codecs_match_rustlers_integer_fallback_and_f32_finite_guard() {
    with_env(|env| {
        assert_eq!(ok(42_i64.encode(env).decode::<f64>()), 42.0);
        // The fallback decodes any `i64`, including one stored as a bignum.
        assert_eq!(ok(i64::MAX.encode(env).decode::<f64>()), i64::MAX as f64);
        assert!(is_badarg((i64::MAX as u64 + 1).encode(env).decode::<f64>()));
        assert_eq!(ok(1.5_f64.encode(env).decode::<f32>()), 1.5);
        assert!(is_badarg(f64::MAX.encode(env).decode::<f32>()));
        assert!(is_badarg(atom_term(env, "ok").decode::<f64>()));
    });
}

#[test]
fn bool_and_string_codecs_accept_only_their_rustler_shapes() {
    with_env(|env| {
        assert!(ok(true.encode(env).decode::<bool>()));
        assert!(!ok(false.encode(env).decode::<bool>()));
        assert!(is_badarg(atom_term(env, "truthy").decode::<bool>()));
        assert!(is_badarg(1_i64.encode(env).decode::<bool>()));

        let text = String::from("beam ↔ rust");
        assert_eq!(ok(text.encode(env).decode::<String>()), text);
        assert_eq!(ok(text.encode(env).decode::<&str>()), text);
        assert!(is_badarg(bytes_term(env, &[0xff]).decode::<String>()));
        assert!(is_badarg(bytes_term(env, &[0xff]).decode::<&str>()));
        assert!(is_badarg(atom_term(env, "text").decode::<String>()));
    });
}

#[test]
fn binary_views_read_heap_refc_and_builder_bytes_exactly() {
    with_env(|env| {
        let bytes: Vec<u8> = (0_u8..200).collect();
        for len in [0, 9, 64, 65, 200] {
            let mut builder = NewBinary::new(env, len);
            builder.copy_from_slice(&bytes[..len]);
            let term = Term::from(builder);
            assert_eq!(ok(Binary::from_term(term)).as_slice(), &bytes[..len]);
            assert_eq!(term, bytes_term(env, &bytes[..len]));
        }

        // A heap binary and a byte slice of it.
        let heap = ok(Binary::from_term(bytes_term(env, &bytes[..40])));
        assert_eq!(heap.as_slice(), &bytes[..40]);
        let sub = ok(heap.make_subbinary(3, 20));
        assert_eq!(sub.as_slice(), &bytes[3..23]);
        let reread = ok(Binary::from_term(sub.to_term(env)));
        assert_eq!(reread.as_slice(), &bytes[3..23]);
    });
}

#[test]
fn latin1_atom_constructors_agree_and_keep_rustlers_limits() {
    with_env(|env| {
        let name = "caf\u{e9}";
        assert_eq!(ok(Atom::try_from_bytes(env, b"caf\xe9")), None);

        let from_bytes = ok(Atom::from_bytes(env, b"caf\xe9"));
        assert_eq!(ok(Atom::from_str(env, name)), from_bytes);
        assert_eq!(
            ok(Atom::try_from_bytes(env, b"caf\xe9")),
            Some(from_bytes.clone())
        );
        let term = from_bytes.encode(env);
        assert_eq!(ok(term.atom_to_string()), name);
        assert_eq!(ok(Atom::from_term(term)), from_bytes);
        assert!(from_bytes == term);

        let longest = "\u{e9}".repeat(255);
        assert_eq!(
            ok(ok(Atom::from_str(env, &longest))
                .encode(env)
                .atom_to_string()),
            longest
        );
        assert!(is_badarg(Atom::from_str(env, &format!("{longest}a"))));
        assert!(is_badarg(Atom::from_bytes(env, &[0xe9; 256])));
        assert!(is_badarg(Atom::try_from_bytes(env, &[0xe9; 256])));
        assert!(is_badarg(Atom::from_str(env, "\u{15d}")));
        assert!(is_badarg(Atom::from_str(env, &"\u{e9}".repeat(1 << 20))));
        assert_eq!(
            ok(Atom::try_from_bytes(env, b"ok")),
            Some(ok(Atom::from_str(env, "ok")))
        );
        assert_eq!(
            ok(Atom::try_from_bytes(
                env,
                b"an_absent_ascii_atom_longer_than_inline"
            )),
            None
        );
    });
}

// ============================================================================
// Lists, tuples, and wrapper types
// ============================================================================

#[test]
fn list_and_tuple_codecs_round_trip_and_reject_wrong_shapes() {
    with_env(|env| {
        let values = vec![1_i64, 2, 3];
        assert_eq!(ok(values.encode(env).decode::<Vec<i64>>()), values);
        assert_eq!(
            ok((1_i64, true, "ok")
                .encode(env)
                .decode::<(i64, bool, &str)>()),
            (1_i64, true, "ok")
        );
        ok(().encode(env).decode::<()>());
        assert!(is_badarg((1_i64, 2_i64).encode(env).decode::<(i64,)>()));
        assert!(is_badarg(1_i64.encode(env).decode::<Vec<i64>>()));
        assert!(is_badarg(1_i64.encode(env).decode::<()>()));
    });
}

/// Rustler `0.37.4` decodes `Vec<T>` by collecting its `ListIterator`
/// (`types/list.rs`), whose `next` panics with "list iterator found improper
/// list"; the NIF boundary then raises `nif_panicked`, not `badarg`.
#[test]
fn improper_list_decode_keeps_rustlers_panic_boundary_contract() {
    with_env(|env| {
        let improper = improper_list(env);
        let panic = catch_unwind(AssertUnwindSafe(|| {
            let _ = improper.decode::<Vec<i64>>();
        }))
        .expect_err("an improper Rustler list must panic");
        assert_eq!(
            panic_message(panic.as_ref()),
            Some("list iterator found improper list")
        );
    });
}

#[test]
fn rustler_wrapper_codecs_round_trip() {
    let domain = CoreResourceDomain::with_bootstrap_atoms();
    let pid = domain.register_live_pid(RawWord::pid(7, 8));
    in_nif(&domain, None, |env| {
        let ready = ok(Atom::from_str(env, "ready"));
        assert_eq!(ok(ready.clone().encode(env).decode::<Atom>()), ready);

        let binary = ok(Binary::from_term("hello".encode(env)));
        assert_eq!(
            ok(binary.encode(env).decode::<Binary<'_>>()).as_slice(),
            b"hello"
        );

        assert_eq!(ok(pid.encode(env).decode::<LocalPid>()), pid);

        let reference = ok(Reference::try_from(remote_reference(env)));
        assert!(ok(reference.encode(env).decode::<Reference<'_>>()) == reference);
        assert!(is_badarg(Reference::try_from(1_i64.encode(env))));

        let made = env.make_ref();
        let copied = made;
        let in_env = copied.in_env(env);
        assert_eq!(Term::from(in_env), *made);
        assert!(made.is_ref());
        assert_ne!(Term::from(made), Term::from(env.make_ref()));
    });
}

// ============================================================================
// Process-bound environment operations
// ============================================================================

#[test]
fn whereis_pid_matches_rustlers_direct_and_registered_name_edges() {
    let domain = CoreResourceDomain::with_bootstrap_atoms();
    let live_raw = RawWord::pid(70, 0);
    let dead_raw = RawWord::pid(71, 0);
    let live = domain.register_live_pid(live_raw);
    domain.register_process_name("registered", live_raw);
    // A name the VM still resolves to a process that is no longer alive.
    domain.set_vm_process_hooks(
        None,
        Some(Arc::new(move |name: &str| {
            (name == "dead_registered").then_some(dead_raw)
        })),
    );
    let dead = LocalPid::from_raw_in_domain(dead_raw, domain.domain_id());
    let mut host = SimpleCoreProcessHost::new(Arc::clone(&domain), Some(RawWord::pid(1, 0)), 4_000);

    in_nif(&domain, Some(&mut host), |env| {
        // A local pid resolves to itself without a liveness check.
        assert_eq!(env.whereis_pid(live.clone()), Some(live.clone()));
        assert_eq!(env.whereis_pid(dead.clone()), Some(dead.clone()));

        assert_eq!(
            env.whereis_pid(ok(Atom::from_str(env, "registered"))),
            Some(live.clone())
        );
        assert_eq!(
            env.whereis_pid(ok(Atom::from_str(env, "dead_registered"))),
            None
        );
        assert_eq!(
            env.whereis_pid(ok(Atom::from_str(env, "unregistered"))),
            None
        );
        assert_eq!(env.whereis_pid(42_i64), None);
        assert_eq!(env.whereis_pid(bytes_term(env, b"")), None);
        let port = remote_port(env);
        assert!(port.is_port());
        assert_eq!(env.whereis_pid(port), None);

        // Rustler unwraps the `LocalPid` decode of any pid term.
        let remote = remote_pid(env);
        assert!(remote.is_pid());
        assert!(catch_unwind(AssertUnwindSafe(|| env.whereis_pid(remote))).is_err());
    });
}

#[test]
fn normal_env_send_reports_delivery_and_rejects_foreign_local_pids() {
    fn assert_send_error_traits<T: Clone + Copy + std::fmt::Debug>() {}
    assert_send_error_traits::<rustler::env::SendError>();

    let domain = CoreResourceDomain::with_bootstrap_atoms();
    let live_raw = RawWord::pid(70, 0);
    let live = domain.register_live_pid(live_raw);
    let dead = LocalPid::from_raw_in_domain(RawWord::pid(71, 0), domain.domain_id());
    let other_vm = CoreResourceDomain::with_bootstrap_atoms();
    let foreign = other_vm.register_live_pid(live_raw);
    let mut host = SimpleCoreProcessHost::new(Arc::clone(&domain), Some(RawWord::pid(1, 0)), 4_000);

    in_nif(&domain, Some(&mut host), |env| {
        assert!(
            env.send(&live, (ok(Atom::from_str(env, "hello")), 42_i64))
                .is_ok()
        );
        assert!(env.send(&dead, 42_i64).is_err());

        assert_ne!(foreign, live);
        assert!(!env.is_process_alive(foreign.clone()));
        assert!(env.send(&foreign, 42_i64).is_err());
        let panic = catch_unwind(AssertUnwindSafe(|| foreign.encode(env)));
        assert!(panic.is_err(), "foreign LocalPid encoding must fail loudly");
    });

    let delivered = host.take_delivered();
    assert_eq!(delivered.len(), 1, "only the live local send is delivered");
    assert_eq!(delivered[0].0, live_raw);
}

// ============================================================================
// Option, Result, Truthy, ErlOption
// ============================================================================

#[test]
fn option_result_truthy_and_erl_option_match_rustler_precedence() {
    with_env(|env| {
        let nil = atom::nil().encode(env);
        assert!(ok(nil.decode::<Option<i64>>()).is_none());
        assert_eq!(None::<i64>.encode(env), nil);
        let nil_as_atom =
            ok(nil.decode::<Option<Atom>>()).expect("Atom decodes before the nil arm");
        assert_eq!(nil_as_atom, atom::nil());
        assert!(is_badarg(atom_term(env, "other").decode::<Option<i64>>()));

        let ok_value: Result<i64, String> = Ok(7);
        let error: Result<i64, String> = Err("broken".to_owned());
        assert_eq!(
            ok(ok_value.encode(env).decode::<Result<i64, String>>()),
            ok_value
        );
        assert_eq!(ok(error.encode(env).decode::<Result<i64, String>>()), error);
        assert!(is_badarg(
            (atom_term(env, "other"), 1_i64)
                .encode(env)
                .decode::<Result<i64, i64>>()
        ));

        assert!(!ok(nil.decode::<Truthy>()).0);
        assert!(!ok(false.encode(env).decode::<Truthy>()).0);
        assert!(ok(0_i64.encode(env).decode::<Truthy>()).0);
        assert!(ok(Term::list_new_empty(env).decode::<Truthy>()).0);
        assert!(!ok(ok(nil.decode::<Truthy>()).encode(env).decode::<bool>()));

        let undefined = atom::undefined().encode(env);
        assert!(ok(undefined.decode::<ErlOption<i64>>()).is_none());
        assert_eq!(ErlOption::<i64>::none().encode(env), undefined);
        let undefined_as_atom = ok(undefined.decode::<ErlOption<Atom>>());
        assert_eq!(
            AsRef::<Option<Atom>>::as_ref(&undefined_as_atom)
                .as_ref()
                .expect("Atom decodes before the undefined arm"),
            &atom::undefined()
        );
        assert_eq!(ok(ErlOption::some(9_i64).encode(env).decode::<i64>()), 9);
        assert!(is_badarg(nil.decode::<ErlOption<i64>>()));
    });
}

// ============================================================================
// Maps
// ============================================================================

#[test]
fn map_codecs_and_helpers_preserve_values_and_reject_exact_duplicates() {
    with_env(|env| {
        let source = HashMap::from([(1_i64, "one".to_owned()), (2, "two".to_owned())]);
        let term = source.encode(env);
        assert_eq!(ok(term.decode::<HashMap<i64, String>>()), source);
        assert_eq!(ok(term.map_size()), 2);
        assert_eq!(ok(ok(term.map_get(1_i64)).decode::<String>()), "one");

        let changed = ok(term.map_put(3_i64, "three"));
        assert_eq!(ok(changed.map_size()), 3);
        let changed = ok(changed.map_update(2_i64, "TWO"));
        assert_eq!(ok(ok(changed.map_get(2_i64)).decode::<String>()), "TWO");
        assert!(is_badarg(changed.map_update(99_i64, "missing")));
        let changed = ok(changed.map_remove(1_i64));
        assert_eq!(ok(changed.map_size()), 2);
        assert!(is_badarg(changed.map_get(1_i64)));
        assert_eq!(ok(changed.map_remove(99_i64)), changed);
        // Lookup is exact: the float key `2.0` does not find the integer key `2`.
        assert!(is_badarg(changed.map_get(2.0_f64)));
        assert!(is_badarg(1_i64.encode(env).map_size()));

        assert_eq!(ok(Term::map_new(env).map_size()), 0);
        assert_eq!(ok(rustler::types::map::map_new(env).map_size()), 0);
        let arrays = ok(Term::map_from_arrays(env, &[1_i64, 2], &[10_i64, 20]));
        assert_eq!(ok(ok(arrays.map_get(2_i64)).decode::<i64>()), 20);
        let pairs = ok(Term::map_from_pairs(env, &[(1_i64, 10_i64), (2, 20)]));
        assert_eq!(pairs, arrays);

        let keys = [1_i64.encode(env), 2_i64.encode(env)];
        let values = [10_i64.encode(env), 20_i64.encode(env)];
        assert_eq!(ok(Term::map_from_term_arrays(env, &keys, &values)), arrays);
        assert_eq!(
            ok(rustler::types::map::map_from_arrays(env, &keys, &values)),
            arrays
        );

        assert!(is_badarg(Term::map_from_arrays(
            env,
            &[1_i64, 1],
            &[10_i64, 20]
        )));
        assert!(is_badarg(Term::map_from_pairs(
            env,
            &[(1_i64, 10_i64), (1, 20)]
        )));
        let duplicate_keys = [1_i64.encode(env), 1_i64.encode(env)];
        assert!(is_badarg(Term::map_from_term_arrays(
            env,
            &duplicate_keys,
            &values
        )));
        assert!(is_badarg(Term::map_from_arrays(
            env,
            &[1_i64],
            &[10_i64, 20]
        )));
        // `1` and `1.0` are distinct keys under exact equality.
        let mixed = ok(Term::map_from_pairs(
            env,
            &[(1_i64.encode(env), 1_i64), (1.0_f64.encode(env), 2)],
        ));
        assert_eq!(ok(mixed.map_size()), 2);
    });
}

#[test]
fn map_iterator_preserves_double_ended_cursor_laws_across_sizes() {
    with_env(|env| {
        assert!(MapIterator::new(1_i64.encode(env)).is_none());
        assert!(is_badarg(1_i64.encode(env).decode::<MapIterator<'_>>()));
        assert!(is_badarg(1_i64.encode(env).into_map_iterator()));

        for size in 0_i64..=5 {
            let entries = (0..size).map(|key| (key, key * 10)).collect::<Vec<_>>();
            let map = ok(Term::map_from_pairs(env, &entries));
            let forward = decoded_pairs(MapIterator::new(map).unwrap());
            let mut sorted = forward.clone();
            sorted.sort_unstable();
            assert_eq!(sorted, entries, "every entry appears once");
            let reverse = decoded_pairs(rustler::types::map::MapIterator::new(map).unwrap().rev());
            assert_eq!(reverse, forward.iter().rev().copied().collect::<Vec<_>>());

            // Every interleaving of `next` and `next_back` meets in the middle.
            let steps = usize::try_from(size).unwrap() + 2;
            for schedule in 0..(1_usize << steps) {
                let mut expected = VecDeque::from(forward.clone());
                let mut iterator = MapIterator::new(map).unwrap();
                for step in 0..steps {
                    let from_back = schedule & (1 << step) != 0;
                    let actual = if from_back {
                        iterator.next_back()
                    } else {
                        iterator.next()
                    }
                    .map(|(key, value)| (ok(key.decode::<i64>()), ok(value.decode::<i64>())));
                    let wanted = if from_back {
                        expected.pop_back()
                    } else {
                        expected.pop_front()
                    };
                    assert_eq!(actual, wanted, "size={size}, schedule={schedule:b}");
                }
                assert!(iterator.next().is_none());
                assert!(iterator.next_back().is_none());
            }
        }

        // Either side of the 32-key flat-map/HAMT boundary.
        for size in [32_i64, 33] {
            let entries = (0..size).map(|key| (key, key * 10)).collect::<Vec<_>>();
            let map = ok(Term::map_from_pairs(env, &entries));
            let expected_size = usize::try_from(size).unwrap();
            assert_eq!(MapIterator::new(map).unwrap().count(), expected_size);
            assert_eq!(MapIterator::new(map).unwrap().rev().count(), expected_size);
            let mut forward = decoded_pairs(ok(map.into_map_iterator()));
            forward.sort_unstable();
            assert_eq!(forward, entries);
        }
    });
}

// ============================================================================
// Ranges and paths
// ============================================================================

#[test]
fn range_and_path_codecs_keep_rustlers_asymmetric_edges() {
    with_env(|env| {
        let keys = [
            atom::__struct__().encode(env),
            atom::first().encode(env),
            atom::last().encode(env),
            atom::step().encode(env),
        ];
        let range_module = atom_term(env, "Elixir.Range");
        let ascending = [
            range_module,
            2_i64.encode(env),
            5_i64.encode(env),
            1_i64.encode(env),
        ];
        let range = ok(Term::map_from_term_arrays(env, &keys, &ascending));
        assert_eq!(ok(range.decode::<std::ops::RangeInclusive<i64>>()), 2..=5);

        // Only step `1` decodes; a descending range is rejected.
        let descending = [
            range_module,
            5_i64.encode(env),
            2_i64.encode(env),
            (-1_i64).encode(env),
        ];
        let descending = ok(Term::map_from_term_arrays(env, &keys, &descending));
        assert!(is_badarg(
            descending.decode::<std::ops::RangeInclusive<i64>>()
        ));
        // A pre-step range map without `step` still decodes.
        let legacy = ok(Term::map_from_term_arrays(env, &keys[..3], &ascending[..3]));
        assert_eq!(ok(legacy.decode::<std::ops::RangeInclusive<i64>>()), 2..=5);
        let not_a_range = ok(Term::map_from_term_arrays(
            env,
            &keys,
            &[
                atom_term(env, "Elixir.MapSet"),
                ascending[1],
                ascending[2],
                ascending[3],
            ],
        ));
        assert!(is_badarg(
            not_a_range.decode::<std::ops::RangeInclusive<i64>>()
        ));

        // `&Path` accepts iodata; `PathBuf` accepts only a binary.
        let binary_tail_iolist = "/file".encode(env).list_prepend("tmp");
        assert_eq!(
            ok(binary_tail_iolist.decode::<&Path>()).to_str(),
            Some("tmp/file")
        );
        assert!(is_badarg(binary_tail_iolist.decode::<PathBuf>()));
        assert_eq!(
            ok(PathBuf::from("tmp/file").encode(env).decode::<PathBuf>()),
            PathBuf::from("tmp/file")
        );

        #[cfg(unix)]
        {
            use std::ffi::OsString;
            use std::os::unix::ffi::OsStringExt;

            // A non-UTF-8 path encodes as `Option::<&str>::None`, i.e. `nil`.
            let non_utf8 = PathBuf::from(OsString::from_vec(vec![0xff]));
            assert_eq!(ok(non_utf8.encode(env).decode::<Atom>()), atom::nil());
        }
    });
}

// ============================================================================
// List, tuple, binary, and dynamic helpers
// ============================================================================

#[test]
fn list_tuple_binary_and_dynamic_helpers_stay_inside_the_call_env() {
    with_env(|env| {
        let list = vec![1_i64, 2, 3].encode(env);
        assert_eq!(ok(list.list_length()), 3);
        let (head, tail) = ok(list.list_get_cell());
        assert_eq!(ok(head.decode::<i64>()), 1);
        assert_eq!(ok(tail.decode::<Vec<i64>>()), vec![2, 3]);
        assert_eq!(
            ok(ok(list.list_reverse()).decode::<Vec<i64>>()),
            vec![3, 2, 1]
        );
        assert_eq!(
            ok(list.list_prepend(0_i64).decode::<Vec<i64>>()),
            vec![0, 1, 2, 3]
        );
        assert!(Term::list_new_empty(env).is_empty_list());
        assert!(is_badarg(Term::list_new_empty(env).list_get_cell()));
        assert_eq!(
            ok(list.into_list_iterator())
                .map(|term| ok(term.decode::<i64>()))
                .collect::<Vec<_>>(),
            vec![1, 2, 3]
        );

        let improper = improper_list(env);
        assert!(improper.is_list());
        assert!(is_badarg(improper.list_length()));
        assert!(is_badarg(improper.list_reverse()));
        let mut iterator = ok(improper.into_list_iterator());
        assert_eq!(ok(iterator.next().unwrap().decode::<i64>()), 1);
        let panic = catch_unwind(AssertUnwindSafe(|| iterator.next()))
            .expect_err("an improper ListIterator tail must panic");
        assert_eq!(
            panic_message(panic.as_ref()),
            Some("list iterator found improper list")
        );

        let tuple = (1_i64, "two").encode(env);
        let parts = ok(rustler::types::tuple::get_tuple(tuple));
        assert_eq!(ok(parts[0].decode::<i64>()), 1);
        assert_eq!(ok(parts[1].decode::<String>()), "two");
        assert_eq!(rustler::types::tuple::make_tuple(env, &parts), tuple);
        assert!(is_badarg(rustler::types::tuple::get_tuple(list)));

        // [<<"ab">>, 99 | <<"de">>]
        let iolist = "de".encode(env).list_prepend(99_i64).list_prepend("ab");
        let flattened = ok(Binary::from_iolist(iolist));
        assert_eq!(flattened.as_slice(), b"abcde");
        let flattened_term = "abcde".encode(env);
        assert_eq!(flattened.to_term(env), flattened_term);
        assert_eq!(Term::from(flattened), flattened_term);
        assert_eq!(ok(iolist.decode_as_binary()).as_slice(), b"abcde");
        assert_eq!(ok(iolist.decode_as_binary()).to_term(env), flattened_term);
        assert!(is_badarg(iolist.into_binary()));
        assert!(is_badarg(Binary::from_iolist(1_i64.encode(env))));

        let owned = flattened.to_owned().unwrap();
        assert!(owned == flattened);
        let released = owned.release(env);
        assert!(ok(released.to_term(env).into_binary()) == released);
        let collected: OwnedBinary = [1_u8, 2, 3].into_iter().collect();
        assert_eq!(collected.as_slice(), &[1, 2, 3]);

        assert_eq!(tuple.get_type(), TermType::Tuple);
        assert_eq!(rustler::dynamic::get_type(list), TermType::List);
        assert!(tuple.is_tuple());
        assert!(list.is_list());
        assert!(1_i64.encode(env).is_integer());
        assert!(1.0_f64.encode(env).is_float());
        assert!(flattened_term.is_binary());
        assert!(atom::ok().encode(env).is_atom());
    });
}

// ============================================================================
// Term identity, ordering, hashing, and call-scope branding
// ============================================================================

#[test]
fn term_encoder_rebrands_only_inside_the_same_call_scope() {
    with_env(|env| {
        let term = 42_i64.encode(env);
        assert_eq!(ok(term.encode(env).decode::<i64>()), 42);
        assert_eq!(ok(term.decode::<Term<'_>>()), term);
        assert_eq!(term.in_env(term.get_env()), term);
        let binary = ok(Binary::from_term("bytes".encode(env)));

        // A nested NIF call is a different call scope: handles cannot cross into it.
        with_env(|inner| {
            assert_ne!(env, inner);
            assert!(catch_unwind(AssertUnwindSafe(|| term.in_env(inner))).is_err());
            assert!(catch_unwind(AssertUnwindSafe(|| term.encode(inner))).is_err());
            assert!(catch_unwind(AssertUnwindSafe(|| binary.to_term(inner))).is_err());
        });
    });
}

#[test]
fn cloned_env_keeps_identity_and_a_fresh_call_does_not() {
    with_env(|env| {
        let copied = env;
        assert_eq!(env, copied);
        assert_eq!(42_i64.encode(env).get_env(), copied);
        with_env(|fresh| assert_ne!(env, fresh));
    });
}

#[test]
// `Term`'s hash and equality read immutable heap words through the call env.
#[allow(clippy::mutable_key_type)]
fn term_order_and_hash_keep_rusts_eq_contract_for_mixed_numbers() {
    with_env(|env| {
        let integer = 1_i64.encode(env);
        let float = 1.0_f64.encode(env);
        assert_ne!(integer, float);
        assert_ne!(integer.cmp(&float), std::cmp::Ordering::Equal);
        assert_eq!(integer.cmp(&1_i64.encode(env)), std::cmp::Ordering::Equal);

        let mut values = HashMap::new();
        values.insert(integer, "integer");
        values.insert(float, "float");
        values.insert(1_i64.encode(env), "integer again");
        assert_eq!(values.len(), 2);
        assert_eq!(values[&integer], "integer again");
    });
}

// ============================================================================
// Call-scoped resource borrows
// ============================================================================

struct Labelled {
    label: String,
    destroyed: Arc<AtomicUsize>,
}

impl Resource for Labelled {
    const IMPLEMENTS_DESTRUCTOR: bool = true;

    fn destructor(self, _env: Env<'_>) {
        self.destroyed.fetch_add(1, Ordering::SeqCst);
    }
}

/// More borrows than several pin pages hold, plus a partial page.
const MANY_BORROWS: usize = 16 * 4 + 3;

#[test]
fn resource_borrows_stay_stable_across_many_pins_in_one_call() {
    let domain = CoreResourceDomain::with_bootstrap_atoms();
    domain.register_resource_type::<Labelled>();
    let destroyed = Arc::new(AtomicUsize::new(0));

    in_nif(&domain, None, |env| {
        let terms = (0..MANY_BORROWS)
            .map(|index| {
                ResourceArc::new(Labelled {
                    label: format!("resource-{index}"),
                    destroyed: Arc::clone(&destroyed),
                })
                .encode(env)
            })
            .collect::<Vec<_>>();

        let first: &Labelled = ok(terms[0].decode());
        let first_address = std::ptr::from_ref(first);
        let borrowed = terms
            .iter()
            .map(|term| {
                term.try_get_resource::<Labelled>()
                    .expect("registered resource")
            })
            .collect::<Vec<_>>();

        assert_eq!(std::ptr::from_ref(first), first_address);
        assert_eq!(first.label, "resource-0");
        for (index, resource) in borrowed.iter().enumerate() {
            assert_eq!(resource.label, format!("resource-{index}"));
        }
        assert!(std::ptr::eq(borrowed[0], first));
    });
}

#[test]
fn panic_releases_every_call_scoped_resource_pin() {
    let domain = CoreResourceDomain::with_bootstrap_atoms();
    domain.register_resource_type::<Labelled>();
    let destroyed = Arc::new(AtomicUsize::new(0));
    let resource = ResourceArc::new_in_domain(
        &domain,
        Labelled {
            label: "pinned".to_owned(),
            destroyed: Arc::clone(&destroyed),
        },
    );
    let handle = resource.handle().expect("cold handle");

    let mut owner = RegionOwner::with_capacity(1 << 12, 1 << 8);
    let (panicked, _) = owner
        .with_bif_ctx(|ctx| {
            run_core_nif(ctx, &domain, None, &[], |env, _| {
                let term = resource.encode(env);
                for _ in 0..MANY_BORROWS {
                    let borrowed = term.try_get_resource::<Labelled>().expect("resource");
                    assert_eq!(borrowed.label, "pinned");
                }
                panic!("body panic");
            })
            .is_err()
        })
        .expect("with_bif_ctx");
    assert!(panicked, "a panicking body raises nif_panicked");
    drop(owner);

    // Retire the VM's handle and the last Rust handle: only a leaked pin keeps it alive.
    assert!(domain.table.retire_handle(handle));
    assert_eq!(domain.drain_callbacks().destructors_ran, 0);
    assert_eq!(
        destroyed.load(Ordering::SeqCst),
        0,
        "the Rust handle still keeps it"
    );
    drop(resource);
    assert_eq!(domain.drain_callbacks().destructors_ran, 1);
    assert_eq!(destroyed.load(Ordering::SeqCst), 1);
}

// ============================================================================
// Feature-gated codecs
// ============================================================================

#[cfg(feature = "big_integer")]
#[test]
fn feature_gated_bigint_codec_round_trips() {
    use rustler::types::BigInt;

    with_env(|env| {
        for big in [
            BigInt::from(u128::MAX),
            BigInt::from(i128::MIN),
            BigInt::from(u128::MAX) * BigInt::from(u128::MAX),
            -(BigInt::from(u128::MAX) * BigInt::from(u128::MAX)),
        ] {
            assert_eq!(ok(big.encode(env).decode::<BigInt>()), big);
        }
    });
}

/// Each registration opens a type of its own, as OTP's
/// `enif_open_resource_type(..., ERL_NIF_RT_CREATE)` does: once a reloaded
/// library registers the type again, a resource the earlier registration made is
/// not one of its resources, while one made after it is.
#[test]
fn a_registration_after_reload_does_not_own_the_earlier_types_resources() {
    let domain = CoreResourceDomain::with_bootstrap_atoms();
    domain.register_resource_type::<Labelled>();
    let destroyed = Arc::new(AtomicUsize::new(0));
    let earlier = ResourceArc::new_in_domain(
        &domain,
        Labelled {
            label: "earlier".to_owned(),
            destroyed: Arc::clone(&destroyed),
        },
    );

    domain.register_resource_type::<Labelled>();
    in_nif(&domain, None, |env| {
        let old = earlier.encode(env);
        assert!(old.is_ref(), "the old resource is still a reference");
        assert!(old.try_get_resource::<Labelled>().is_none());
        assert!(matches!(
            old.decode::<ResourceArc<Labelled>>(),
            Err(Error::BadArg)
        ));

        let fresh = ResourceArc::new(Labelled {
            label: "fresh".to_owned(),
            destroyed: Arc::clone(&destroyed),
        })
        .encode(env);
        assert_eq!(
            fresh
                .try_get_resource::<Labelled>()
                .map(|r| r.label.as_str()),
            Some("fresh")
        );
    });
}

// ============================================================================
// Derive macro binding hygiene & edge shapes
// ============================================================================

/// Core derives interpolate their runtime root only where they emit runtime
/// references: a field named like the old caller-token placeholder, and a
/// type a macro spells with an interior `rustler` segment, expand as written.
#[test]
fn core_derives_leave_caller_tokens_alone() {
    #[allow(non_snake_case)]
    mod fixtures {
        use rustler::core_rustler::{NifMap, NifTaggedEnum, NifUntaggedEnum};

        pub mod shapes {
            pub mod rustler {
                use rustler::core_rustler::NifMap;

                #[derive(Debug, PartialEq, Eq, NifMap)]
                pub struct Inner {
                    pub value: i64,
                }
            }
        }

        macro_rules! field_type {
            ($ty:ty) => {
                $ty
            };
        }

        #[derive(Debug, PartialEq, Eq, NifMap)]
        pub struct Sentinel {
            pub __dreamvm_caller_rustler: i64,
            pub nested: field_type!(shapes::rustler::Inner),
        }

        #[derive(Debug, PartialEq, Eq, NifTaggedEnum)]
        pub enum SentinelEnum {
            Named {
                __dreamvm_caller_rustler: i64,
                nested: field_type!(shapes::rustler::Inner),
            },
            Positional(field_type!(shapes::rustler::Inner)),
        }

        #[derive(Debug, PartialEq, Eq, NifUntaggedEnum)]
        pub enum SentinelUntagged {
            Nested(field_type!(shapes::rustler::Inner)),
            Plain(i64),
        }
    }
    use fixtures::shapes::rustler::Inner;

    with_env(|env| {
        let sentinel = fixtures::Sentinel {
            __dreamvm_caller_rustler: 5,
            nested: Inner { value: 6 },
        };
        let encoded = sentinel.encode(env);
        assert_eq!(
            ok(
                ok(encoded.map_get(ok(Atom::from_str(env, "__dreamvm_caller_rustler"))))
                    .decode::<i64>()
            ),
            5
        );
        assert_eq!(ok(encoded.decode::<fixtures::Sentinel>()), sentinel);

        let named = fixtures::SentinelEnum::Named {
            __dreamvm_caller_rustler: 7,
            nested: Inner { value: 8 },
        };
        assert_eq!(
            ok(named.encode(env).decode::<fixtures::SentinelEnum>()),
            named
        );
        let positional = fixtures::SentinelEnum::Positional(Inner { value: 9 });
        assert_eq!(
            ok(positional.encode(env).decode::<fixtures::SentinelEnum>()),
            positional
        );

        let untagged = fixtures::SentinelUntagged::Nested(Inner { value: 10 });
        assert_eq!(
            ok(untagged.encode(env).decode::<fixtures::SentinelUntagged>()),
            untagged
        );
    });
}

#[test]
fn derives_isolate_helper_modules_accessors_lifetimes_and_bindings() {
    #[allow(non_camel_case_types, non_snake_case, non_upper_case_globals)]
    mod fixtures {
        use rustler::{NifException, NifMap, NifRecord, NifStruct, NifTaggedEnum, NifUnitEnum};

        // Distinct declarations that normalize to the same snake_case name.
        #[derive(Debug, PartialEq, Eq, NifMap)]
        pub struct FooBar {
            pub fooBar: i64,
            pub foo_bar: i64,
        }

        #[derive(Debug, PartialEq, Eq, NifMap)]
        pub struct Foo_Bar {
            pub value: i64,
        }

        #[derive(Debug, PartialEq, Eq, NifMap)]
        pub struct EmptyUnitMap;

        #[derive(Debug, PartialEq, Eq, NifMap)]
        pub struct EmptyBracedMap {}

        // Fields whose spellings match the struct/exception metadata names.
        #[derive(Debug, PartialEq, Eq, NifStruct)]
        #[module = "Fixture.MetaFields"]
        pub struct MetaStruct {
            pub r#struct: i64,
            pub module: String,
            pub fooBar: i64,
            pub foo_bar: i64,
        }

        #[derive(Debug, PartialEq, Eq, NifException)]
        #[module = "Fixture.MetaException"]
        pub struct MetaException {
            pub r#struct: i64,
            pub module: String,
            pub exception: String,
        }

        // Source lifetimes matching the template default names.
        #[derive(Debug, PartialEq, Eq, NifMap)]
        pub struct CollidingDecodeLifetime<'__rustler_decode_lifetime> {
            pub text: &'__rustler_decode_lifetime str,
        }

        #[derive(Debug, PartialEq, Eq, NifMap)]
        pub struct CollidingEncodeLifetime<'__rustler_encode_lifetime> {
            pub text: &'__rustler_encode_lifetime str,
        }

        // Generic parameter matching the default helper module name (plain and raw)
        // and where-clause HRTB lifetimes matching the template default names.
        #[derive(Debug, PartialEq, Eq, NifMap)]
        pub struct GenericModuleCollision<__rustler_atoms> {
            pub value: __rustler_atoms,
        }

        #[derive(Debug, PartialEq, Eq, NifMap)]
        pub struct RawHelper<r#__rustler_atoms> {
            pub value: r#__rustler_atoms,
        }

        // Caller constants bearing the exact names the tagged-enum expansion
        // generates must never capture encoder match bindings (E0004) or
        // named decoder field bindings (E0005): the encoder shadows them with
        // same-named local `fn` items and the decoder inlines its field
        // expressions so it binds no locals.
        #[allow(non_upper_case_globals, dead_code)]
        pub const __dreamvm_rustler_field_0: i64 = 0;
        #[allow(non_upper_case_globals, dead_code)]
        pub const __dreamvm_rustler_field_1: i64 = 0;
        #[allow(non_upper_case_globals, dead_code)]
        pub const __dreamvm_rustler_inner_0: i64 = 0;
        #[allow(non_upper_case_globals, dead_code)]
        pub const __dreamvm_rustler_dec_field_0: i64 = 0;
        #[allow(non_upper_case_globals, dead_code)]
        pub const __dreamvm_rustler_dec_field_1: i64 = 0;

        // Const generics matching generated local names must also never
        // capture tagged-enum match bindings or encoder temporaries.
        #[derive(Debug, PartialEq, Eq, NifTaggedEnum)]
        pub enum ConstGenericAndOuterConst<
            const __rustler_map: usize,
            const __dreamvm_rustler_field_0: usize,
        > {
            Named { value: i64, extra: String },
            Positional(i64, String),
        }

        #[derive(Debug, PartialEq, Eq, NifTaggedEnum)]
        pub enum CallerConstNames {
            Carry { value: i64, extra: String },
            Wrapped(i64),
        }

        // A caller module named like the generated atom helper must stay
        // visible to the derive's impl headers and where clauses: generated
        // atom modules live inside each encode/decode method body, so a type
        // macro expanding to `__rustler_atoms::Data` resolves to this module
        // instead of the helper.
        mod __rustler_atoms {
            pub type Data = i64;
        }

        macro_rules! key_type {
            () => {
                __rustler_atoms::Data
            };
        }

        #[derive(Debug, PartialEq, Eq, NifMap)]
        pub struct Probe<T>
        where
            T: Copy + Into<key_type!()>,
        {
            pub field: T,
        }

        // Variant and field types spelled through a type macro must be
        // inferred from the variant/struct constructors: no generated encode
        // or decode body re-splices the field type where the helper module
        // shadows caller modules.
        macro_rules! payload_type {
            () => {
                __rustler_atoms::Data
            };
        }

        #[derive(Debug, PartialEq, Eq, NifTaggedEnum)]
        pub enum ProbeEnum {
            Value(payload_type!()),
            Named { x: payload_type!() },
        }

        #[derive(Debug, PartialEq, Eq, NifMap)]
        pub struct ProbePayloadMap {
            pub x: payload_type!(),
        }

        #[derive(Debug, PartialEq, Eq, NifStruct)]
        #[module = "Fixture.ProbePayload"]
        pub struct ProbePayloadStruct {
            pub x: payload_type!(),
        }

        #[derive(Debug, PartialEq, Eq, NifRecord)]
        #[tag = "probe_payload_record"]
        pub struct ProbePayloadRecord {
            pub x: payload_type!(),
        }

        #[derive(Debug, PartialEq, Eq, NifMap)]
        pub struct HrtbLifetimeCollision<T>
        where
            for<'__rustler_decode_lifetime> &'__rustler_decode_lifetime T: Send,
            for<'__rustler_encode_lifetime> &'__rustler_encode_lifetime T: Send,
        {
            pub value: T,
        }

        // Fallback variant using fieldless NifMap inside NifUntaggedEnum.
        #[derive(Debug, PartialEq, Eq, rustler::NifUntaggedEnum)]
        pub enum IntOrFallback {
            Int(i64),
            Fallback(EmptyUnitMap),
        }

        // Enum variants/fields sharing normalized names across shapes or shadowing `env`/`map`.
        #[derive(Debug, PartialEq, Eq, NifUnitEnum)]
        pub enum SeparateUnitA {
            Ready,
        }

        #[derive(Debug, PartialEq, Eq, NifUnitEnum)]
        pub enum Separate_Unit_A {
            Ready,
        }

        #[derive(Debug, PartialEq, Eq, NifTaggedEnum)]
        pub enum ShadowingNamedFields {
            Carry {
                env: i64,
                map: String,
                atom_env: bool,
                atom_carry: i64,
            },
            // Distinct variants may reuse the same normalized field key.
            Other {
                env: String,
            },
        }
    }

    with_env(|env| {
        let fb = fixtures::FooBar {
            fooBar: 10,
            foo_bar: 20,
        };
        let encoded_fb = fb.encode(env);
        assert_eq!(ok(encoded_fb.map_size()), 2);
        assert_eq!(
            ok(ok(encoded_fb.map_get(ok(Atom::from_str(env, "fooBar")))).decode::<i64>()),
            10
        );
        assert_eq!(
            ok(ok(encoded_fb.map_get(ok(Atom::from_str(env, "foo_bar")))).decode::<i64>()),
            20
        );
        assert_eq!(ok(encoded_fb.decode::<fixtures::FooBar>()), fb);

        let f_b = fixtures::Foo_Bar { value: 99 };
        assert_eq!(ok(f_b.encode(env).decode::<fixtures::Foo_Bar>()), f_b);

        // Fieldless NifMap encodes `%{}` and accepts any term on decode,
        // matching stock Rustler 0.37.4 (including NifUntaggedEnum fallbacks).
        let empty_unit = fixtures::EmptyUnitMap;
        assert_eq!(ok(empty_unit.encode(env).map_size()), 0);
        assert_eq!(
            ok(empty_unit.encode(env).decode::<fixtures::EmptyUnitMap>()),
            empty_unit
        );
        assert_eq!(
            ok(encoded_fb.decode::<fixtures::EmptyUnitMap>()),
            fixtures::EmptyUnitMap
        );
        assert_eq!(
            ok(42_i64.encode(env).decode::<fixtures::EmptyUnitMap>()),
            fixtures::EmptyUnitMap
        );
        assert_eq!(
            ok("anything".encode(env).decode::<fixtures::EmptyBracedMap>()),
            fixtures::EmptyBracedMap {}
        );
        assert_eq!(
            ok("other".encode(env).decode::<fixtures::IntOrFallback>()),
            fixtures::IntOrFallback::Fallback(fixtures::EmptyUnitMap)
        );

        let gmc = fixtures::GenericModuleCollision { value: 77_i64 };
        assert_eq!(
            ok(gmc
                .encode(env)
                .decode::<fixtures::GenericModuleCollision<i64>>()),
            gmc
        );
        let raw_helper = fixtures::RawHelper { value: 88_i64 };
        assert_eq!(
            ok(raw_helper.encode(env).decode::<fixtures::RawHelper<i64>>()),
            raw_helper
        );
        let const_named = fixtures::ConstGenericAndOuterConst::<3, 4>::Named {
            value: 123,
            extra: "hi".to_owned(),
        };
        assert_eq!(
            ok(const_named
                .encode(env)
                .decode::<fixtures::ConstGenericAndOuterConst<3, 4>>()),
            const_named
        );
        let const_pos =
            fixtures::ConstGenericAndOuterConst::<3, 4>::Positional(456, "ok".to_owned());
        assert_eq!(
            ok(const_pos
                .encode(env)
                .decode::<fixtures::ConstGenericAndOuterConst<3, 4>>()),
            const_pos
        );
        let caller_named = fixtures::CallerConstNames::Carry {
            value: 31,
            extra: "shadow".to_owned(),
        };
        assert_eq!(
            ok(caller_named
                .encode(env)
                .decode::<fixtures::CallerConstNames>()),
            caller_named
        );
        let caller_tuple = fixtures::CallerConstNames::Wrapped(-7);
        assert_eq!(
            ok(caller_tuple
                .encode(env)
                .decode::<fixtures::CallerConstNames>()),
            caller_tuple
        );
        let probe = fixtures::Probe { field: 5_i64 };
        assert_eq!(
            ok(probe.encode(env).decode::<fixtures::Probe<i64>>()),
            probe
        );
        let probe_value = fixtures::ProbeEnum::Value(7_i64);
        assert_eq!(
            ok(probe_value.encode(env).decode::<fixtures::ProbeEnum>()),
            probe_value
        );
        let probe_named = fixtures::ProbeEnum::Named { x: 8_i64 };
        assert_eq!(
            ok(probe_named.encode(env).decode::<fixtures::ProbeEnum>()),
            probe_named
        );
        let probe_map = fixtures::ProbePayloadMap { x: 9_i64 };
        assert_eq!(
            ok(probe_map.encode(env).decode::<fixtures::ProbePayloadMap>()),
            probe_map
        );
        let probe_struct = fixtures::ProbePayloadStruct { x: 10_i64 };
        assert_eq!(
            ok(probe_struct
                .encode(env)
                .decode::<fixtures::ProbePayloadStruct>()),
            probe_struct
        );
        let probe_record = fixtures::ProbePayloadRecord { x: 11_i64 };
        assert_eq!(
            ok(probe_record
                .encode(env)
                .decode::<fixtures::ProbePayloadRecord>()),
            probe_record
        );
        let hrtb = fixtures::HrtbLifetimeCollision {
            value: "bound".to_owned(),
        };
        assert_eq!(
            ok(hrtb
                .encode(env)
                .decode::<fixtures::HrtbLifetimeCollision<String>>()),
            hrtb
        );

        let ms = fixtures::MetaStruct {
            r#struct: 1,
            module: "mod_val".to_owned(),
            fooBar: 2,
            foo_bar: 3,
        };
        let ms_term = ms.encode(env);
        assert_eq!(
            ok(ok(ms_term.map_get(atom::__struct__())).decode::<Atom>()),
            ok(Atom::from_str(env, "Elixir.Fixture.MetaFields"))
        );
        assert_eq!(ok(ms_term.decode::<fixtures::MetaStruct>()), ms);

        let me = fixtures::MetaException {
            r#struct: 7,
            module: "m".to_owned(),
            exception: "detail".to_owned(),
        };
        let me_term = me.encode(env);
        assert!(ok(ok(
            me_term.map_get(ok(Atom::from_str(env, "__exception__")))
        )
        .decode::<bool>()));
        assert_eq!(ok(me_term.decode::<fixtures::MetaException>()), me);

        let dl = fixtures::CollidingDecodeLifetime { text: "decode" };
        assert_eq!(
            ok(dl
                .encode(env)
                .decode::<fixtures::CollidingDecodeLifetime<'_>>()),
            dl
        );
        let el = fixtures::CollidingEncodeLifetime { text: "encode" };
        assert_eq!(
            ok(el
                .encode(env)
                .decode::<fixtures::CollidingEncodeLifetime<'_>>()),
            el
        );

        assert_eq!(
            ok(fixtures::SeparateUnitA::Ready
                .encode(env)
                .decode::<fixtures::SeparateUnitA>()),
            fixtures::SeparateUnitA::Ready
        );
        assert_eq!(
            ok(fixtures::Separate_Unit_A::Ready
                .encode(env)
                .decode::<fixtures::Separate_Unit_A>()),
            fixtures::Separate_Unit_A::Ready
        );

        let carry = fixtures::ShadowingNamedFields::Carry {
            env: 42,
            map: "payload".to_owned(),
            atom_env: true,
            atom_carry: -5,
        };
        assert_eq!(
            ok(carry.encode(env).decode::<fixtures::ShadowingNamedFields>()),
            carry
        );
        let other = fixtures::ShadowingNamedFields::Other {
            env: "second".to_owned(),
        };
        assert_eq!(
            ok(other.encode(env).decode::<fixtures::ShadowingNamedFields>()),
            other
        );
    });
}
