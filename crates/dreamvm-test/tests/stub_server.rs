//! `stub_server` is a small callback over the real typed gen-server path.

use dreamvm_test::{Decode, Encode, LiveVm, Request, StubServerError, stub_server};

#[derive(Debug, Decode, Encode)]
#[term(tuple)]
struct Add {
    amount: i64,
}

impl Request for Add {
    type Reply = i64;
}

#[test]
fn typed_stub_can_keep_state_between_real_calls() {
    let vm = LiveVm::new();
    let mut total = 0;
    let counter = stub_server::<Add>(&vm, "counter", move |request| {
        total += request.amount;
        total
    })
    .expect("start counter stub");

    assert_eq!(
        counter
            .call_blocking(Add { amount: 20 }, std::time::Duration::from_secs(2))
            .unwrap(),
        20
    );
    assert_eq!(
        counter
            .call_blocking(Add { amount: 22 }, std::time::Duration::from_secs(2))
            .unwrap(),
        42
    );
}

#[test]
fn duplicate_registered_name_returns_the_runtime_error() {
    let vm = LiveVm::new();
    let _first =
        stub_server::<Add>(&vm, "counter", |request| request.amount).expect("start first counter");

    let error = stub_server::<Add>(&vm, "counter", |request| request.amount)
        .expect_err("a real registered name cannot be reused");
    assert!(matches!(error, StubServerError::Spawn { .. }));
    assert!(error.to_string().contains("counter"), "{error}");
}

#[test]
fn invalid_registered_name_is_reported_before_spawn() {
    let vm = LiveVm::new();
    let name = "x".repeat(256);

    let error = stub_server::<Add>(&vm, &name, |request| request.amount)
        .expect_err("BEAM atoms are limited to 255 characters");
    assert!(matches!(error, StubServerError::InvalidName { .. }));
    assert!(error.to_string().contains("255-character cap"), "{error}");
}
