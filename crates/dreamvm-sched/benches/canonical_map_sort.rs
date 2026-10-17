//! Fixed-work real-BEAM Jiffy `[return_maps]` consumer for source-order map sorting.

#[cfg(all(target_os = "linux", not(loom)))]
fn main() {
    use std::hint::black_box;

    use dreamvm_test_harness::{Harness, Term};
    use erly_symbols::Atom;

    const _: () = assert!(cfg!(feature = "canonical-map-sort-consumer"));
    const _: () = assert!(!cfg!(feature = "test-observability"));

    const MAX_PAIRS: usize = 1024;
    const MAX_REPEATS: usize = 16_384;

    fn integer(value: usize) -> Term {
        u8::try_from(value).map_or_else(
            |_| Term::Integer(i32::try_from(value).expect("fixed workload integer fits i32")),
            Term::SmallInteger,
        )
    }

    let case = std::env::var("DREAM_CANONICAL_MAP_SORT_CASE")
        .expect("DREAM_CANONICAL_MAP_SORT_CASE is required");
    let mut harness = Harness::new();
    harness
        .load_fixture("canonical_map_sort_consumer")
        .expect("load the committed Jiffy map-sort fixture");
    if case == "duplicate-control" {
        black_box(&mut harness)
            .call("canonical_map_sort_consumer", "duplicate_control", &[])
            .expect_value(Term::Atom(Atom::known("ok")));
        println!("case=duplicate-control pairs=2 repeats=1");
        println!("work_digest=1");
        return;
    }
    let pair_count = match case.as_str() {
        "tiny2" => 2,
        "middle64" => 64,
        "large1024" => 1024,
        "odd65" => 65,
        _ => panic!("case must be tiny2, middle64, large1024, odd65, or duplicate-control"),
    };
    assert!(pair_count <= MAX_PAIRS);
    let repeats: usize = std::env::var("DREAM_CANONICAL_MAP_SORT_REPEATS")
        .expect("DREAM_CANONICAL_MAP_SORT_REPEATS is required")
        .parse()
        .expect("repeats must be an integer");
    assert!((1..=MAX_REPEATS).contains(&repeats));

    let mut json = String::from("{");
    let mut expected = Vec::with_capacity(pair_count);
    for position in 0..pair_count {
        let value = pair_count - position - 1;
        let key = format!("key-{value:04}");
        if position != 0 {
            json.push(',');
        }
        json.push('"');
        json.push_str(&key);
        json.push_str("\":");
        json.push_str(&value.to_string());
        expected.push((Term::Binary(key.into_bytes()), integer(value)));
    }
    json.push('}');

    let digest = pair_count
        .checked_mul(repeats)
        .expect("bounded map-sort work digest");
    let arguments = [
        Term::Binary(json.into_bytes()),
        Term::Map(expected),
        integer(repeats),
    ];
    black_box(&mut harness)
        .call("canonical_map_sort_consumer", "run", &arguments)
        .expect_value(Term::Tuple(vec![
            Term::Atom(Atom::known("ok")),
            integer(digest),
        ]));

    println!("case={case} pairs={pair_count} repeats={repeats}");
    println!("work_digest={digest}");
}

#[cfg(not(all(target_os = "linux", not(loom))))]
fn main() {
    panic!("canonical map sort comparison requires Linux without loom");
}
