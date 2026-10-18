//! Ordinary release consumer for nested selected-native external callers.

const FIRST: &[u8] =
    include_bytes!("../../../dreamvm-test-fixtures/fixtures/jit_nested_external_a.beam");
const SECOND: &[u8] =
    include_bytes!("../../../dreamvm-test-fixtures/fixtures/jit_nested_external_b.beam");
const DRIVER: &[u8] =
    include_bytes!("../../../dreamvm-test-fixtures/fixtures/jit_nested_external_drv.beam");

const _: () = {
    assert!(cfg!(feature = "nested-native-callers-consumer"));
    assert!(cfg!(feature = "execution-word-jit"));
    assert!(!cfg!(feature = "test-observability"));
};

fn main() {
    let mut args = std::env::args().skip(1);
    let row = args
        .next()
        .expect("pass depth-0, depth-1, depth-16, or depth-64");
    assert!(args.next().is_none(), "one row is selected per process");
    let depth = match row.as_str() {
        "depth-0" => 0,
        "depth-1" => 1,
        "depth-16" => 16,
        "depth-64" => 64,
        _ => panic!("unknown fixed nested-native-caller row `{row}`"),
    };
    dreamvm_jit_cranelift::nested_native_callers_benchmark(FIRST, SECOND, DRIVER, depth);
}
