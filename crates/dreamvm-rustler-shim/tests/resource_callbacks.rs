//! Runtime contracts for Rustler resource callback-presence metadata.

use std::cell::Cell;

use rustler::__private::resources::{
    NativeLoadTimeslice, NativeResourceDeclaration, NativeResourceRegistrationError,
    NativeResourceTransaction,
};

struct AutomaticDestructor;

#[rustler::resource_impl(name = "automatic-destructor")]
impl rustler::Resource for AutomaticDestructor {
    fn destructor(self, _env: rustler::Env<'_>) {}
}

struct AutomaticDown;

#[rustler::resource_impl(name = "automatic-down")]
impl rustler::Resource for AutomaticDown {
    fn down<'a>(
        &'a self,
        _env: rustler::Env<'a>,
        _pid: rustler::LocalPid,
        _monitor: rustler::Monitor,
    ) {
    }
}

struct ExplicitlyDisabled;

#[rustler::resource_impl(name = "explicitly-disabled")]
impl rustler::Resource for ExplicitlyDisabled {
    const IMPLEMENTS_DESTRUCTOR: bool = false;
    const IMPLEMENTS_DOWN: bool = false;

    fn destructor(self, _env: rustler::Env<'_>) {}

    fn down<'a>(
        &'a self,
        _env: rustler::Env<'a>,
        _pid: rustler::LocalPid,
        _monitor: rustler::Monitor,
    ) {
    }
}

struct ManualDestructor;

#[rustler::resource_impl(register = false)]
impl rustler::Resource for ManualDestructor {
    fn destructor(self, _env: rustler::Env<'_>) {}
}

struct ManualDown;

#[rustler::resource_impl(register = false)]
impl rustler::Resource for ManualDown {
    fn down<'a>(
        &'a self,
        _env: rustler::Env<'a>,
        _pid: rustler::LocalPid,
        _monitor: rustler::Monitor,
    ) {
    }
}

struct ManualPlain {
    _owned: Box<()>,
}

#[rustler::resource_impl(register = false)]
impl rustler::Resource for ManualPlain {}

rustler::init!("Elixir.Resource.CallbackMetadata");

fn automatic_registration(name: &str) -> rustler::__private::resources::NativeResourceRegistration {
    rustler::__private::inventory::iter::<NativeResourceDeclaration>
        .into_iter()
        .find(|declaration| {
            declaration.module == __DREAM_RUSTLER_MODULE
                && declaration.native_impl == env!("CARGO_PKG_NAME")
                && declaration.registration.name() == name
        })
        .unwrap_or_else(|| panic!("missing automatic registration {name:?}"))
        .registration
}

#[test]
fn automatic_registration_propagates_callbacks_and_explicit_false_wins() {
    let destructor = automatic_registration("automatic-destructor");
    assert!(destructor.has_custom_destructor());
    assert!(!destructor.has_down_callback());

    let down = automatic_registration("automatic-down");
    assert!(!down.has_custom_destructor());
    assert!(down.has_down_callback());

    let disabled = automatic_registration("explicitly-disabled");
    assert!(!disabled.has_custom_destructor());
    assert!(!disabled.has_down_callback());

    let mut transaction = NativeResourceTransaction::new("module", "owner");
    assert_eq!(
        transaction.register(destructor),
        Err(
            NativeResourceRegistrationError::UnsupportedCustomDestructor {
                name: "automatic-destructor",
            }
        )
    );
    assert_eq!(
        transaction.register(down),
        Err(NativeResourceRegistrationError::UnsupportedDownCallback {
            name: "automatic-down",
        })
    );
    transaction
        .register(disabled)
        .expect("explicit false callback constants must permit registration");

    // `register_collected` is the exact automatic-registration seam used by
    // runtime code loading. That composition branches on this `Err` before it
    // reads or invokes the optional callback, then finalizes the attempt with
    // no resource set. Keep the callback metadata proof here rather than
    // duplicating the interpreter's load_nif harness in the facade crate.
    let mut collected =
        NativeResourceTransaction::new(__DREAM_RUSTLER_MODULE, env!("CARGO_PKG_NAME"));
    assert!(matches!(
        collected.register_collected(),
        Err(
            NativeResourceRegistrationError::UnsupportedCustomDestructor {
                name: "automatic-destructor",
            } | NativeResourceRegistrationError::UnsupportedDownCallback {
                name: "automatic-down",
            }
        )
    ));

    let mut retry = NativeResourceTransaction::new("module", "owner");
    retry
        .register(disabled)
        .expect("a failed automatic collection must not poison a fresh callback-free attempt");
}

#[derive(Default)]
struct TestTimeslice;

impl NativeLoadTimeslice for TestTimeslice {
    fn consume_timeslice(&mut self, _percent: i32) -> bool {
        false
    }
}

#[derive(Default)]
struct TestExternalTermDecoder;

impl rustler::__private::bif_traits::NifExternalTermDecoder for TestExternalTermDecoder {
    fn decode_nif_external_term(
        &mut self,
        _data: &[u8],
        _safe: bool,
    ) -> Option<(rustler::__private::term::Term, usize)> {
        None
    }
}

struct TestReferenceMint;

impl rustler::__private::bif_traits::NifReferenceMint for TestReferenceMint {
    fn make_ref(&mut self) -> rustler::__private::symbols::Ref {
        rustler::__private::symbols::Ref::new(
            rustler::__private::symbols::Atom::known("resource-callbacks@localhost"),
            0,
            &[1, 0, 0],
        )
        .expect("test initialization reference")
    }
}

#[test]
fn manual_registration_rejects_callbacks_without_poisoning_a_plain_retry() {
    assert!(std::mem::needs_drop::<ManualPlain>());
    let callback_errors_seen = Cell::new(0);
    let mut transaction = NativeResourceTransaction::new("module", "owner");
    let mut timeslice = TestTimeslice;
    let mut references = TestReferenceMint;
    let mut external_term = TestExternalTermDecoder;
    let loaded = rustler::__private::run_init_callback(
        &mut transaction,
        &mut timeslice,
        &mut references,
        &mut external_term,
        rustler::__private::term::Term::nil(),
        |env, _load_info| {
            callback_errors_seen.set(
                usize::from(env.register::<ManualDestructor>().is_err())
                    + usize::from(env.register::<ManualDown>().is_err()),
            );
            env.register::<ManualPlain>().is_ok()
        },
    );

    assert_eq!(callback_errors_seen.get(), 2);
    assert!(loaded);
    let registered = transaction.finish();
    assert!(!registered.contains_name(std::any::type_name::<ManualDestructor>()));
    assert!(!registered.contains_name(std::any::type_name::<ManualDown>()));
    assert!(registered.contains_name(std::any::type_name::<ManualPlain>()));
}
