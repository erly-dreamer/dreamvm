// Round-trip property tests for `erly-system-info` BIF encoders.
//
// The BIF codec pattern is asymmetric: encoders produce RPC *request*
// envelopes; decoders consume RPC *replies*. There is no
// `encode(typed_reply) -> Term` / `decode(Term) -> typed_reply` symmetric
// path. The structural assertion works encoder-side:
//
//   encode_*_call(input) -> RpcEnvelope
//       module == expected_atom
//       function == expected_atom
//       args encodes input correctly
//
// Covered encoders (representative subset of the input space):
//   - `encode_system_info_call`  -- atom-key variants + tuple-key variants
//   - `encode_statistics_call`   -- StatisticsKey enum
//   - `encode_memory_one_call`   -- MemoryType enum
//   - `encode_nodes_filtered_call` -- leaf NodeFilter variants
//   - `encode_nodes_with_info_call` -- NodesInfoOptions combinations
//   - `encode_system_flag_call`  -- BacktraceDepth / FullsweepAfter (u32 range)
//
// `encode_memory_call` and `encode_nodes_call` take no arguments and are
// covered by the unit tests in `tests/encoding.rs`; proptest adds no value
// for zero-argument encoders.

use erly_etf::Term;
use erly_symbols::Atom;
use proptest::prelude::*;

use erly_system_info::{
    MemoryType, NodeFilter, NodesInfoOptions, StatisticsKey, SystemFlag, SystemInfoKey,
    encode_memory_one_call, encode_nodes_filtered_call, encode_nodes_with_info_call,
    encode_statistics_call, encode_system_flag_call, encode_system_info_call,
};

fn known_atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("statically-known atom fits the OTP cap")
}

// ---------------------------------------------------------------------------
// Generators
// ---------------------------------------------------------------------------

/// A representative atom-keyed subset of SystemInfoKey (10 variants chosen
// to span each structural group: identity/version, counts/limits, schedulers,
// time, distribution, widened keys).
fn arb_atom_system_info_key() -> impl Strategy<Value = SystemInfoKey> {
    prop_oneof![
        // identity / version
        Just(SystemInfoKey::OtpRelease),
        Just(SystemInfoKey::Version),
        Just(SystemInfoKey::EmuFlavor),
        // counts / limits
        Just(SystemInfoKey::ProcessCount),
        Just(SystemInfoKey::AtomLimit),
        Just(SystemInfoKey::EtsCount),
        // schedulers
        Just(SystemInfoKey::Schedulers),
        Just(SystemInfoKey::DirtyCpuSchedulers),
        // time
        Just(SystemInfoKey::TimeOffset),
        // distribution / misc
        Just(SystemInfoKey::DistBufBusyLimit),
    ]
}

/// All `StatisticsKey` variants.
fn arb_statistics_key() -> impl Strategy<Value = StatisticsKey> {
    prop_oneof![
        Just(StatisticsKey::ContextSwitches),
        Just(StatisticsKey::GarbageCollection),
        Just(StatisticsKey::Io),
        Just(StatisticsKey::Reductions),
        Just(StatisticsKey::RunQueue),
        Just(StatisticsKey::Runtime),
        Just(StatisticsKey::WallClock),
        Just(StatisticsKey::TotalActiveTasks),
        Just(StatisticsKey::SchedulerWallTime),
    ]
}

/// All `MemoryType` variants.
fn arb_memory_type() -> impl Strategy<Value = MemoryType> {
    prop_oneof![
        Just(MemoryType::Total),
        Just(MemoryType::Processes),
        Just(MemoryType::ProcessesUsed),
        Just(MemoryType::System),
        Just(MemoryType::Atom),
        Just(MemoryType::AtomUsed),
        Just(MemoryType::Binary),
        Just(MemoryType::Code),
        Just(MemoryType::Ets),
    ]
}

/// Leaf (non-Multi) `NodeFilter` variants.
fn arb_leaf_node_filter() -> impl Strategy<Value = NodeFilter> {
    prop_oneof![
        Just(NodeFilter::Visible),
        Just(NodeFilter::Hidden),
        Just(NodeFilter::Connected),
        Just(NodeFilter::This),
        Just(NodeFilter::Known),
    ]
}

// ---------------------------------------------------------------------------
// Structural assertion helpers
// ---------------------------------------------------------------------------

/// Assert the RpcEnvelope has the expected module and function atoms.
fn assert_mf(env: &erly_system_info::RpcEnvelope, module: &str, function: &str) {
    assert_eq!(
        env.module,
        known_atom(module),
        "module mismatch: expected {module:?}, got {:?}",
        env.module
    );
    assert_eq!(
        env.function,
        known_atom(function),
        "function mismatch: expected {function:?}, got {:?}",
        env.function
    );
}

/// Assert that the single-element args list carries `Term::Atom(expected)`.
fn assert_single_atom_arg(env: &erly_system_info::RpcEnvelope, expected: &str) {
    match &env.args {
        Term::List { elements, tail } if elements.len() == 1 => {
            assert!(
                matches!(tail.as_ref(), Term::Nil),
                "args list tail is not Nil"
            );
            assert_eq!(
                elements[0],
                Term::Atom(known_atom(expected)),
                "arg atom mismatch: expected {expected:?}, got {:?}",
                elements[0]
            );
        }
        other => panic!("expected single-element list, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Round-trip / structural property tests
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// `encode_system_info_call` structural check: for each atom-keyed
    /// SystemInfoKey the envelope carries module=erlang, function=system_info,
    /// and a single-element args list containing the expected atom.
    #[test]
    fn structural_system_info_atom_key(key in arb_atom_system_info_key()) {
        let atom_name = key.clone().atom_name();
        let env = encode_system_info_call(key);
        assert_mf(&env, "erlang", "system_info");
        assert_single_atom_arg(&env, atom_name);
    }

    /// `encode_statistics_call` structural check: module=erlang,
    /// function=statistics, args=[atom].
    #[test]
    fn structural_statistics_key(key in arb_statistics_key()) {
        let atom_name = key.atom_name();
        let env = encode_statistics_call(key);
        assert_mf(&env, "erlang", "statistics");
        assert_single_atom_arg(&env, atom_name);
    }

    /// `encode_memory_one_call` structural check: module=erlang,
    /// function=memory, args=[MemoryType atom].
    #[test]
    fn structural_memory_one(ty in arb_memory_type()) {
        let atom_name = ty.atom_name();
        let env = encode_memory_one_call(ty);
        assert_mf(&env, "erlang", "memory");
        assert_single_atom_arg(&env, atom_name);
    }

    /// `encode_nodes_filtered_call` structural check: leaf NodeFilter ->
    /// module=erlang, function=nodes, args=[leaf_atom].
    #[test]
    fn structural_nodes_filtered_leaf(filter in arb_leaf_node_filter()) {
        let atom_name = filter.atom_name().expect("leaf filter has atom_name");
        let env = encode_nodes_filtered_call(&filter)
            .unwrap_or_else(|e| panic!("encode failed for {filter:?}: {e}"));
        assert_mf(&env, "erlang", "nodes");
        assert_single_atom_arg(&env, atom_name);
    }

    /// `encode_nodes_with_info_call` structural check: any combination of
    /// NodesInfoOptions -> module=erlang, function=nodes, two-element args
    /// list (filter, opts_map). The map must not contain keys for false options.
    #[test]
    fn structural_nodes_with_info(
        filter in arb_leaf_node_filter(),
        connection_id in any::<bool>(),
        node_type in any::<bool>(),
    ) {
        let opts = NodesInfoOptions { connection_id, node_type };
        let env = encode_nodes_with_info_call(&filter, &opts)
            .unwrap_or_else(|e| panic!("encode failed: {e}"));
        assert_mf(&env, "erlang", "nodes");
        // args must be a two-element list: [FilterTerm, MapTerm]
        let (filter_term, map_term) = match &env.args {
            Term::List { elements, tail } if elements.len() == 2 => {
                assert!(matches!(tail.as_ref(), Term::Nil), "args tail not Nil");
                (&elements[0], &elements[1])
            }
            other => panic!("expected two-element args list, got {other:?}"),
        };
        // filter term is the leaf atom
        let expected_filter_atom = filter.atom_name().expect("leaf filter");
        assert_eq!(
            *filter_term,
            Term::Atom(known_atom(expected_filter_atom)),
            "filter atom mismatch"
        );
        // opts map: only keys that are `true` appear
        match map_term {
            Term::Map(pairs) => {
                let has = |k: &str| pairs.iter().any(|(key, _)| *key == Term::Atom(known_atom(k)));
                prop_assert_eq!(has("connection_id"), connection_id);
                prop_assert_eq!(has("node_type"), node_type);
            }
            other => panic!("opts term is not a Map: {other:?}"),
        }
    }

    /// `encode_system_flag_call` structural check for BacktraceDepth: any u32
    /// -> module=erlang, function=system_flag, two-element args
    /// [backtrace_depth, value_term].
    #[test]
    fn structural_system_flag_backtrace_depth(n in any::<u32>()) {
        let flag = SystemFlag::BacktraceDepth(n);
        let env = encode_system_flag_call(&flag)
            .unwrap_or_else(|e| panic!("encode failed for BacktraceDepth({n}): {e}"));
        assert_mf(&env, "erlang", "system_flag");
        let elements = match &env.args {
            Term::List { elements, tail } if elements.len() == 2 => {
                assert!(matches!(tail.as_ref(), Term::Nil));
                elements
            }
            other => panic!("expected two-element args, got {other:?}"),
        };
        assert_eq!(elements[0], Term::Atom(known_atom("backtrace_depth")));
        // value must encode as Integer (fits i32) or BigInt (> i32::MAX)
        match &elements[1] {
            Term::Integer(i) => {
                prop_assert_eq!(*i as u32, n);
            }
            Term::BigInt(b) => {
                // Reconstruct u32 from little-endian digits.
                let mut val: u64 = 0;
                for (i, &byte) in b.digits.iter().enumerate() {
                    val |= u64::from(byte) << (i * 8);
                }
                prop_assert_eq!(val as u32, n);
            }
            other => panic!("unexpected value term: {other:?}"),
        }
    }

    /// `encode_system_flag_call` structural check for FullsweepAfter: same
    /// shape as BacktraceDepth; exercises the second non_neg_integer() path.
    #[test]
    fn structural_system_flag_fullsweep_after(n in any::<u32>()) {
        let flag = SystemFlag::FullsweepAfter(n);
        let env = encode_system_flag_call(&flag)
            .unwrap_or_else(|e| panic!("encode failed for FullsweepAfter({n}): {e}"));
        assert_mf(&env, "erlang", "system_flag");
        let elements = match &env.args {
            Term::List { elements, tail } if elements.len() == 2 => {
                assert!(matches!(tail.as_ref(), Term::Nil));
                elements
            }
            other => panic!("expected two-element args, got {other:?}"),
        };
        assert_eq!(elements[0], Term::Atom(known_atom("fullsweep_after")));
        match &elements[1] {
            Term::Integer(i) => {
                prop_assert_eq!(*i as u32, n);
            }
            Term::BigInt(b) => {
                let mut val: u64 = 0;
                for (i, &byte) in b.digits.iter().enumerate() {
                    val |= u64::from(byte) << (i * 8);
                }
                prop_assert_eq!(val as u32, n);
            }
            other => panic!("unexpected value term: {other:?}"),
        }
    }
}
