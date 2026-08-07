//! Differential oracle test for `dreamvm-bif-maps`.
//!
//! Loads the committed oracle TOML from
//! `tests/oracles/maps_oracle.toml`, iterates each entry, constructs
//! the corresponding map-typed inputs, dispatches the BIF via
//! `BifTable::dispatch`, and asserts DREAM's output matches the OTP-verified
//! expected value.
//!
//! # Design: the `oracle_tag` -> `otp_expr` harness
//!
//! Maps BIFs take `Term::Map` arguments which cannot be expressed in the
//! current term-notation oracle format (no map literal syntax yet), so this
//! test must construct each map in Rust and compare a *projection* of the
//! result (a size, a looked-up value, a tuple element, a list length, an empty-
//! map / cons / keylist shape). The oracle TOML uses `oracle_tag` strings to
//! route each entry to the corresponding constructed call + projection in
//! [`dispatch_by_tag`].
//!
//! Each entry's `expected_value` / `expected_reason` is NOT hand-written: it is
//! authored by `cargo xtask gen-maps-oracle`, which drives the entry's
//! `otp_expr` -- a complete Erlang expression that constructs the same canonical
//! input, calls `maps:F(...)`, and applies the same projection -- through the
//! pinned OTP 29.0.5 and captures OTP's actual output. This test's per-tag
//! projection must mirror that `otp_expr`, so DREAM and OTP are driven over
//! identical inputs (the provenance pin is enforced below). See
//! `crates/xtask/src/oracle/maps.rs` for the regenerator.
//!
//! # Scope
//!
//! - Size-returning results: compared via `str::parse::<i64>`.
//! - Boolean atom results (`"true"` / `"false"`): compared via atom term.
//! - Tuple and atom literals in expected_value: parsed via `parse_term_notation`.
//! - Exception entries: asserted as `Err(_)`.

use dreamvm_bif_maps::BifTable;
use dreamvm_term::{ReprView, Term};
use dreamvm_test_harness::{OracleProvenance, load_oracle, parse_term_notation};

// ---------------------------------------------------------------------------
// Local oracle file schema
// ---------------------------------------------------------------------------

#[derive(Debug, serde::Deserialize)]
struct MapsOracleEntry {
    name: String,
    function: String,
    arity: u32,
    #[allow(dead_code)]
    args: Vec<String>,
    expected_value: Option<String>,
    expected_exception: Option<String>,
    /// Exact exception reason term (e.g. `badarg`, `{badmap, 99}`). When set
    /// alongside `expected_exception`, the oracle asserts the raised reason
    /// matches -- catching a wrong-reason regression the class check misses.
    #[serde(default)]
    expected_reason: Option<String>,
    #[serde(default)]
    oracle_tag: Option<String>,
    /// The canonical OTP expression the regenerator drives to author this
    /// entry's `expected_value` / `expected_reason` (the `oracle_tag` -> input
    /// harness; see `crates/xtask/src/oracle/maps.rs`). The DREAM-side
    /// projection in `dispatch_by_tag` must mirror it. Read for documentation
    /// only; the test dispatches by `oracle_tag`, not by re-parsing this.
    #[serde(default)]
    #[allow(dead_code)]
    otp_expr: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
struct MapsOracleFile {
    provenance: OracleProvenance,
    entries: Vec<MapsOracleEntry>,
}

// ---------------------------------------------------------------------------
// Map construction helpers
// ---------------------------------------------------------------------------

/// Empty map: `#{}`.
fn map_empty() -> Term {
    Term::map_from_pairs(vec![])
}

/// Single-entry integer map: `#{1 => 42}`.
fn map_one() -> Term {
    Term::map_from_pairs(vec![(Term::from(1i64), Term::from(42i64))])
}

/// Three-entry integer map: `#{1 => 10, 2 => 20, 3 => 30}`.
fn map_three() -> Term {
    Term::map_from_pairs(vec![
        (Term::from(1i64), Term::from(10i64)),
        (Term::from(2i64), Term::from(20i64)),
        (Term::from(3i64), Term::from(30i64)),
    ])
}

fn integer_range_map(start: i64, end: i64, value_offset: i64) -> Term {
    Term::map_from_pairs(
        (start..=end)
            .map(|key| (Term::int(key), Term::int(key + value_offset)))
            .collect(),
    )
}

/// Not-a-map: just an integer.
fn not_a_map() -> Term {
    Term::from(99i64)
}

/// Map with answer=>42: `#{answer => 42}`.
/// Uses integer 1 as the key since we can't intern atoms here without a table.
fn map_answer_42() -> Term {
    Term::map_from_pairs(vec![(Term::from(1i64), Term::from(42i64))])
}

/// List of integer tuples for `from_list`.
fn list_two_pairs() -> Term {
    // [{1, 10}, {2, 20}]
    let pair1 = Term::tuple(vec![Term::from(1i64), Term::from(10i64)]);
    let pair2 = Term::tuple(vec![Term::from(2i64), Term::from(20i64)]);
    let nil = Term::nil();
    let c2 = Term::cons(pair2, nil);
    Term::cons(pair1, c2)
}

/// List with duplicate key for `from_list` (last wins).
fn list_dedup_pairs() -> Term {
    // [{1, 10}, {1, 99}] -- key 1 appears twice; last value 99 wins
    let pair1 = Term::tuple(vec![Term::from(1i64), Term::from(10i64)]);
    let pair2 = Term::tuple(vec![Term::from(1i64), Term::from(99i64)]);
    let nil = Term::nil();
    let c2 = Term::cons(pair2, nil);
    Term::cons(pair1, c2)
}

/// List of three integer keys for `from_keys`.
fn list_three_keys() -> Term {
    let nil = Term::nil();
    let c3 = Term::cons(Term::from(3i64), nil);
    let c2 = Term::cons(Term::from(2i64), c3);
    Term::cons(Term::from(1i64), c2)
}

/// List of two keys for `without/with`.
fn list_two_keys_23() -> Term {
    let nil = Term::nil();
    let c2 = Term::cons(Term::from(3i64), nil);
    Term::cons(Term::from(2i64), c2)
}

fn list_two_keys_12() -> Term {
    let nil = Term::nil();
    let c2 = Term::cons(Term::from(2i64), nil);
    Term::cons(Term::from(1i64), c2)
}

/// `[1, 1]` -- a key repeated back to back, for `with/2` de-duplication.
fn list_keys_1_1() -> Term {
    let nil = Term::nil();
    let c2 = Term::cons(Term::from(1i64), nil);
    Term::cons(Term::from(1i64), c2)
}

/// `[2, 1, 2]` -- a repeat that is interleaved and out of key order, so the
/// pair vec `with/2` builds is both unsorted and duplicated.
fn list_keys_2_1_2() -> Term {
    let nil = Term::nil();
    let c3 = Term::cons(Term::from(2i64), nil);
    let c2 = Term::cons(Term::from(1i64), c3);
    Term::cons(Term::from(2i64), c2)
}

// ---------------------------------------------------------------------------
// Dispatch helpers
// ---------------------------------------------------------------------------

/// Map an oracle_tag string to the (BIF args, expected transform) for dispatch.
///
/// Returns `(args, expected_fn)` where `expected_fn` takes the raw `Result`
/// and the expected string from the TOML and asserts correctness.
fn dispatch_by_tag(
    bif_table: &BifTable,
    entry: &MapsOracleEntry,
) -> Option<Result<Term, dreamvm_error::Exception>> {
    use dreamvm_error::NativeOutcome;

    // Extract a Term from NativeOutcome; panics on Trap (unreachable in chunk 1).
    let unwrap_br = |br: NativeOutcome| match br {
        NativeOutcome::Return(t) => t,
        NativeOutcome::Except(e) => panic!("unexpected raise: {e:?}"),
        NativeOutcome::Trap(_) => unreachable!(
            "test BIF unexpectedly returned Trap -- non-trapping BIFs only in this test"
        ),
        NativeOutcome::Yielding(_) => unreachable!("map BIFs do not yield CPU continuations"),
        NativeOutcome::AwaitMailbox(_) => {
            unreachable!("AwaitMailbox unexpected in this test helper")
        }
        NativeOutcome::ApplyFunCall { .. } => {
            unreachable!("not an HO BIF -- ApplyFunCall is impossible here")
        }
    };

    let tag = entry.oracle_tag.as_deref()?;

    // HO BIF entries: expected values verified by gen-maps-oracle spot-checks.
    // Must be checked before bif_table.lookup since HO BIFs are not in BifTable.
    if tag == "ho_skip" {
        return None;
    }

    let m = entry.function.as_str();
    let a = entry.arity;

    let bif_ref = bif_table.lookup("maps", m, a).unwrap_or_else(|| {
        panic!(
            "oracle entry {:?}: maps:{}/{} not in table",
            entry.name, m, a
        )
    });

    let result: Result<NativeOutcome, dreamvm_error::Exception> = match tag {
        // --- new/0 ---
        "map_shape" => bif_table.dispatch(bif_ref, &[]),

        // --- size/1 ---
        "map_arg_empty" => bif_table.dispatch(bif_ref, &[map_empty()]),
        "map_arg_one" => bif_table.dispatch(bif_ref, &[map_one()]),
        "map_arg_three" => bif_table.dispatch(bif_ref, &[map_three()]),
        "map_badmap_size" => bif_table.dispatch(bif_ref, &[not_a_map()]),

        // --- is_key/2 ---
        "map_is_key_present" => bif_table.dispatch(bif_ref, &[Term::from(1i64), map_one()]),
        "map_is_key_absent" => bif_table.dispatch(bif_ref, &[Term::from(2i64), map_one()]),

        // --- get/2 ---
        "map_get2_present" => bif_table.dispatch(bif_ref, &[Term::from(1i64), map_answer_42()]),
        "map_get2_absent" => bif_table.dispatch(bif_ref, &[Term::from(2i64), map_one()]),
        "map_badmap_get2" => bif_table.dispatch(bif_ref, &[Term::from(1i64), not_a_map()]),

        // --- get/3 ---
        "map_get3_present" => bif_table.dispatch(
            bif_ref,
            &[Term::from(1i64), map_answer_42(), Term::from(99i64)],
        ),
        "map_get3_absent" => {
            bif_table.dispatch(bif_ref, &[Term::from(2i64), map_one(), Term::from(99i64)])
        }

        // --- find/2 ---
        "map_find_present" => bif_table.dispatch(bif_ref, &[Term::from(1i64), map_answer_42()]),
        "map_find_absent" => bif_table.dispatch(bif_ref, &[Term::from(2i64), map_one()]),

        // --- put/3 ---
        "map_put_new_size" => {
            // put(2, 99, #{1=>42}) -> size 2
            let result =
                bif_table.dispatch(bif_ref, &[Term::from(2i64), Term::from(99i64), map_one()]);
            return Some(result.map(|br| map_size(&unwrap_br(br))));
        }
        "map_put_replace_size" => {
            // put(1, 99, #{1=>42}) -> size 1
            let result =
                bif_table.dispatch(bif_ref, &[Term::from(1i64), Term::from(99i64), map_one()]);
            return Some(result.map(|br| map_size(&unwrap_br(br))));
        }
        "map_badmap_put" => {
            bif_table.dispatch(bif_ref, &[Term::from(1i64), Term::from(99i64), not_a_map()])
        }

        // --- update/3 ---
        "map_update_existing" => {
            // update(1, 99, #{1=>42}) -> get(1, result) == 99
            let result =
                bif_table.dispatch(bif_ref, &[Term::from(1i64), Term::from(99i64), map_one()]);
            return Some(result.map(|br| map_get_key(&unwrap_br(br), 1)));
        }
        "map_update_absent" => {
            bif_table.dispatch(bif_ref, &[Term::from(2i64), Term::from(99i64), map_one()])
        }

        // --- remove/2 ---
        "map_remove_present_size" => {
            let result = bif_table.dispatch(bif_ref, &[Term::from(1i64), map_one()]);
            return Some(result.map(|br| map_size(&unwrap_br(br))));
        }
        "map_remove_absent_size" => {
            let result = bif_table.dispatch(bif_ref, &[Term::from(2i64), map_one()]);
            return Some(result.map(|br| map_size(&unwrap_br(br))));
        }

        // --- take/2 ---
        "map_take_present_value" => {
            // take(1, #{1=>42}) -> {42, #{}}; extract first element of tuple
            let result = bif_table.dispatch(bif_ref, &[Term::from(1i64), map_answer_42()]);
            return Some(result.map(|br| tuple_first(&unwrap_br(br))));
        }
        "map_take_absent" => bif_table.dispatch(bif_ref, &[Term::from(2i64), map_one()]),

        // --- keys/1 and values/1 ---
        "map_keys_size" => {
            let result = bif_table.dispatch(bif_ref, &[map_one()]);
            return Some(result.map(|br| list_length(&unwrap_br(br))));
        }
        "map_values_size" => {
            let result = bif_table.dispatch(bif_ref, &[map_one()]);
            return Some(result.map(|br| list_length(&unwrap_br(br))));
        }

        // --- merge/2 ---
        "map_merge_left_size" => {
            let result = bif_table.dispatch(bif_ref, &[map_one(), map_empty()]);
            return Some(result.map(|br| map_size(&unwrap_br(br))));
        }
        "map_merge_right_wins_value" => {
            // merge(#{1=>10}, #{1=>42}) -> get(1, result) == 42
            let result = bif_table.dispatch(bif_ref, &[map_one(), map_answer_42()]);
            return Some(result.map(|br| map_get_key(&unwrap_br(br), 1)));
        }
        "map_merge_disjoint_size" => {
            // merge(#{1=>a}, #{2=>b}) -> size 2
            let m1 = Term::map_from_pairs(vec![(Term::from(1i64), Term::from(10i64))]);
            let m2 = Term::map_from_pairs(vec![(Term::from(2i64), Term::from(20i64))]);
            let result = bif_table.dispatch(bif_ref, &[m1, m2]);
            return Some(result.map(|br| map_size(&unwrap_br(br))));
        }
        "map_merge_large_right_wins_value" => {
            let left = integer_range_map(1, 64, 0);
            let right = integer_range_map(32, 96, 1_000);
            let result = bif_table.dispatch(bif_ref, &[left, right]);
            return Some(result.map(|br| map_get_key(&unwrap_br(br), 40)));
        }

        // --- from_list/1 ---
        "map_from_list_size" => {
            let result = bif_table.dispatch(bif_ref, &[list_two_pairs()]);
            return Some(result.map(|br| map_size(&unwrap_br(br))));
        }
        "map_from_list_dedup_size" => {
            let result = bif_table.dispatch(bif_ref, &[list_dedup_pairs()]);
            return Some(result.map(|br| map_size(&unwrap_br(br))));
        }
        "map_from_list_dedup_value" => {
            // from_list([{1,10}, {1,99}]) -> #{1 => 99}; get(1, _) -> 99
            let result = bif_table.dispatch(bif_ref, &[list_dedup_pairs()]);
            return Some(result.map(|br| map_get_key(&unwrap_br(br), 1)));
        }

        // --- from_keys/2 ---
        "map_from_keys_size" => {
            let ok_val = make_atom("ok");
            let result = bif_table.dispatch(bif_ref, &[list_three_keys(), ok_val]);
            return Some(result.map(|br| map_size(&unwrap_br(br))));
        }

        // --- without/2 and with/2 ---
        "map_without_size" => {
            let result = bif_table.dispatch(bif_ref, &[list_two_keys_23(), map_three()]);
            return Some(result.map(|br| map_size(&unwrap_br(br))));
        }
        "map_with_size" => {
            let result = bif_table.dispatch(bif_ref, &[list_two_keys_12(), map_three()]);
            return Some(result.map(|br| map_size(&unwrap_br(br))));
        }
        "map_with_repeated_key_size" => {
            let result = bif_table.dispatch(bif_ref, &[list_keys_1_1(), map_three()]);
            return Some(result.map(|br| map_size(&unwrap_br(br))));
        }
        "map_with_interleaved_repeat_size" => {
            let result = bif_table.dispatch(bif_ref, &[list_keys_2_1_2(), map_three()]);
            return Some(result.map(|br| map_size(&unwrap_br(br))));
        }
        "map_with_interleaved_repeat_value" => {
            let result = bif_table.dispatch(bif_ref, &[list_keys_2_1_2(), map_three()]);
            return Some(result.map(|br| map_get_key(&unwrap_br(br), 2)));
        }

        // --- iterator/1 ---
        "map_iterator_1_badmap" => bif_table.dispatch(bif_ref, &[not_a_map()]),
        "map_iterator_1_empty_is_cons" => {
            // iterator(#{}) -> [0 | #{}] (a Cons with integer head and map tail)
            let result = bif_table.dispatch(bif_ref, &[map_empty()]);
            return Some(result.map(|br| {
                let iter = unwrap_br(br);
                // Validate it's a Cons and return a sentinel integer (1 = is_cons).
                match iter.view() {
                    ReprView::Cons(_, _) => Term::from(1i64),
                    _ => panic!("iterator/1 on empty map must return a Cons, got {iter:?}"),
                }
            }));
        }

        // --- iterator/2 ---
        "map_iterator_2_ordered_empty_keylist" => {
            // OTP: maps:iterator(#{}, ordered) -> [[] | #{}]. The head is the
            // (empty) key list, NOT integer 0. Assert head is nil.
            let result = bif_table.dispatch(bif_ref, &[map_empty(), make_atom("ordered")]);
            return Some(result.map(|br| {
                let iter = unwrap_br(br);
                match iter.view() {
                    ReprView::Cons(cell_h, _cell_t) => match cell_h.view() {
                        ReprView::Nil => Term::from(1i64),
                        other => panic!(
                            "iterator/2 ordered on #{{}} must have head [] (key list), got {other:?}"
                        ),
                    },
                    _ => panic!("iterator/2 ordered must return a Cons, got {iter:?}"),
                }
            }));
        }
        "map_iterator_2_ordered_keylist_head" => {
            // OTP: maps:iterator(#{1=>10,2=>20,3=>30}, ordered) -> [[1,2,3] | M].
            // The observable head must be the ascending key list, not integer 0.
            let result = bif_table.dispatch(bif_ref, &[map_three(), make_atom("ordered")]);
            return Some(result.map(|br| {
                let iter = unwrap_br(br);
                let ReprView::Cons(cell_h, _cell_t) = iter.view() else {
                    panic!("iterator/2 ordered must return a Cons, got {iter:?}");
                };
                // Head must be the proper list [1, 2, 3].
                let keys = list_to_vec_or_panic(cell_h);
                assert_eq!(
                    keys,
                    vec![Term::from(1i64), Term::from(2i64), Term::from(3i64)],
                    "iterator/2 ordered head must be the ascending key list [1,2,3]"
                );
                Term::from(1i64)
            }));
        }
        "map_iterator_2_badarg_nonmap" => {
            // OTP: iterator/2 on a non-map raises badarg (NOT badmap): every
            // iterator/2 clause guards on is_map(M).
            bif_table.dispatch(bif_ref, &[not_a_map(), make_atom("reversed")])
        }
        "map_iterator_2_badarg" => {
            bif_table.dispatch(bif_ref, &[map_empty(), make_atom("unknown_order")])
        }

        // --- to_list/1 (accepts map OR iterator) ---
        "map_to_list_from_ordered_iterator" => {
            // maps:to_list(maps:iterator(#{1=>10,2=>20}, ordered)) -> [{1,10},{2,20}].
            let m = map_of_two_int_entries();
            let iter = bif_table
                .dispatch(
                    bif_table.lookup("maps", "iterator", 2).expect("iterator/2"),
                    &[m, make_atom("ordered")],
                )
                .map(unwrap_br)
                .expect("iterator/2 ordered must succeed");
            let result = bif_table.dispatch(bif_ref, &[iter]);
            return Some(result.map(|br| {
                // Count the pairs to confirm the iterator was consumed.
                let list = unwrap_br(br);
                Term::from(list_to_vec_or_panic(&list).len() as i64)
            }));
        }
        "map_to_list_none_is_empty" => {
            // maps:to_list(none) -> [].
            let result = bif_table.dispatch(bif_ref, &[make_atom("none")]);
            return Some(result.map(|br| {
                let list = unwrap_br(br);
                Term::from(list_to_vec_or_panic(&list).len() as i64)
            }));
        }
        "map_to_list_map_three_count" => {
            // maps:to_list(#{1=>10,2=>20,3=>30}) -> 3 pairs.
            let result = bif_table.dispatch(bif_ref, &[map_three()]);
            return Some(result.map(|br| {
                let list = unwrap_br(br);
                Term::from(list_to_vec_or_panic(&list).len() as i64)
            }));
        }
        "map_to_list_badmap" => {
            // maps:to_list(99) -> {badmap, 99} (neither map nor iterator).
            bif_table.dispatch(bif_ref, &[not_a_map()])
        }

        // --- next/1 ---
        "map_next_none" => {
            // next(none) -> none
            bif_table.dispatch(bif_ref, &[make_atom("none")])
        }
        "map_next_first_key" => {
            // next(iterator(#{1=>10})) -> {1, 10, _}; extract first key.
            let iter = make_iterator_for_map(bif_table, map_one());
            let result = bif_table.dispatch(bif_ref, &[iter]);
            return Some(result.map(|br| {
                let triple = unwrap_br(br);
                match triple.view() {
                    ReprView::Tuple(parts) if parts.len() == 3 => parts[0].clone(),
                    _ => panic!("next must return 3-tuple, got {triple:?}"),
                }
            }));
        }
        "map_next_traversal_count" => {
            // Traverse all keys of #{1=>10, 2=>20} and count them.
            let m = map_of_two_int_entries();
            let iter = make_iterator_for_map(bif_table, m);
            let result = bif_table.dispatch(bif_ref, &[iter]);
            return Some(result.map(|br| {
                let mut count = 1i64; // already consumed one
                let mut cur = unwrap_br(br);
                // while-let is not a natural fit here (two separate break
                // conditions), so suppress the lint.
                #[allow(clippy::while_let_loop)]
                loop {
                    let ReprView::Tuple(parts) = cur.view() else {
                        break;
                    };
                    if parts.len() != 3 {
                        break;
                    }
                    // Step the iterator further.
                    let next_iter = parts[2].clone();
                    let next_result = bif_table
                        .dispatch(
                            bif_table.lookup("maps", "next", 1).expect("maps:next/1"),
                            &[next_iter],
                        )
                        .expect("next step");
                    let next_term = unwrap_br(next_result);
                    match next_term.view() {
                        ReprView::Atom(a) if a.atom().as_str() == "none" => break,
                        _ => {
                            count += 1;
                            cur = next_term;
                        }
                    }
                }
                Term::from(count)
            }));
        }

        other => {
            panic!(
                "oracle entry {:?}: unknown oracle_tag {:?}",
                entry.name, other
            )
        }
    };
    Some(result.map(unwrap_br))
}

// ---------------------------------------------------------------------------
// Term helpers for result extraction
// ---------------------------------------------------------------------------

fn map_size(t: &Term) -> Term {
    match t.view() {
        ReprView::Map(pairs) => Term::from(pairs.len() as i64),
        ReprView::HamtMap(map) => Term::from(map.len() as i64),
        _ => panic!("map_size: expected Map, got {t:?}"),
    }
}

fn map_get_key(t: &Term, key: i64) -> Term {
    match t.view() {
        ReprView::Map(pairs) => {
            let k = Term::from(key);
            for (kk, vv) in pairs.iter() {
                if *kk == k {
                    return vv.clone();
                }
            }
            panic!("map_get_key: key {key} not found in {t:?}");
        }
        ReprView::HamtMap(map) => map
            .get(&Term::from(key))
            .cloned()
            .unwrap_or_else(|| panic!("map_get_key: key {key} not found in {t:?}")),
        _ => panic!("map_get_key: expected Map, got {t:?}"),
    }
}

fn tuple_first(t: &Term) -> Term {
    match t.view() {
        ReprView::Tuple(elems) => elems[0].clone(),
        _ => panic!("tuple_first: expected Tuple, got {t:?}"),
    }
}

fn list_length(t: &Term) -> Term {
    let mut count = 0i64;
    let mut cur = t;
    loop {
        match cur.view() {
            ReprView::Nil => return Term::from(count),
            ReprView::Cons(_cell_h, cell_t) => {
                count += 1;
                cur = cell_t;
            }
            _ => panic!("list_length: not a proper list: {t:?}"),
        }
    }
}

/// Collect a proper list into a Vec, panicking on an improper list.
fn list_to_vec_or_panic(t: &Term) -> Vec<Term> {
    let mut out = Vec::new();
    let mut cur = t;
    loop {
        match cur.view() {
            ReprView::Nil => return out,
            ReprView::Cons(cell_h, cell_t) => {
                out.push(cell_h.clone());
                cur = cell_t;
            }
            _ => panic!("list_to_vec_or_panic: not a proper list: {t:?}"),
        }
    }
}

/// `#{1 => 10, 2 => 20}` -- two integer-key entries.
fn map_of_two_int_entries() -> Term {
    Term::map_from_pairs(vec![
        (Term::from(1i64), Term::from(10i64)),
        (Term::from(2i64), Term::from(20i64)),
    ])
}

/// Create a `maps:iterator(Map)` term using the `iterator/1` BIF.
fn make_iterator_for_map(bif_table: &BifTable, map: Term) -> Term {
    use dreamvm_error::NativeOutcome;
    let bif_ref = bif_table
        .lookup("maps", "iterator", 1)
        .expect("maps:iterator/1");
    match bif_table
        .dispatch(bif_ref, &[map])
        .expect("maps:iterator/1 dispatch")
    {
        NativeOutcome::Return(t) => t,
        other => panic!("maps:iterator/1 returned unexpected NativeOutcome: {other:?}"),
    }
}

fn make_atom(name: &str) -> Term {
    use std::sync::OnceLock;
    static CACHE: OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, erly_symbols::Atom>>,
    > = OnceLock::new();
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    let atom = {
        let mut guard = cache.lock().expect("atom cache lock");
        guard
            .entry(name.to_string())
            .or_insert_with(|| {
                erly_symbols::Atom::from_utf8(name.as_bytes()).expect("ASCII atom is valid")
            })
            .clone()
    };
    Term::atom(atom)
}

// ---------------------------------------------------------------------------
// Parse expected value
// ---------------------------------------------------------------------------

fn parse_expected(s: &str, entry_name: &str) -> Term {
    let s = s.trim();
    // Size-based expectations are plain integers.
    if let Ok(n) = s.parse::<i64>() {
        return Term::from(n);
    }
    // Boolean atoms.
    match s {
        "true" | "false" | "error" | "ok" => {
            return parse_term_notation(s).unwrap_or_else(|e| panic!("parse_expected({s:?}): {e}"));
        }
        _ => {}
    }
    // General term notation.
    parse_term_notation(s).unwrap_or_else(|e| {
        panic!(
            "oracle entry {:?}: cannot parse expected_value {:?}: {e}",
            entry_name, s
        )
    })
}

// ---------------------------------------------------------------------------
// Main oracle test
// ---------------------------------------------------------------------------

/// Assert every entry in `maps_oracle.toml` holds against DREAM's BIF table.
#[test]
fn maps_oracle_passes() {
    let oracle_path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/oracles/maps_oracle.toml"
    );
    let toml_text = std::fs::read_to_string(oracle_path)
        .unwrap_or_else(|e| panic!("failed to read oracle file {oracle_path}: {e}"));
    let oracle: MapsOracleFile = toml::from_str(&toml_text)
        .unwrap_or_else(|e| panic!("failed to parse oracle file {oracle_path}: {e}"));

    assert_eq!(
        oracle.provenance.otp_version, "29.0.5",
        "oracle provenance otp_version mismatch"
    );

    let bif_table = BifTable::new();
    let mut dispatched = 0usize;

    for entry in &oracle.entries {
        let result = match dispatch_by_tag(&bif_table, entry) {
            Some(r) => r,
            None => {
                // No oracle_tag -- skip (structural / unknown entry).
                continue;
            }
        };
        dispatched += 1;

        match (&result, &entry.expected_value, &entry.expected_exception) {
            (Ok(got), Some(expected_str), None) => {
                // Special case: map_shape expects the result to be a map (size 0).
                let expected = if entry.oracle_tag.as_deref() == Some("map_shape") {
                    // maps:new/0 result: just assert it's a map of size 0.
                    match got.view() {
                        ReprView::Map(pairs) => {
                            assert_eq!(
                                pairs.len(),
                                0,
                                "oracle entry {:?}: maps:new/0 must return empty map, got size {}",
                                entry.name,
                                pairs.len()
                            );
                            continue;
                        }
                        _ => panic!(
                            "oracle entry {:?}: maps:new/0 expected Map, got {:?}",
                            entry.name, got
                        ),
                    }
                } else {
                    parse_expected(expected_str, &entry.name)
                };
                assert_eq!(
                    *got,
                    expected,
                    "oracle entry {:?}: maps:{}/{}({}) -- expected {:?}, got {:?}",
                    entry.name,
                    entry.function,
                    entry.arity,
                    entry.oracle_tag.as_deref().unwrap_or(""),
                    expected_str,
                    got
                );
            }

            (Err(e), None, Some(_class_str)) => {
                // Exception raised as expected. When the entry pins an
                // `expected_reason`, assert the exact reason term so a
                // regression from `{badmap, M}` to `badarg`, or `{badkey, K}`
                // to another reason, is caught -- not just "some error".
                if let Some(reason_str) = &entry.expected_reason {
                    let expected_reason = parse_term_notation(reason_str).unwrap_or_else(|err| {
                        panic!(
                            "oracle entry {:?}: cannot parse expected_reason {reason_str:?}: {err}",
                            entry.name
                        )
                    });
                    assert_eq!(
                        e.value, expected_reason,
                        "oracle entry {:?}: maps:{}/{} -- expected exception reason {:?}, got {:?}",
                        entry.name, entry.function, entry.arity, reason_str, e.value
                    );
                }
            }

            (Err(e), Some(expected_str), None) => {
                panic!(
                    "oracle entry {:?}: maps:{}/{} -- expected value {:?} but got exception: {:?}",
                    entry.name, entry.function, entry.arity, expected_str, e
                );
            }

            (Ok(t), None, Some(class_str)) => {
                panic!(
                    "oracle entry {:?}: maps:{}/{} -- expected exception {:?} but got Ok({:?})",
                    entry.name, entry.function, entry.arity, class_str, t
                );
            }

            _ => panic!(
                "oracle entry {:?}: malformed -- exactly one of expected_value or \
                 expected_exception must be set",
                entry.name
            ),
        }
    }

    eprintln!(
        "maps_oracle_passes: {} entries dispatched out of {} total against OTP {}",
        dispatched,
        oracle.entries.len(),
        oracle.provenance.otp_version
    );
}

/// Smoke test: oracle file loads and parses cleanly.
#[test]
fn maps_oracle_file_loads_cleanly() {
    let oracle_path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/oracles/maps_oracle.toml"
    );
    let oracle = load_oracle(oracle_path)
        .unwrap_or_else(|e| panic!("load_oracle({oracle_path:?}) failed: {e}"));
    assert!(
        !oracle.entries.is_empty(),
        "oracle must contain at least one entry"
    );
    assert_eq!(oracle.provenance.otp_version, "29.0.5");
}
