//! Round trips between Rust codecs and compiled Elixir structs.

#![cfg(feature = "beam-core")]
#![forbid(unsafe_code)]

use dreamvm_host_runtime::{IsolateConfig, TypedIsolateOutcome::Completed, VmIsolate};
use dreamvm_nif::{Decode, DecodeError, Encode, OwnedTerm};
use erly_etf::Term;
use erly_symbols::Atom;

#[derive(Debug, PartialEq, Encode, Decode)]
#[term(elixir_struct = "DreamTest.User")]
struct User {
    name: String,
    note: Option<String>,
    #[term(default)]
    rank: Option<i64>,
}

#[derive(Debug, Default, PartialEq, Encode, Decode)]
#[term(elixir_struct = "Elixir.DreamTest.Wide")]
struct Wide {
    f01: i64,
    f02: i64,
    f03: i64,
    f04: i64,
    f05: i64,
    f06: i64,
    f07: i64,
    f08: i64,
    f09: i64,
    f10: i64,
    f11: i64,
    f12: i64,
    f13: i64,
    f14: i64,
    f15: i64,
    f16: i64,
    f17: i64,
    f18: i64,
    f19: i64,
    f20: i64,
    f21: i64,
    f22: i64,
    f23: i64,
    f24: i64,
    f25: i64,
    f26: i64,
    f27: i64,
    f28: i64,
    f29: i64,
    f30: i64,
    f31: i64,
    f32: i64,
    note: Option<String>,
}

#[test]
fn elixir_struct_codec_roundtrips_compiled_defstructs() {
    let mut vm = VmIsolate::new_sandboxed_isolate(IsolateConfig::default()).unwrap();
    let exchange = "Elixir.DreamTest.Exchange";
    for (module, bytes) in [
        (
            "Elixir.DreamTest.User",
            include_bytes!("../fixtures/Elixir.DreamTest.User.beam").as_slice(),
        ),
        (
            "Elixir.DreamTest.Wide",
            include_bytes!("../fixtures/Elixir.DreamTest.Wide.beam").as_slice(),
        ),
        (
            exchange,
            include_bytes!("../fixtures/Elixir.DreamTest.Exchange.beam").as_slice(),
        ),
    ] {
        vm.load_bytes(bytes, module).unwrap();
    }

    let user = User {
        name: "Ada".into(),
        note: None,
        rank: None,
    };
    let wide = Wide {
        f32: 32,
        note: Some("last".into()),
        ..Wide::default()
    };
    assert_eq!(
        vm.eval_typed_with_fuel::<User>(exchange, "user", &(), 10_000)
            .unwrap(),
        Completed(user)
    );
    let user = User {
        name: "Ada".into(),
        note: None,
        rank: Some(3),
    };
    assert_eq!(
        vm.eval_typed_with_fuel::<(String, Option<String>, Option<i64>)>(
            exchange,
            "check_user",
            &(user,),
            10_000,
        )
        .unwrap(),
        Completed(("Ada".into(), None, Some(3)))
    );
    assert_eq!(
        vm.eval_typed_with_fuel::<Wide>(exchange, "wide", &(), 10_000)
            .unwrap(),
        Completed(wide)
    );
    let wide = Wide {
        f32: 32,
        ..Wide::default()
    };
    assert_eq!(
        vm.eval_typed_with_fuel::<(i64, Option<String>, i64)>(
            exchange,
            "check_wide",
            &(wide,),
            10_000,
        )
        .unwrap(),
        Completed((32, None, 34))
    );
}

#[test]
fn elixir_struct_module_and_required_optional_keys_are_checked() {
    let atom = |name| Term::Atom(Atom::known(name));
    let user_map = |module, note| {
        let mut fields = vec![
            (atom("__struct__"), atom(module)),
            (atom("name"), Term::Binary(b"Ada".to_vec())),
            (atom("future_field"), Term::SmallInteger(1)),
        ];
        if let Some(note) = note {
            fields.push((atom("note"), note));
        }
        OwnedTerm::from_etf(&Term::Map(fields)).unwrap()
    };
    assert_eq!(
        user_map("Elixir.DreamTest.User", None).decode::<User>(),
        Err(DecodeError::MissingField { field: "note" })
    );
    let wrong = user_map("Elixir.DreamTest.Other", Some(atom("nil")))
        .decode::<User>()
        .unwrap_err();
    assert!(matches!(wrong, DecodeError::ElixirStructMismatch { .. }));
    assert!(wrong.to_string().contains("Elixir.DreamTest.User"));
    assert!(wrong.to_string().contains("Elixir.DreamTest.Other"));
    assert_eq!(
        user_map("Elixir.DreamTest.User", Some(atom("nil")))
            .decode::<User>()
            .unwrap(),
        User {
            name: "Ada".into(),
            note: None,
            rank: None
        }
    );
}
