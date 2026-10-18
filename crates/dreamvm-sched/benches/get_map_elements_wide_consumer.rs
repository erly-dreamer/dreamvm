//! Fixed-work real-BEAM consumer for repeated wide GetMapElements on a Map64 HAMT.

#[cfg(all(target_os = "linux", not(loom)))]
fn main() {
    use std::hint::black_box;

    use dreamvm_test_harness::{Harness, Term};

    const _: () = assert!(cfg!(feature = "get-map-elements-wide-consumer"));
    const _: () = assert!(!cfg!(feature = "test-observability"));

    const MAX_ROUNDS: usize = 4096;

    fn integer(value: usize) -> Term {
        u8::try_from(value).map_or_else(
            |_| Term::Integer(i32::try_from(value).expect("bounded workload integer fits i32")),
            Term::SmallInteger,
        )
    }

    let case = std::env::var("DREAM_GET_MAP_ELEMENTS_WIDE_CASE")
        .expect("DREAM_GET_MAP_ELEMENTS_WIDE_CASE is required");
    let (function, pair_count, expected_last) = match case.as_str() {
        "wide64" => ("wide_repeat", 64usize, 64usize),
        "single1" => ("single_repeat", 1usize, 1usize),
        _ => panic!("case must be wide64 or single1"),
    };
    let rounds: usize = std::env::var("DREAM_GET_MAP_ELEMENTS_WIDE_ROUNDS")
        .expect("DREAM_GET_MAP_ELEMENTS_WIDE_ROUNDS is required")
        .parse()
        .expect("rounds must be an integer");
    assert!((1..=MAX_ROUNDS).contains(&rounds));

    let mut harness = Harness::new();
    harness
        .load_fixture("get_map_elements_wide")
        .expect("load the committed wide GetMapElements fixture");
    let map = Term::Map(
        (0..64)
            .map(|key| (integer(key), integer(key + 1)))
            .collect(),
    );
    let arguments = [map, integer(rounds)];
    black_box(&mut harness)
        .call("get_map_elements_wide", function, &arguments)
        .expect_value(integer(expected_last));

    let digest = pair_count
        .checked_mul(rounds)
        .expect("bounded GetMapElements work count");
    println!("case={case} pairs={pair_count} rounds={rounds}");
    println!("work_digest={digest}");
}

#[cfg(not(all(target_os = "linux", not(loom))))]
fn main() {
    panic!("wide GetMapElements comparison requires Linux without loom");
}
