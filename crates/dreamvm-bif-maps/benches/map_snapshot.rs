//! Whole-command real BEAM map traversal; physical-kind proof is a separate law.
use dreamvm_test_harness::Harness;
use erly_etf::Term;
use erly_symbols::Atom;

const STACK_BYTES: usize = 16 * 1024 * 1024;

fn atom(value: &str) -> Term {
    Term::Atom(Atom::from_utf8(value.as_bytes()).unwrap())
}
fn number(value: usize) -> Term {
    if value < 256 {
        Term::SmallInteger(value as u8)
    } else {
        Term::Integer(value as i32)
    }
}
fn integer(value: &Term) -> usize {
    match value {
        Term::SmallInteger(value) => usize::from(*value),
        Term::Integer(value) => usize::try_from(*value).unwrap(),
        _ => panic!("bounded nonnegative fixture integer"),
    }
}
fn list(values: Vec<Term>) -> Term {
    Term::List {
        elements: values,
        tail: Box::new(Term::Nil),
    }
}
fn expected_key(index: usize, kind: &str) -> Term {
    if kind == "scalar" {
        number(index)
    } else {
        Term::Tuple(vec![
            atom("key"),
            list(vec![number(index), number(index + 1)]),
            Term::Binary((index as u32).to_be_bytes().to_vec()),
        ])
    }
}
fn main() {
    std::thread::Builder::new()
        .stack_size(STACK_BYTES)
        .spawn(run)
        .unwrap()
        .join()
        .unwrap();
}
fn run() {
    let builder = std::env::var("DREAM_MAP_BUILDER").unwrap();
    let kind = std::env::var("DREAM_MAP_KEYS").unwrap();
    let operation = std::env::var("DREAM_MAP_OPERATION").unwrap();
    let size: usize = std::env::var("DREAM_MAP_SIZE").unwrap().parse().unwrap();
    let rounds: usize = std::env::var("DREAM_MAP_ROUNDS").unwrap().parse().unwrap();
    assert!(matches!(builder.as_str(), "bulk" | "mutated"));
    assert!(matches!(kind.as_str(), "scalar" | "compound"));
    assert!(matches!(
        operation.as_str(),
        "to_list" | "next" | "ordered" | "keys_values"
    ));
    assert!(size <= 10000 && (builder != "mutated" || size > 32));
    assert!(rounds > 0 && rounds <= 1024);
    let mut harness = Harness::new();
    harness.load_fixture("map_snapshot_perf").unwrap();
    let result = harness
        .run_scheduled_etf(
            "map_snapshot_perf",
            "run",
            &[
                atom(&builder),
                atom(&kind),
                number(size),
                atom(&operation),
                number(rounds),
            ],
        )
        .expect_ok();
    let result = dreamvm_etf::owned_to_etf(result).unwrap();
    let Term::Tuple(fields) = &result else {
        panic!("real fixture result")
    };
    assert_eq!(fields.len(), 3);
    assert_eq!(integer(&fields[0]), size);
    assert_eq!(integer(&fields[1]), rounds);
    let (pairs, tail) = match &fields[2] {
        Term::List { elements, tail } => (elements.as_slice(), tail.as_ref()),
        Term::Nil => (&[][..], &fields[2]),
        _ => panic!("complete association list"),
    };
    assert_eq!(tail, &Term::Nil);
    assert_eq!(pairs.len(), size);
    let mut seen = vec![false; size];
    let mut order = Vec::with_capacity(size);
    for pair in pairs {
        let Term::Tuple(fields) = pair else {
            panic!("association tuple")
        };
        assert_eq!(fields.len(), 2);
        let index = if kind == "scalar" {
            integer(&fields[0])
        } else {
            let Term::Tuple(key) = &fields[0] else {
                panic!("compound key")
            };
            assert_eq!(key.len(), 3);
            let Term::List { elements, .. } = &key[1] else {
                panic!("retained key graph")
            };
            integer(&elements[0])
        };
        assert!((1..=size).contains(&index));
        assert!(!std::mem::replace(&mut seen[index - 1], true));
        assert_eq!(fields[0], expected_key(index, &kind));
        assert_eq!(
            fields[1],
            Term::Tuple(vec![
                atom("value"),
                number(index),
                list(vec![number(index), number(index + 1)])
            ])
        );
        order.push(index);
    }
    assert!(seen.into_iter().all(|seen| seen));
    if operation == "ordered" {
        assert_eq!(order, (1..=size).collect::<Vec<_>>());
    }
    println!("association_order={order:?}");
    println!(
        "ordinary_library=true whole_command_setup_validation_teardown=true stack_bytes={STACK_BYTES} map_export_import=false"
    );
    println!("work_digest={builder}:{kind}:{size}:{operation}:{rounds}");
}
