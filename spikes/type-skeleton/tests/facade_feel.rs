//! tests/facade_feel.rs -- feel the Vm::headless test facade (07-assembly), with
//! the adopted sugar applied: S3 (the boot_test expansion target that a
//! #[dreamvm::test] attribute lowers to) and S6 (NAME consts instead of string
//! literals). Tests are #[ignore]d: skeleton bodies are todo!(), so they compile
//! (the point -- the facade SHAPE type-checks) but must not run.

use dreamvm_native::demo::{GetQuote, Quote, Validate};
use dreamvm_native::*;

// S6: name consts local to the test, referenced instead of bare "twin"/"pricer".
struct Twin;
impl Twin {
    const NAME: &'static str = "twin";
}
struct Pricer;
impl Pricer {
    const NAME: &'static str = "pricer";
}

// S3 RAW form: `let vm = Vm::headless();` boilerplate at the top of each test.
#[test]
#[ignore = "skeleton: bodies are todo!(), compile-only"]
fn validate_accepts_low_zones_raw() {
    let vm = Vm::headless(); // <- the friction S3 removes
    let _srv = vm.stub_server::<Validate, _>(Twin::NAME, |v| v.zone < 100);
    let ok: bool = vm.call_typed(Twin::NAME, Validate { zone: 7 }).unwrap();
    assert!(ok);
    vm.assert_reply(Twin::NAME, Validate { zone: 7 }, true);
}

// S3 SUGARED form: what `#[dreamvm::test] fn t(vm: &Vm) { .. }` expands to --
// no Vm::headless() line; `vm` is injected. (The attribute would generate the
// #[test] wrapper; here we spell the expansion by hand to feel the shape.)
#[test]
#[ignore = "skeleton: bodies are todo!(), compile-only"]
fn quote_prices_by_sku() {
    Vm::boot_test(|vm| {
        let _srv = vm.stub_server::<GetQuote, _>(Pricer::NAME, |q| Quote { price: q.sku * 10 });
        let q: Quote = vm.call_typed(Pricer::NAME, GetQuote { sku: 3 }).unwrap();
        assert_eq!(q.price, 30);
    });
}
