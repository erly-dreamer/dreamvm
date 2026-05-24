//! Unit tests for rizer-crashdump-resolver.
//!
//! Per-marker tests (Cycle, Unresolved, DepthCut) and per-shape happy-path
//! tests for each HeapEntry variant. Inputs are constructed via
//! `rizer_crashdump::from_bytes` from minimal hand-crafted dump fragments.
//!
//! Dump encoding reference: OTP erts/emulator/beam/erl_process_dump.c.
//!
//! Heap entry encoding:
//!   <hex_addr>:l<head>|<tail>      -- cons cell
//!   <hex_addr>:t<hex_arity>:<e1,e2,...>  -- tuple
//!   <hex_addr>:F<hex_len>:<text>   -- float
//!   <hex_addr>:B<text>             -- bigint
//!   <hex_addr>:Yh<hex_size>:<b64>  -- heap binary
//!   <hex_addr>:Yc<hex_ptr>:<hex_offset>:<hex_size>  -- refc binary
//!   <hex_addr>:Ys<hex_ptr>:<hex_offset>:<hex_size>  -- sub-binary
//!   <hex_addr>:Mf<size>:<keys>:<v1>,...  -- flat map
//!   <hex_addr>:P<a.b.c>            -- external pid
//!   <hex_addr>:p<n.id>             -- external port
//!   <hex_addr>:E<hex_size>:<b64>   -- external format
//!
//! Inline term values:
//!   I<decimal>    -- small int
//!   A<hex_len>:<utf8>  -- atom
//!   N             -- nil
//!   H<hex_addr>   -- heap pointer
//!   B<text>       -- bigint
//!   F<hex_len>:<text>  -- float

use rizer_crashdump::from_bytes;
use rizer_crashdump_resolver::{HeapResolver, OwnerOf, ResolveOptions, ResolvedTerm};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Minimal crashdump header that produces a parseable dump. The proc_heap
/// section and =binary sections are appended by each test.
fn dump_prefix() -> String {
    concat!(
        "=erl_crash_dump:0.5\n",
        "Mon Jan  1 00:00:00 2025\n",
        "Slogan: test crash\n",
        "System version: Erlang/OTP 28 [erts-16.2]\n",
        "Taints: \n",
        "Atoms: 3\n",
        "Calling Thread: scheduler:1\n",
        "=no_distribution\n",
        "=memory\n",
        "total: 1000\n",
        "processes: 100\n",
        "=atoms\n",
        "nonode@nohost\n",
        "test\n",
        "ok\n",
    )
    .to_string()
}

fn dump_suffix() -> &'static str {
    "=end\n"
}

fn build_dump(body: &str) -> Vec<u8> {
    format!("{}{}{}", dump_prefix(), body, dump_suffix()).into_bytes()
}

// ---------------------------------------------------------------------------
// Marker: IncompleteHeap (heap-pointer address not in addr map)
// ---------------------------------------------------------------------------

#[test]
fn incomplete_heap_when_pointer_not_in_map() {
    // A process dictionary entry that is a heap pointer to an address that
    // is not registered in the proc_heap section.
    // OTP's crashdump_viewer surfaces a missing addr-map lookup as
    // #CDVIncompleteHeap; the resolver uses IncompleteHeap.
    let body = concat!(
        "=proc_dictionary:<0.1.0>\n",
        "HDEADBEEF\n",
        "=proc:<0.1.0>\n",
        "State: Waiting\n",
        "Message queue length: 0\n",
        "Spawned as: test:go/0\n",
        "=proc_heap:<0.1.0>\n",
        // No entry at 0xDEADBEEF
    );
    let bytes = build_dump(body);
    let mut cd = from_bytes(&bytes).expect("dump should parse");
    cd.load_all_terms();
    let resolver = HeapResolver::new(&cd);

    // resolve the HeapPointer(0xDEADBEEF) directly
    let term = rizer_crashdump::TermValue::HeapPointer(0xDEAD_BEEF);
    let result = resolver.resolve(&term);
    assert_eq!(
        result,
        ResolvedTerm::IncompleteHeap { addr: 0xDEAD_BEEF },
        "pointer to unregistered address should produce IncompleteHeap"
    );
}

#[test]
fn resolve_at_unregistered_address_returns_incomplete_heap() {
    // resolve_at always returns ResolvedTerm; for unregistered addresses
    // it returns IncompleteHeap { addr } (OTP's #CDVIncompleteHeap
    // equivalent for general heap-pointer misses).
    let body = "=proc_heap:<0.1.0>\n";
    let bytes = build_dump(body);
    let mut cd = from_bytes(&bytes).expect("dump should parse");
    cd.load_all_terms();
    let resolver = HeapResolver::new(&cd);

    assert_eq!(
        resolver.resolve_at(0xABCD_1234),
        ResolvedTerm::IncompleteHeap { addr: 0xABCD_1234 },
        "resolve_at on unregistered address should return IncompleteHeap"
    );
}

// ---------------------------------------------------------------------------
// Marker: Cycle (follow_shared = false)
// ---------------------------------------------------------------------------

#[test]
fn cycle_on_second_occurrence_with_follow_shared_false() {
    // Tuple whose two elements are both pointers to the same atom.
    // With follow_shared = false, the second occurrence is Cycle.
    // 100: tuple {H200, H200}
    // 200: atom "ok"  (HeapBinary is not meaningful here, use a tuple
    //      trick: 200:t1:A2:ok to get a resolvable atom at address 200)
    let body = concat!(
        "=proc_heap:<0.1.0>\n",
        "100:t2:H200,H200\n",
        "200:t1:A2:ok\n",
    );
    let bytes = build_dump(body);
    let mut cd = from_bytes(&bytes).expect("dump should parse");
    cd.load_all_terms();

    let opts = ResolveOptions {
        follow_shared: false,
        max_depth: 64,
    };
    let resolver = HeapResolver::with_options(&cd, opts);

    let result = resolver.resolve_at(0x100);
    // Under follow_shared = false, second H200 hit produces Cycle.
    match &result {
        ResolvedTerm::Tuple(elems) if elems.len() == 2 => {
            // First element resolves normally.
            assert!(
                !matches!(&elems[0], ResolvedTerm::Cycle { .. }),
                "first occurrence should not be Cycle"
            );
            // Second element becomes Cycle.
            assert!(
                matches!(&elems[1], ResolvedTerm::Cycle { addr: 0x200 }),
                "second occurrence with follow_shared=false should be Cycle(0x200), got: {:?}",
                elems[1]
            );
        }
        other => panic!("expected Tuple(2), got: {:?}", other),
    }
}

#[test]
fn no_cycle_on_second_occurrence_with_follow_shared_true() {
    // Same setup; with follow_shared = true, both pointers materialise fully.
    let body = concat!(
        "=proc_heap:<0.1.0>\n",
        "100:t2:H200,H200\n",
        "200:t1:A2:ok\n",
    );
    let bytes = build_dump(body);
    let mut cd = from_bytes(&bytes).expect("dump should parse");
    cd.load_all_terms();

    let opts = ResolveOptions {
        follow_shared: true,
        max_depth: 64,
    };
    let resolver = HeapResolver::with_options(&cd, opts);

    let result = resolver.resolve_at(0x100);
    match &result {
        ResolvedTerm::Tuple(elems) if elems.len() == 2 => {
            assert_eq!(
                elems[0],
                ResolvedTerm::Tuple(vec![ResolvedTerm::Atom("ok".to_string())]),
                "first occurrence should materialise"
            );
            assert_eq!(
                elems[1],
                ResolvedTerm::Tuple(vec![ResolvedTerm::Atom("ok".to_string())]),
                "second occurrence with follow_shared=true should also materialise"
            );
        }
        other => panic!("expected Tuple(2), got: {:?}", other),
    }
}

// ---------------------------------------------------------------------------
// Marker: DepthCut
// ---------------------------------------------------------------------------

#[test]
fn depth_cut_at_max_depth() {
    // A chain of cons cells: 100 -> 200 -> 300 -> ...
    // With max_depth=2, the chain will be cut.
    // 100: lH200|N
    // 200: lH300|N
    // 300: lH400|N
    // 400: t1:A2:ok  (never reached)
    let body = concat!(
        "=proc_heap:<0.1.0>\n",
        "100:lH200|N\n",
        "200:lH300|N\n",
        "300:lH400|N\n",
        "400:t1:A2:ok\n",
    );
    let bytes = build_dump(body);
    let mut cd = from_bytes(&bytes).expect("dump should parse");
    cd.load_all_terms();

    let opts = ResolveOptions {
        max_depth: 2,
        follow_shared: true,
    };
    let resolver = HeapResolver::with_options(&cd, opts);

    // resolve_at enters at 0x100 (depth 0 -> 1 for the entry). The Cons entry
    // resolve_term on H200 hits depth 1 -> resolve_addr with depth=2 which is
    // >= max_depth -> DepthCut.
    let result = resolver.resolve_at(0x100);
    // We expect the chain to be cut somewhere within max_depth=2.
    fn has_depth_cut(t: &ResolvedTerm) -> bool {
        match t {
            ResolvedTerm::DepthCut { .. } => true,
            ResolvedTerm::Cons(h, t) => has_depth_cut(h) || has_depth_cut(t),
            ResolvedTerm::Tuple(elems) => elems.iter().any(has_depth_cut),
            _ => false,
        }
    }
    assert!(
        has_depth_cut(&result),
        "expected a DepthCut somewhere in the chain, got: {:?}",
        result
    );
}

// ---------------------------------------------------------------------------
// Happy-path: simple pointer chase to a tuple
// ---------------------------------------------------------------------------

#[test]
fn pointer_chase_to_tuple() {
    // proc_dictionary has H100; 100: t2:I1,I2
    let body = concat!(
        "=proc_dictionary:<0.1.0>\n",
        "H100\n",
        "=proc_heap:<0.1.0>\n",
        "100:t2:I1,I2\n",
    );
    let bytes = build_dump(body);
    let mut cd = from_bytes(&bytes).expect("dump should parse");
    cd.load_all_terms();
    let resolver = HeapResolver::new(&cd);

    let result = resolver.resolve_at(0x100);
    assert_eq!(
        result,
        ResolvedTerm::Tuple(vec![ResolvedTerm::SmallInt(1), ResolvedTerm::SmallInt(2)]),
        "should resolve to Tuple(1, 2)"
    );
}

// ---------------------------------------------------------------------------
// Happy-path: cons-list traversal
// ---------------------------------------------------------------------------

#[test]
fn cons_list_traversal() {
    // 100: lI1|H200
    // 200: lI2|N
    let body = concat!("=proc_heap:<0.1.0>\n", "100:lI1|H200\n", "200:lI2|N\n",);
    let bytes = build_dump(body);
    let mut cd = from_bytes(&bytes).expect("dump should parse");
    cd.load_all_terms();
    let resolver = HeapResolver::new(&cd);

    let result = resolver.resolve_at(0x100);
    assert_eq!(
        result,
        ResolvedTerm::Cons(
            Box::new(ResolvedTerm::SmallInt(1)),
            Box::new(ResolvedTerm::Cons(
                Box::new(ResolvedTerm::SmallInt(2)),
                Box::new(ResolvedTerm::Nil),
            )),
        ),
        "should build a cons list [1, 2]"
    );
}

// ---------------------------------------------------------------------------
// Happy-path: atom
// ---------------------------------------------------------------------------

#[test]
fn atom_in_tuple() {
    // 100: t2:A4:test,A2:ok
    let body = concat!("=proc_heap:<0.1.0>\n", "100:t2:A4:test,A2:ok\n",);
    let bytes = build_dump(body);
    let mut cd = from_bytes(&bytes).expect("dump should parse");
    cd.load_all_terms();
    let resolver = HeapResolver::new(&cd);

    let result = resolver.resolve_at(0x100);
    assert_eq!(
        result,
        ResolvedTerm::Tuple(vec![
            ResolvedTerm::Atom("test".to_string()),
            ResolvedTerm::Atom("ok".to_string()),
        ]),
        "should resolve atoms in tuple"
    );
}

// ---------------------------------------------------------------------------
// Happy-path: float
// ---------------------------------------------------------------------------

#[test]
fn float_heap_entry() {
    // 100: F8:3.14e+00   (F<hex_len>:<text>)
    let body = concat!("=proc_heap:<0.1.0>\n", "100:F8:3.14e+00\n",);
    let bytes = build_dump(body);
    let mut cd = from_bytes(&bytes).expect("dump should parse");
    cd.load_all_terms();
    let resolver = HeapResolver::new(&cd);

    let result = resolver.resolve_at(0x100);
    assert!(
        matches!(result, ResolvedTerm::Float(_)),
        "expected Float, got: {:?}",
        result
    );
}

// ---------------------------------------------------------------------------
// Happy-path: bigint
// ---------------------------------------------------------------------------

#[test]
fn bigint_heap_entry() {
    // 100: B123456789012345678901234567890
    let body = concat!(
        "=proc_heap:<0.1.0>\n",
        "100:B123456789012345678901234567890\n",
    );
    let bytes = build_dump(body);
    let mut cd = from_bytes(&bytes).expect("dump should parse");
    cd.load_all_terms();
    let resolver = HeapResolver::new(&cd);

    let result = resolver.resolve_at(0x100);
    assert!(
        matches!(&result, ResolvedTerm::BigInt(s) if s.contains("123456789012345678901234567890")),
        "expected BigInt with the large value, got: {:?}",
        result
    );
}

// ---------------------------------------------------------------------------
// Happy-path: HeapBinary
// ---------------------------------------------------------------------------

#[test]
fn heap_binary_entry() {
    // 100: Yh3:AQID   (3 bytes: 0x01 0x02 0x03 in base64: AQID)
    let body = concat!("=proc_heap:<0.1.0>\n", "100:Yh3:AQID\n",);
    let bytes = build_dump(body);
    let mut cd = from_bytes(&bytes).expect("dump should parse");
    cd.load_all_terms();
    let resolver = HeapResolver::new(&cd);

    let result = resolver.resolve_at(0x100);
    assert_eq!(
        result,
        ResolvedTerm::Binary(vec![0x01, 0x02, 0x03]),
        "expected Binary([1, 2, 3])"
    );
}

// ---------------------------------------------------------------------------
// Happy-path: RefcBinary
// ---------------------------------------------------------------------------

#[test]
fn refc_binary_resolves_via_binary_section() {
    // 100: Yc200:0:3  (ptr=0x200, offset=0, size=3)
    // =binary:200
    // 3:AQID
    let body = concat!(
        "=proc_heap:<0.1.0>\n",
        "100:Yc200:0:3\n",
        "=binary:200\n",
        "3:AQID\n",
    );
    let bytes = build_dump(body);
    let mut cd = from_bytes(&bytes).expect("dump should parse");
    cd.load_all_terms();
    let resolver = HeapResolver::new(&cd);

    let result = resolver.resolve_at(0x100);
    assert_eq!(
        result,
        ResolvedTerm::Binary(vec![0x01, 0x02, 0x03]),
        "expected Binary([1, 2, 3]) via refc binary"
    );
}

// ---------------------------------------------------------------------------
// SubBinary resolution: OTP deref_bin semantics
//
// OTP's crashdump_viewer.erl deref_bin (lines 3061-3083) resolves a SubBinary
// (Ys) ptr by:
//   1. Applying bin_addr_adj (0 for OTP >= 0.3) to get Binp.
//   2. Looking up Binp in the binary_index ETS table (keyed by =binary: section
//      addresses, which are raw Binary* pointers).
//   3. If not found: falling back to gb_trees:lookup(Binp, D) -- the heap
//      traversal dictionary keyed by raw heap-entry addresses.
//   4. If neither matches: returning {none} -> #CDVIncompleteHeap.
//
// In practice, the Ys ptr value is br_term = (Eterm)br | br_flags -- a tagged
// BEAM pointer to a BinRef struct on the heap. The binary_index is keyed by
// Binary* (the underlying backing store, from =binary: sections). The heap
// dict is keyed by untagged heap addresses. Neither table can match a tagged
// BinRef* for real OTP dumps. OTP therefore always produces #CDVIncompleteHeap
// for Ys entries, which the rizer resolver surfaces as Unresolved { addr: ptr }.
//
// Source: erl_process_dump.c dump_sub_bitstring (lines 460-490) for the
// encoder, and crashdump_viewer.erl parse_heap_term("Ys"...) + deref_bin +
// lookup_binary (lines 2927-2933, 3061-3083) for OTP's own interpretation.
// No real fixture contains a Ys entry; confirmed across all three committed
// fixtures (minimal.dump, with-distribution.dump, with-many-processes.dump).
// ---------------------------------------------------------------------------

#[test]
fn sub_binary_ptr_in_heap_map_returns_incomplete_heap() {
    // Regression: the pre-fix resolver followed Ys ptr into addr_map and
    // resolved chains (SubBinary -> HeapBinary etc). OTP's deref_bin does NOT
    // do this: it checks only the =binary: index and the heap traversal dict
    // (where entries are keyed by untagged heap addresses, not tagged Eterm
    // values). A Ys ptr is a tagged BinRef Eterm; it never matches either
    // table. The resolver must return IncompleteHeap { addr: ptr }, not Binary.
    //
    // Construct: SubBinary at 0x100 with ptr=0x300. The HeapBinary at 0x300
    // is registered in addr_map (as if it were a heap entry). The fix removes
    // the addr_map lookup so resolve returns IncompleteHeap(0x300).
    let body = concat!(
        "=proc_heap:<0.1.0>\n",
        "100:Ys300:0:3\n",
        "300:Yh3:AQID\n", // HeapBinary [1,2,3] at address 0x300
    );
    let bytes = build_dump(body);
    let mut cd = from_bytes(&bytes).expect("dump should parse");
    cd.load_all_terms();
    let resolver = HeapResolver::new(&cd);

    // OTP deref_bin outcome: Binp (=0x300) not in binary_index (=binary: table)
    // and not in gb_trees as a tagged ptr -> #CDVIncompleteHeap -> IncompleteHeap.
    let result = resolver.resolve_at(0x100);
    assert!(
        matches!(result, ResolvedTerm::IncompleteHeap { addr: 0x300 }),
        "Ys ptr into addr_map must produce IncompleteHeap(0x300) per OTP deref_bin \
         semantics (#CDVIncompleteHeap), got: {:?}",
        result
    );
}

#[test]
fn sub_binary_resolves_via_binary_section() {
    // The one case that can succeed: Ys ptr matches a =binary: section address
    // (binary_map lookup). This exercises OTP's lookup_binary_index success
    // path (deref_bin -> lookup_binary -> [{_,Start}] branch).
    //
    // 100: SubBinary ptr=0x200, offset=1, size=2
    // =binary:200 carries 4 bytes [10,20,30,40] (base64: ChQeKA==)
    // -> bytes[1..3] = [20,30]
    let body = concat!(
        "=proc_heap:<0.1.0>\n",
        "100:Ys200:1:2\n",
        "=binary:200\n",
        "4:ChQeKA==\n",
    );
    let bytes = build_dump(body);
    let mut cd = from_bytes(&bytes).expect("dump should parse");
    cd.load_all_terms();
    let resolver = HeapResolver::new(&cd);

    let result = resolver.resolve_at(0x100);
    assert_eq!(
        result,
        ResolvedTerm::Binary(vec![20, 30]),
        "Ys ptr matching a =binary: section should resolve to the sliced bytes"
    );
}

#[test]
fn sub_binary_incomplete_heap_when_no_binary_section() {
    // Ys ptr not in binary_map and not in addr_map -> IncompleteHeap.
    // This is the common real-dump outcome for all Ys entries: deref_bin
    // finds nothing in binary_index or gb_trees -> #CDVIncompleteHeap.
    let body = concat!("=proc_heap:<0.1.0>\n", "100:YsDEAD:0:1\n",);
    let bytes = build_dump(body);
    let mut cd = from_bytes(&bytes).expect("dump should parse");
    cd.load_all_terms();
    let resolver = HeapResolver::new(&cd);

    let result = resolver.resolve_at(0x100);
    assert!(
        matches!(result, ResolvedTerm::IncompleteHeap { addr: 0xDEAD }),
        "Ys with ptr not in binary_map should produce IncompleteHeap(0xDEAD) \
         (OTP's #CDVIncompleteHeap), got: {:?}",
        result
    );
}

#[test]
fn sub_binary_truncated_when_binary_section_short() {
    // Ys ptr matches =binary: section but the cited slice exceeds the data.
    // 100: Ys200:0:10 (size=0x10=16 bytes, but =binary:200 has only 3 bytes)
    let body = concat!(
        "=proc_heap:<0.1.0>\n",
        "100:Ys200:0:10\n",
        "=binary:200\n",
        "3:AQID\n",
    );
    let bytes = build_dump(body);
    let mut cd = from_bytes(&bytes).expect("dump should parse");
    cd.load_all_terms();
    let resolver = HeapResolver::new(&cd);

    let result = resolver.resolve_at(0x100);
    assert!(
        matches!(
            result,
            ResolvedTerm::Truncated {
                addr: 0x200,
                offset: 0,
                size: 0x10,
            }
        ),
        "Ys with truncated binary section should produce Truncated, got: {:?}",
        result
    );
}

// ---------------------------------------------------------------------------
// Happy-path: flat Map
// ---------------------------------------------------------------------------

#[test]
fn flat_map_resolves_key_value_pairs() {
    // Mf<hex_size>:<keys_term>:<value1,...>
    // keys_term must be an inline term (H<addr> pointer to the key tuple).
    // Real OTP always emits a H<addr> pointer for keys, never an inline tuple.
    //
    // 200: t2:A1:a,A1:b  -- the key tuple at address 0x200
    // 100: Mf2:H200:I1,I2  -- flat map with keys at 0x200, values I1 I2
    let body = concat!(
        "=proc_heap:<0.1.0>\n",
        "100:Mf2:H200:I1,I2\n",
        "200:t2:A1:a,A1:b\n",
    );
    let bytes = build_dump(body);
    let mut cd = from_bytes(&bytes).expect("dump should parse");
    cd.load_all_terms();
    let resolver = HeapResolver::new(&cd);

    // The keys tuple is at 0x200 (a Tuple(["a", "b"])).
    // The map at 0x100 has keys=H200, values=[I1, I2].
    // Our resolver resolves H200 -> Tuple(["a", "b"]), then pairs
    // with the values using zip. But the keys inline term in the
    // parsed HeapEntry::Map is TermValue::HeapPointer(0x200), and the
    // resolver's resolve_map handles Flat by resolving keys then values.
    let result = resolver.resolve_at(0x100);
    match &result {
        ResolvedTerm::Map(pairs) => {
            assert_eq!(pairs.len(), 2, "expected 2 map pairs, got: {:?}", pairs);
            // keys came from H200 -> Tuple(["a", "b"]) so after resolve,
            // pairs[0].0 = Atom("a"), pairs[0].1 = SmallInt(1).
            assert_eq!(pairs[0].0, ResolvedTerm::Atom("a".to_string()));
            assert_eq!(pairs[0].1, ResolvedTerm::SmallInt(1));
            assert_eq!(pairs[1].0, ResolvedTerm::Atom("b".to_string()));
            assert_eq!(pairs[1].1, ResolvedTerm::SmallInt(2));
        }
        other => panic!("expected Map, got: {:?}", other),
    }
}

// ---------------------------------------------------------------------------
// Non-tuple keys: IncompleteMap
// ---------------------------------------------------------------------------

#[test]
fn flat_map_with_unresolved_keys_surfaces_incomplete_map() {
    // Mf<size>:H<addr>:values -- but the keys pointer (H300) points at
    // an address with no registered entry. The previous behaviour
    // coerced this into a one-element map keyed on the failure marker; we
    // surface `IncompleteMap` so consumers can distinguish a dump-truncation
    // marker from a real `(key, value)` layout.
    //
    // Mirrors OTP's `crashdump_viewer.erl::parse_heap_term/4` for the
    // `"Mf"` tag (lines 2934-2946), which guards on `is_tuple(Keys)`
    // and propagates the non-tuple value verbatim. The unregistered addr
    // resolves to IncompleteHeap (general heap-pointer miss).
    let body = concat!("=proc_heap:<0.1.0>\n", "100:Mf2:H300:I1,I2\n");
    let bytes = build_dump(body);
    let mut cd = from_bytes(&bytes).expect("dump should parse");
    cd.load_all_terms();
    let resolver = HeapResolver::new(&cd);

    let result = resolver.resolve_at(0x100);
    match &result {
        ResolvedTerm::IncompleteMap { keys, values } => {
            assert!(
                matches!(**keys, ResolvedTerm::IncompleteHeap { addr: 0x300 }),
                "expected IncompleteHeap(0x300) keys, got: {:?}",
                keys
            );
            assert_eq!(values.len(), 2, "expected 2 partial values");
            assert_eq!(values[0], ResolvedTerm::SmallInt(1));
            assert_eq!(values[1], ResolvedTerm::SmallInt(2));
        }
        other => panic!("expected IncompleteMap, got: {:?}", other),
    }
}

#[test]
fn incomplete_map_keys_depth_cut() {
    // When the keys pointer (H200) resolves to DepthCut rather than a tuple,
    // the map must surface IncompleteMap { keys: DepthCut { addr }, values }.
    // This exercises the `other => IncompleteMap` branch of resolve_map for
    // the DepthCut case.
    //
    // Layout:
    //   100: Mf1:H200:I99   -- flat map, keys at H200, one value
    //   200: t1:H300         -- single-element tuple containing a pointer
    //   300: t1:H400         -- another hop
    //   400: t1:A2:ok        -- final value (never reached at max_depth=2)
    //
    // With max_depth=2:
    //   resolve_at(0x100) -> depth=0, enters resolve_entry for Mf
    //   resolve_map: resolves H200 with depth=0
    //     resolve_addr(200, depth=0) -> resolve_entry(Tuple([H300]), depth=1)
    //       resolve_term(H300, depth=1) -> resolve_addr(300, depth=1)
    //         resolve_entry(Tuple([H400]), depth=2)  -- depth==max_depth -> DepthCut
    //   H200 resolves to Tuple([DepthCut{400}]), which IS a tuple of len 1
    //   ... actually we need to make H200 resolve to DepthCut itself.
    //   Easiest: make H200 point directly to a chain deep enough to cut.
    //
    // Revised: use max_depth=1 and a two-hop chain at the keys address.
    //   100: Mf1:H200:I99
    //   200: t1:H300
    //   300: t1:A2:ok
    // With max_depth=1:
    //   resolve keys: resolve_addr(200, depth=0) -> depth 0+1=1 == max_depth -> DepthCut{200}
    let body = concat!(
        "=proc_heap:<0.1.0>\n",
        "100:Mf1:H200:I99\n",
        "200:t1:H300\n",
        "300:t1:A2:ok\n",
    );
    let bytes = build_dump(body);
    let mut cd = from_bytes(&bytes).expect("dump should parse");
    cd.load_all_terms();
    let opts = ResolveOptions {
        max_depth: 1,
        follow_shared: true,
    };
    let resolver = HeapResolver::with_options(&cd, opts);

    let result = resolver.resolve_at(0x100);
    match &result {
        ResolvedTerm::IncompleteMap { keys, values } => {
            assert!(
                matches!(**keys, ResolvedTerm::DepthCut { addr: 0x200 }),
                "expected DepthCut(0x200) keys, got: {:?}",
                keys
            );
            assert_eq!(values.len(), 1);
            assert_eq!(values[0], ResolvedTerm::SmallInt(99));
        }
        other => panic!(
            "expected IncompleteMap with DepthCut keys, got: {:?}",
            other
        ),
    }
}

#[test]
fn incomplete_map_keys_cycle() {
    // When the keys pointer resolves to Cycle rather than a tuple,
    // IncompleteMap { keys: Cycle { addr }, values } is produced.
    // This exercises the `other => IncompleteMap` branch for the Cycle case.
    //
    // Build a chain where H200 creates a cycle with follow_shared=false:
    //   100: Mf1:H200:I99
    //   200: t1:H200    -- tuple whose element points back to 200 (self-cycle)
    //
    // resolve_at(0x100, depth=0):
    //   resolve_map: resolve_term(H200, depth=0)
    //     resolve_addr(200, depth=0): visited={200}, resolve_entry(Tuple[H200], depth=1)
    //       resolve_term(H200, depth=1): 200 in visited -> Cycle{200}
    //   -> Tuple([Cycle{200}])   -- a tuple, len=1, matches values len=1
    //
    // With follow_shared=false the cycle is preserved across shared refs;
    // but here we need the keys term itself to be Cycle, not a tuple.
    //
    // Simplest: use a direct self-referential pointer as the keys term.
    //   100: Mf1:H200:I99
    //   200: t1:H100   -- tuple pointing back to 100 (the map entry itself)
    //
    // resolve_at(0x100): visited={100}, resolve_entry(Mf, depth=1)
    //   resolve_map: resolve_term(H200, depth=1)
    //     resolve_addr(200, depth=1): visited={100,200}, resolve_entry(Tuple[H100], depth=2)
    //       resolve_term(H100, depth=2): 100 in visited -> Cycle{100}
    //   -> Tuple([Cycle{100}]) -- len=1 matches values len=1, so this produces Map not IncompleteMap
    //
    // We need the keys term itself (the TermValue stored in MapData::Flat.keys) to resolve
    // to Cycle, which means the TermValue for keys must be a HeapPointer to an addr that
    // is in the visited set at map-resolution time. That requires the keys pointer to equal
    // the map's own address. The map entry at 0x100 gets visited before resolve_map is called.
    //
    //   100: Mf1:H100:I99   -- keys = H100, which points at itself
    //
    // resolve_at(0x100): visited={100}, resolve_entry(Mf, depth=1)
    //   resolve_map: resolve_term(H100, depth=1)
    //     resolve_addr(100, depth=1): 100 in visited -> Cycle{100}
    //   -> keys resolved to Cycle{100} (not a tuple) -> IncompleteMap
    let body = concat!("=proc_heap:<0.1.0>\n", "100:Mf1:H100:I99\n",);
    let bytes = build_dump(body);
    let mut cd = from_bytes(&bytes).expect("dump should parse");
    cd.load_all_terms();
    // follow_shared=false: second visit stays as Cycle even after pop.
    // follow_shared=true: post-order pop means the first resolution of H100
    //   itself (via resolve_addr) has already added 100 to visited before
    //   resolve_entry is called, so H100 inside the map sees it as Cycle.
    let resolver = HeapResolver::new(&cd);

    let result = resolver.resolve_at(0x100);
    match &result {
        ResolvedTerm::IncompleteMap { keys, values } => {
            assert!(
                matches!(**keys, ResolvedTerm::Cycle { addr: 0x100 }),
                "expected Cycle(0x100) keys, got: {:?}",
                keys
            );
            assert_eq!(values.len(), 1);
            assert_eq!(values[0], ResolvedTerm::SmallInt(99));
        }
        other => panic!("expected IncompleteMap with Cycle keys, got: {:?}", other),
    }
}

// ---------------------------------------------------------------------------
// Happy-path: ExternalPid
// ---------------------------------------------------------------------------

#[test]
fn external_pid_heap_entry() {
    // P<node.id.serial> -- angle brackets are part of the format.
    let body = concat!("=proc_heap:<0.1.0>\n", "100:P<0.42.0>\n",);
    let bytes = build_dump(body);
    let mut cd = from_bytes(&bytes).expect("dump should parse");
    cd.load_all_terms();
    let resolver = HeapResolver::new(&cd);

    let result = resolver.resolve_at(0x100);
    assert_eq!(
        result,
        ResolvedTerm::Pid {
            node: 0,
            id: 42,
            serial: 0,
        },
        "expected Pid(0, 42, 0)"
    );
}

// ---------------------------------------------------------------------------
// ExternalFormat: ETF-decode happy-path and malformed path
// ---------------------------------------------------------------------------

#[test]
fn external_format_heap_entry_decodes_via_etf() {
    // E<hex_size>:<b64> -- bytes captured in external-term-format. OTP's
    // crashdump_viewer calls binary_to_term/1 on these bytes (lines 2900-2904);
    // the resolver now mirrors that by calling rizer_etf::decode_with_prefix.
    //
    // 3 bytes [0x83, 0x61, 0x2A] = ETF SmallInteger(42).
    //   0x83 = version magic (131)
    //   0x61 = SMALL_INTEGER_EXT (97)
    //   0x2A = 42
    // base64("g2Eq") -- no padding, 3 bytes fit exactly in 4 chars.
    let body = concat!("=proc_heap:<0.1.0>\n", "100:E3:g2Eq\n");
    let bytes = build_dump(body);
    let mut cd = from_bytes(&bytes).expect("dump should parse");
    cd.load_all_terms();
    let resolver = HeapResolver::new(&cd);

    let result = resolver.resolve_at(0x100);
    match result {
        ResolvedTerm::ExternalFormat { decoded } => {
            assert_eq!(
                decoded,
                rizer_etf::Term::SmallInteger(42),
                "ExternalFormat should ETF-decode [0x83, 0x61, 0x2A] to SmallInteger(42)"
            );
        }
        other => panic!("expected ExternalFormat {{ decoded }}, got: {:?}", other),
    }
}

#[test]
fn external_format_heap_entry_malformed_bytes_produce_malformed_variant() {
    // E<hex_size>:<b64> -- bytes that are syntactically valid ETF magic
    // (0x83) followed by SMALL_ATOM_UTF8_EXT with a trailing spurious byte.
    // decode_with_prefix returns Err(TrailingBytes(1)) for this shape.
    // The resolver surfaces MalformedExternalFormat with the raw bytes and
    // the decode error string, rather than panicking.
    //
    // 4 bytes [0x83, 0x77, 0x00, 0x00] = b64 "g3cAAA=="
    //   0x83 = version magic
    //   0x77 = SMALL_ATOM_UTF8_EXT (119)
    //   0x00 = 0-byte atom name (empty atom "")
    //   0x00 = trailing byte that decode_with_prefix rejects
    let body = concat!("=proc_heap:<0.1.0>\n", "100:E4:g3cAAA==\n");
    let bytes = build_dump(body);
    let mut cd = from_bytes(&bytes).expect("dump should parse");
    cd.load_all_terms();
    let resolver = HeapResolver::new(&cd);

    let result = resolver.resolve_at(0x100);
    match result {
        ResolvedTerm::MalformedExternalFormat { raw_bytes, error } => {
            assert_eq!(
                raw_bytes,
                vec![0x83, 0x77, 0x00, 0x00],
                "raw_bytes should carry the original decoded bytes"
            );
            assert!(
                !error.is_empty(),
                "error string should be non-empty for the TrailingBytes failure"
            );
        }
        other => panic!(
            "expected MalformedExternalFormat for trailing-bytes shape, got: {:?}",
            other
        ),
    }
}

// ---------------------------------------------------------------------------
// Happy-path: InfoString inline term
// ---------------------------------------------------------------------------

#[test]
fn info_string_inline_term_passthrough() {
    // S<text> is an inline TermValue that the emitter writes when it cannot
    // encode a term in the normal way. It is not a HeapEntry; it appears as
    // an element of a Cons or Tuple. Use a single-element tuple so the 'S'
    // tag is the only inline term on the line (InfoString consumes the rest
    // of the line). The resolver's resolve_term branch for TermValue::InfoString
    // is a verbatim passthrough -- the diagnostic string is carried through
    // to ResolvedTerm::InfoString unchanged.
    let body = concat!(
        "=proc_heap:<0.1.0>\n",
        "100:t1:Sdump-level diagnostic: term too large to encode\n",
    );
    let bytes = build_dump(body);
    let mut cd = from_bytes(&bytes).expect("dump should parse");
    cd.load_all_terms();
    let resolver = HeapResolver::new(&cd);

    let result = resolver.resolve_at(0x100);
    assert_eq!(
        result,
        ResolvedTerm::Tuple(vec![ResolvedTerm::InfoString(
            "dump-level diagnostic: term too large to encode".to_string()
        )]),
        "InfoString element should pass through as ResolvedTerm::InfoString"
    );
}

// ---------------------------------------------------------------------------
// Sad-path: RefcBinary -> truncated binary section vs unregistered address
// ---------------------------------------------------------------------------

#[test]
fn refc_binary_truncated_produces_truncated_variant() {
    // 100: Yc200:0:10  (ptr=0x200, offset=0, size=0x10 -- the crashdump
    // textual format is hex throughout). =binary:200 carries only 3
    // decoded bytes; the cited 0x10 (16) bytes extend past the byte span.
    // The pointer chase succeeds (0x200 is registered), but the slice
    // it points into is incomplete. This is the truncation shape and
    // must surface as `Truncated`, not `Unresolved` -- the two markers
    // carry different operational meaning and were previously collapsed
    // onto the same variant.
    let body = concat!(
        "=proc_heap:<0.1.0>\n",
        "100:Yc200:0:10\n",
        "=binary:200\n",
        "3:AQID\n",
    );
    let bytes = build_dump(body);
    let mut cd = from_bytes(&bytes).expect("dump should parse");
    cd.load_all_terms();
    let resolver = HeapResolver::new(&cd);

    let result = resolver.resolve_at(0x100);
    assert!(
        matches!(
            result,
            ResolvedTerm::Truncated {
                addr: 0x200,
                offset: 0,
                size: 0x10,
            }
        ),
        "truncated refc binary should produce Truncated{{addr:0x200,offset:0,size:0x10}}, got: {result:?}"
    );
}

#[test]
fn refc_binary_unregistered_ptr_produces_nonexisting_binary() {
    // 100: Yc200:0:10  (ptr=0x200, offset=0, size=0x10)
    // No =binary:200 section is emitted at all. The Yc pointer chase fails
    // at the binary_map lookup; this is the "=binary: section was never
    // registered" shape. OTP renders this as #CDVNonexistingBinary
    // (parse_heap_term Yc clause lines 2909-2926); the resolver surfaces
    // it as NonexistingBinary, distinct from Truncated (registered but short)
    // and IncompleteHeap (Ys deref failure or general addr-map miss).
    let body = concat!("=proc_heap:<0.1.0>\n", "100:Yc200:0:10\n");
    let bytes = build_dump(body);
    let mut cd = from_bytes(&bytes).expect("dump should parse");
    cd.load_all_terms();
    let resolver = HeapResolver::new(&cd);

    let result = resolver.resolve_at(0x100);
    assert!(
        matches!(result, ResolvedTerm::NonexistingBinary { addr: 0x200 }),
        "unregistered Yc binary ptr should produce NonexistingBinary{{addr:0x200}}, got: {result:?}"
    );
}

// ---------------------------------------------------------------------------
// Happy-path: ExternalPort
// ---------------------------------------------------------------------------

#[test]
fn external_port_heap_entry() {
    // p<node.id> -- angle brackets are part of the format.
    let body = concat!("=proc_heap:<0.1.0>\n", "100:p<0.1>\n",);
    let bytes = build_dump(body);
    let mut cd = from_bytes(&bytes).expect("dump should parse");
    cd.load_all_terms();
    let resolver = HeapResolver::new(&cd);

    let result = resolver.resolve_at(0x100);
    assert_eq!(
        result,
        ResolvedTerm::Port { node: 0, id: 1 },
        "expected Port(0, 1)"
    );
}

// ---------------------------------------------------------------------------
// Happy-path: multi-process same atom from two processes
// ---------------------------------------------------------------------------

#[test]
fn same_atom_referenced_from_two_processes() {
    // Two processes each have a heap tuple containing an atom "test".
    // Both should resolve independently.
    let body = concat!(
        "=proc_heap:<0.1.0>\n",
        "100:t1:A4:test\n",
        "=proc_heap:<0.2.0>\n",
        "200:t1:A4:test\n",
    );
    let bytes = build_dump(body);
    let mut cd = from_bytes(&bytes).expect("dump should parse");
    cd.load_all_terms();
    let resolver = HeapResolver::new(&cd);

    let r1 = resolver.resolve_at(0x100);
    let r2 = resolver.resolve_at(0x200);

    assert_eq!(
        r1,
        ResolvedTerm::Tuple(vec![ResolvedTerm::Atom("test".to_string())])
    );
    assert_eq!(
        r2,
        ResolvedTerm::Tuple(vec![ResolvedTerm::Atom("test".to_string())])
    );
}

// ---------------------------------------------------------------------------
// owner_of
// ---------------------------------------------------------------------------

#[test]
fn owner_of_returns_correct_pid() {
    let body = concat!("=proc_heap:<0.1.0>\n", "100:t1:I42\n",);
    let bytes = build_dump(body);
    let mut cd = from_bytes(&bytes).expect("dump should parse");
    cd.load_all_terms();
    let resolver = HeapResolver::new(&cd);

    // id=1, serial=0 -- check that the pid id field matches the section tag.
    match resolver.owner_of(0x100) {
        OwnerOf::Process(pid) => {
            assert_eq!(pid.id(), 1, "owner pid id should be 1 (from <0.1.0>)");
        }
        other => panic!("expected OwnerOf::Process, got {:?}", other),
    }
}

#[test]
fn owner_of_literal_returns_literal() {
    // Put an entry in the =literals section.
    let body = concat!("=literals\n", "100:t1:I7\n",);
    let bytes = build_dump(body);
    let mut cd = from_bytes(&bytes).expect("dump should parse");
    cd.load_all_terms();
    let resolver = HeapResolver::new(&cd);

    assert_eq!(
        resolver.owner_of(0x100),
        OwnerOf::Literal,
        "literal-area address should return OwnerOf::Literal"
    );
}

#[test]
fn owner_of_unregistered_returns_not_registered() {
    let body = "=proc_heap:<0.1.0>\n";
    let bytes = build_dump(body);
    let mut cd = from_bytes(&bytes).expect("dump should parse");
    cd.load_all_terms();
    let resolver = HeapResolver::new(&cd);

    assert_eq!(
        resolver.owner_of(0xDEAD_BEEF),
        OwnerOf::NotRegistered,
        "unregistered address should return OwnerOf::NotRegistered"
    );
}

// ---------------------------------------------------------------------------
// iter_addresses
// ---------------------------------------------------------------------------

#[test]
fn iter_addresses_covers_heap_and_literals() {
    let body = concat!(
        "=proc_heap:<0.1.0>\n",
        "100:t1:I1\n",
        "200:t1:I2\n",
        "=literals\n",
        "300:t1:I3\n",
    );
    let bytes = build_dump(body);
    let mut cd = from_bytes(&bytes).expect("dump should parse");
    cd.load_all_terms();
    let resolver = HeapResolver::new(&cd);

    let mut addrs: Vec<u64> = resolver.iter_addresses().map(|(a, _)| a).collect();
    addrs.sort();
    assert_eq!(
        addrs,
        vec![0x100, 0x200, 0x300],
        "expected all three addresses"
    );
}

// ---------------------------------------------------------------------------
// Nil and inline SmallInt via resolve (not resolve_at)
// ---------------------------------------------------------------------------

#[test]
fn resolve_nil_term_value() {
    let body = "=proc_heap:<0.1.0>\n";
    let bytes = build_dump(body);
    let mut cd = from_bytes(&bytes).expect("dump should parse");
    cd.load_all_terms();
    let resolver = HeapResolver::new(&cd);

    let result = resolver.resolve(&rizer_crashdump::TermValue::Nil);
    assert_eq!(result, ResolvedTerm::Nil);
}

#[test]
fn resolve_small_int_term_value() {
    let body = "=proc_heap:<0.1.0>\n";
    let bytes = build_dump(body);
    let mut cd = from_bytes(&bytes).expect("dump should parse");
    cd.load_all_terms();
    let resolver = HeapResolver::new(&cd);

    let result = resolver.resolve(&rizer_crashdump::TermValue::SmallInt(42));
    assert_eq!(result, ResolvedTerm::SmallInt(42));
}

// ---------------------------------------------------------------------------
// size mismatch in flat map (keys tuple shorter than value count)
// ---------------------------------------------------------------------------

/// When the `keys` tuple resolves to fewer elements than the `values` vec,
/// the old `.zip()` would silently truncate and produce a short Map with no
/// signal that data was lost. The correct behaviour is to surface
/// `IncompleteMap` so the consumer knows something is wrong.
///
/// Construct: size=3, keys tuple has 2 elements (H200 -> {a,b}), values has 3.
#[test]
fn flat_map_keys_shorter_than_values_surfaces_incomplete_map() {
    // 200: t2:A1:a,A1:b  -- keys tuple with only 2 elements
    // 100: Mf3:H200:I1,I2,I3  -- map declares size=3 but keys tuple has 2
    let body = concat!(
        "=proc_heap:<0.1.0>\n",
        "100:Mf3:H200:I1,I2,I3\n",
        "200:t2:A1:a,A1:b\n",
    );
    let bytes = build_dump(body);
    let mut cd = from_bytes(&bytes).expect("dump should parse");
    cd.load_all_terms();
    let resolver = HeapResolver::new(&cd);

    let result = resolver.resolve_at(0x100);
    match &result {
        ResolvedTerm::IncompleteMap { keys, values } => {
            // The keys resolved to a tuple -- carry it so the consumer
            // can see partial information.
            assert!(
                matches!(**keys, ResolvedTerm::Tuple(ref elems) if elems.len() == 2),
                "expected Tuple(2) in IncompleteMap keys, got: {:?}",
                keys
            );
            assert_eq!(
                values.len(),
                3,
                "all three values should be preserved in IncompleteMap"
            );
        }
        ResolvedTerm::Map(pairs) => panic!(
            "size mismatch must not silently truncate to Map({}): {:?}",
            pairs.len(),
            pairs
        ),
        other => panic!("expected IncompleteMap, got: {:?}", other),
    }
}

// ---------------------------------------------------------------------------
// Hash-map trie nodes (MapData::HashHead and MapData::HashNode)
// ---------------------------------------------------------------------------

#[test]
fn resolve_hashmap_head_surfaces_as_hash_map_node() {
    // Mh<hex_size>:<hex_arity>:<elements> per erl_process_dump.c.
    // Faithful trie reconstruction is deferred (see scope doc); the resolver
    // surfaces a typed HashMapNode marker so consumers can distinguish a
    // hash-map node from a tuple. Regression net for that contract.
    let body = concat!("=proc_heap:<0.1.0>\n", "100:Mh4:2:A3:key,I1\n");
    let bytes = build_dump(body);
    let mut cd = from_bytes(&bytes).expect("dump should parse");
    cd.load_all_terms();
    let resolver = HeapResolver::new(&cd);

    let result = resolver.resolve_at(0x100);
    match result {
        ResolvedTerm::HashMapNode { elements } => {
            assert_eq!(elements.len(), 2, "two elements in this fixture");
            assert_eq!(elements[0], ResolvedTerm::Atom("key".to_string()));
            assert_eq!(elements[1], ResolvedTerm::SmallInt(1));
        }
        other => panic!(
            "expected HashMapNode, got {:?} -- a regression to Tuple would lose \
             the hash-map-vs-tuple distinction",
            other
        ),
    }
}

#[test]
fn resolve_hashmap_node_surfaces_as_hash_map_node() {
    let body = concat!("=proc_heap:<0.1.0>\n", "200:Mn2:A3:foo,I99\n");
    let bytes = build_dump(body);
    let mut cd = from_bytes(&bytes).expect("dump should parse");
    cd.load_all_terms();
    let resolver = HeapResolver::new(&cd);

    let result = resolver.resolve_at(0x200);
    match result {
        ResolvedTerm::HashMapNode { elements } => {
            assert_eq!(elements.len(), 2);
            assert_eq!(elements[0], ResolvedTerm::Atom("foo".to_string()));
            assert_eq!(elements[1], ResolvedTerm::SmallInt(99));
        }
        other => panic!("expected HashMapNode, got {:?}", other),
    }
}
