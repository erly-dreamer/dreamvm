//! Pass tests: the derives round-trip through the real (tiny) term model, so
//! we prove correctness-of-SHAPE, not just that the generated code compiles.

use consumer::{
    beam_module, Decode, DecodeRef, Delivery, Encode, EnvKind, Envelope, Pid, TermBuilder, Val,
};

fn enc(v: &impl Encode) -> Val {
    let mut b = TermBuilder::new();
    v.encode(&mut b);
    b.finish().into_val()
}

// --- struct -> map (default) ------------------------------------------------

#[derive(Encode, Decode, DecodeRef, Debug, PartialEq)]
struct Point {
    x: i64,
    y: i64,
    label: String,
}

#[test]
fn struct_map_roundtrip() {
    let p = Point {
        x: 1,
        y: 2,
        label: "origin".into(),
    };
    let t = enc(&p);
    // shape is a map with atom keys
    assert!(matches!(t, Val::Map(_)));
    let back = Point::decode(consumer::TermRef::new(&t)).unwrap();
    assert_eq!(p, back);
}

#[test]
fn struct_map_tolerates_added_field_via_option() {
    // map-shaped protocols tolerate field addition (02): absent Option -> None.
    #[derive(Decode, Debug, PartialEq)]
    struct V2 {
        x: i64,
        note: Option<String>,
    }
    let t = Val::Map(vec![(Val::Atom("x".into()), Val::Int(7))]); // no `note`
    let got = V2::decode(consumer::TermRef::new(&t)).unwrap();
    assert_eq!(got, V2 { x: 7, note: None });
}

// --- struct -> tagged tuple -------------------------------------------------

#[derive(Encode, Decode, Debug, PartialEq)]
#[term(tuple, tag = "point")]
struct RecPoint {
    x: i64,
    y: i64,
}

#[test]
fn struct_tuple_tagged_roundtrip() {
    let p = RecPoint { x: 3, y: 4 };
    let t = enc(&p);
    assert_eq!(
        t,
        Val::Tuple(vec![Val::Atom("point".into()), Val::Int(3), Val::Int(4)])
    );
    assert_eq!(RecPoint::decode(consumer::TermRef::new(&t)).unwrap(), p);
}

// --- enum -> tagged tuple / bare atom ---------------------------------------

#[derive(Encode, Decode, Debug, PartialEq)]
enum Command {
    Stop,                      // unit -> bare atom `stop`
    Move { dx: i64, dy: i64 }, // named -> {move, Dx, Dy}
    Say(String),               // newtype -> {say, Bin}
}

#[test]
fn enum_tagged_roundtrip() {
    for c in [
        Command::Stop,
        Command::Move { dx: -1, dy: 5 },
        Command::Say("hi".into()),
    ] {
        let t = enc(&c);
        let back = Command::decode(consumer::TermRef::new(&t)).unwrap();
        assert_eq!(c, back);
    }
    // shapes
    assert_eq!(enc(&Command::Stop), Val::Atom("stop".into()));
    assert_eq!(
        enc(&Command::Say("hi".into())),
        Val::Tuple(vec![Val::Atom("say".into()), Val::Bin(b"hi".to_vec())])
    );
}

// --- borrowed struct: DecodeRef zero-copy -----------------------------------

#[derive(DecodeRef, Debug, PartialEq)]
struct Borrowed<'a> {
    name: &'a str,
    blob: &'a [u8],
}

#[test]
fn borrowed_decode_ref() {
    let t = Val::Map(vec![
        (Val::Atom("name".into()), Val::Bin(b"neo".to_vec())),
        (Val::Atom("blob".into()), Val::Bin(vec![1, 2, 3])),
    ]);
    let b = Borrowed::decode_ref(consumer::TermRef::new(&t)).unwrap();
    assert_eq!(b.name, "neo");
    assert_eq!(b.blob, &[1, 2, 3]);
}

// --- untagged decode-only union + Foreign at receive ------------------------

#[derive(Decode, DecodeRef, Debug, PartialEq)]
struct Route {
    zone: i64,
}

#[derive(Decode, DecodeRef, Debug, PartialEq)]
#[term(untagged)]
enum Inbound {
    Plan(Route), // map-shaped
    Tick(i64),   // int-shaped
}

fn envelope(kind: EnvKind, payload: Val) -> Envelope {
    Envelope { kind, payload }
}

#[test]
fn untagged_first_match_and_foreign() {
    let fib = consumer::Fiber;

    // a map decodes as Plan
    let e = envelope(
        EnvKind::Cast,
        Val::Map(vec![(Val::Atom("zone".into()), Val::Int(9))]),
    );
    match fib.recv::<Inbound>(&e) {
        Delivery::Cast(Inbound::Plan(r)) => assert_eq!(r, Route { zone: 9 }),
        _ => panic!("expected Plan"),
    }

    // a bare int decodes as Tick
    let e = envelope(EnvKind::Cast, Val::Int(42));
    match fib.recv::<Inbound>(&e) {
        Delivery::Cast(Inbound::Tick(n)) => assert_eq!(n, 42),
        _ => panic!("expected Tick"),
    }

    // a binary matches NEITHER variant -> Delivery::Foreign (the open world).
    // Note: `Inbound` has NO Foreign variant; the runtime supplies it.
    let e = envelope(EnvKind::Info, Val::Bin(b"garbage".to_vec()));
    match fib.recv::<Inbound>(&e) {
        Delivery::Foreign(raw) => assert_eq!(raw.into_val(), Val::Bin(b"garbage".to_vec())),
        _ => panic!("expected Foreign"),
    }

    // a Call that decodes gets a ReplyTo
    let e = envelope(
        EnvKind::Call { from: Pid(7) },
        Val::Map(vec![(Val::Atom("zone".into()), Val::Int(1))]),
    );
    assert!(matches!(
        fib.recv::<Inbound>(&e),
        Delivery::Call {
            msg: Inbound::Plan(_),
            ..
        }
    ));
}

// --- #[beam_module] imports --------------------------------------------------

#[derive(Debug)]
struct Policy;
#[derive(Debug)]
#[allow(dead_code)]
enum RulesError {
    Denied,
}
#[derive(Encode, Clone, Copy)]
enum RobotClass {
    Drone,
}

#[beam_module("Elixir.Skutter.Rules")]
mod rules {
    #[import] // Rung 0: eval-backed
    fn corridor_policy(zone: u32) -> Result<Policy, RulesError>;

    #[import(inline)] // Rung 1: in-process apply
    fn speed_limit(class: RobotClass) -> u32;
}

#[test]
fn beam_module_registration_shape() {
    // one BeamImportRegistration static per import
    assert_eq!(rules::CORRIDOR_POLICY_IMPORT.module, "Elixir.Skutter.Rules");
    assert_eq!(rules::CORRIDOR_POLICY_IMPORT.function, "corridor_policy");
    assert_eq!(rules::CORRIDOR_POLICY_IMPORT.arity, 1);
    assert!(!rules::CORRIDOR_POLICY_IMPORT.inline);
    assert!(rules::SPEED_LIMIT_IMPORT.inline);

    // env-first call site returning Result<T, ImportError<E>>; stub Errs.
    let env = consumer::Env;
    let r = rules::corridor_policy(&env, 3);
    assert!(matches!(
        r,
        Err(consumer::ImportError::Eval(
            consumer::EvalError::Undef { .. }
        ))
    ));
    let s = rules::speed_limit(&env, RobotClass::Drone);
    assert!(s.is_err()); // Result<u32, ImportError<NoError>>
}
