//! Match-spec `is_function/2` table guards decide from the fun's arity, as the
//! pinned OTP 29 table does (`erlang:is_function/2` semantics inside
//! `ets:select` guards).

#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};

use dreamvm_core_heap::HeapMut;
use dreamvm_core_heap::ets_full::{EtsTable, EtsTableType};
use dreamvm_core_heap::match_spec::{CompiledMatchSpec, LocalProcess};
use dreamvm_core_heap::region::RegionOwner;
use dreamvm_core_word::{AtomTable, CLOSURE_FLAG_EXT_FUN, RawWord, TAG_CONS};
use dreamvm_test::toolchain::OtpInstallation;

static ORIGIN_LOCK: Mutex<()> = Mutex::new(());

const NO_PROCESS: LocalProcess = LocalProcess {
    self_pid: RawWord::nil(),
    node: 0,
};

fn run_erl(eval: &str) -> String {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let otp = OtpInstallation::discover().expect("pinned OTP installation required");
    otp.require_canonical_beam()
        .expect("canonical C BEAM required");
    let erl = otp.executable("erl").expect("erl executable");
    let out = Command::new(erl)
        .current_dir(repo_root)
        .args([
            "-noshell",
            "-eval",
            eval,
            "-s",
            "init",
            "stop",
            "-env",
            "ERL_CRASH_DUMP",
            "/dev/null",
        ])
        .stdin(std::process::Stdio::null())
        .output()
        .expect("failed to invoke erl");
    assert!(
        out.status.success(),
        "erl failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// `fun m:f/arity` as an external fun boxed value.
fn external_fun(heap: &mut HeapMut<'_>, module: u32, name: u32, arity: i64) -> RawWord {
    heap.alloc_closure(
        CLOSURE_FLAG_EXT_FUN,
        ((module as u64) << 32) | u64::from(name),
        &[RawWord::small(arity)],
    )
}

fn clause_guarded_arity(heap: &mut HeapMut<'_>, atoms: &AtomTable, arity: i64) -> RawWord {
    let a_dollar1 = RawWord::atom(atoms.intern("$1"));
    let a_dollar2 = RawWord::atom(atoms.intern("$2"));
    let a_is_function = RawWord::atom(atoms.intern("is_function"));
    let pat = heap.alloc_tuple(&[a_dollar1, a_dollar2]);
    let guard = heap.alloc_tuple(&[a_is_function, a_dollar2, RawWord::small(arity)]);
    let guards = heap.alloc_cons(guard, RawWord::nil());
    let body = heap.alloc_cons(a_dollar1, RawWord::nil());
    let clause = heap.alloc_tuple(&[pat, guards, body]);
    heap.alloc_cons(clause, RawWord::nil())
}

fn select_tags(heap: &mut HeapMut<'_>, tab: &EtsTable, atoms: &AtomTable, arity: i64) -> Vec<i64> {
    let ms_word = clause_guarded_arity(heap, atoms, arity);
    let ms = match CompiledMatchSpec::compile_from_heap(heap, atoms, ms_word) {
        Ok(ms) => ms,
        Err(err) => panic!("compile failed: {err:?}"),
    };
    let res = tab.select_in_heap(heap, &ms, &NO_PROCESS);
    let mut tags = Vec::new();
    let mut cur = res;
    while cur != RawWord::nil() {
        let cell = heap.object_tail(cur, TAG_CONS).unwrap();
        tags.push(cell[0].as_small().unwrap());
        cur = cell[1];
    }
    tags.sort_unstable();
    tags
}

#[test]
fn match_spec_is_function_arity_decides_from_the_fun_arity() {
    let _guard = ORIGIN_LOCK.lock().unwrap();

    // The OTP oracle: a matching external fun selects its row, a wrong or
    // invalid arity selects nothing, a positive bignum arity is false, and a
    // negative arity of any size fails the call ('EXIT' in a body position).
    let erl_out = run_erl(
        "F2 = fun ets:lookup/2, F1 = fun erlang:atom_to_list/1, \
         T = ets:new(t, [set]), \
         ets:insert(T, [{1, F2}, {2, F1}, {3, 7}]), \
         Sel = fun(A) -> lists:sort(ets:select(T, [{{'$1','$2'}, [{'is_function','$2',A}], ['$1']}])) end, \
         Body = fun(A) -> ets:select(T, [{{'$1','$2'}, [], [{is_function,'$2',A}]}]) end, \
         io:format(\"~p|~p|~p|~p|~p|~p\", [Sel(2), Sel(1), Sel(3), Sel(11111111111111111111111), \
         Body(-(1 bsl 70)), Body(11111111111111111111111)]), \
         halt().",
    );
    assert_eq!(
        erl_out,
        "[1]|[2]|[]|[]|['EXIT','EXIT','EXIT']|[false,false,false]"
    );

    let atoms = Arc::new(AtomTable::with_bootstrap());
    let tab = EtsTable::with_atoms(EtsTableType::Set, 1, Arc::clone(&atoms)).unwrap();
    let mut owner = RegionOwner::with_capacity(4096, 1024);
    owner
        .with_heap_mut(|heap| {
            let m = atoms.intern("m");
            let f = atoms.intern("f");
            let g = atoms.intern("g");
            let fun2 = external_fun(heap, m, f, 2);
            let fun1 = external_fun(heap, m, g, 1);
            let row1 = heap.alloc_tuple(&[RawWord::small(1), fun2]);
            let row2 = heap.alloc_tuple(&[RawWord::small(2), fun1]);
            let row3 = heap.alloc_tuple(&[RawWord::small(3), RawWord::small(7)]);
            tab.insert_in_heap(heap, row1).unwrap();
            tab.insert_in_heap(heap, row2).unwrap();
            tab.insert_in_heap(heap, row3).unwrap();

            assert_eq!(select_tags(heap, &tab, &atoms, 2), vec![1]);
            assert_eq!(select_tags(heap, &tab, &atoms, 1), vec![2]);
            assert_eq!(select_tags(heap, &tab, &atoms, 3), Vec::<i64>::new());
            assert_eq!(select_tags(heap, &tab, &atoms, -1), Vec::<i64>::new());

            // In a body the same calls surface as values: a negative bignum
            // arity fails the call to 'EXIT', a positive bignum is false.
            let body_values = |heap: &mut HeapMut<'_>, arity_word: RawWord| {
                let a_dollar2 = RawWord::atom(atoms.intern("$2"));
                let a_is_function = RawWord::atom(atoms.intern("is_function"));
                let pat = heap.alloc_tuple(&[RawWord::atom(atoms.intern("$1")), a_dollar2]);
                let call = heap.alloc_tuple(&[a_is_function, a_dollar2, arity_word]);
                let body = heap.alloc_cons(call, RawWord::nil());
                let clause = heap.alloc_tuple(&[pat, RawWord::nil(), body]);
                let ms_word = heap.alloc_cons(clause, RawWord::nil());
                let ms = CompiledMatchSpec::compile_from_heap(heap, &atoms, ms_word).unwrap();
                let res = tab.select_in_heap(heap, &ms, &NO_PROCESS);
                let mut values = Vec::new();
                let mut cur = res;
                while cur != RawWord::nil() {
                    let cell = heap.object_tail(cur, TAG_CONS).unwrap();
                    values.push(cell[0]);
                    cur = cell[1];
                }
                values.sort_by_key(|w| w.0);
                values
            };
            let exit_atom = RawWord::atom(dreamvm_core_word::ATOM_EXIT_UPPER);
            let false_atom = RawWord::atom(dreamvm_core_word::ATOM_FALSE);
            let neg_bignum = dreamvm_core_heap::bigint::from_i128(heap, -(1i128 << 70));
            let values = body_values(heap, neg_bignum);
            assert_eq!(values, vec![exit_atom, exit_atom, exit_atom]);
            let pos_bignum = dreamvm_core_heap::bigint::from_i128(heap, 1i128 << 70);
            let values = body_values(heap, pos_bignum);
            assert_eq!(values, vec![false_atom, false_atom, false_atom]);
        })
        .unwrap();
}

#[test]
fn match_spec_is_function_arity_resolves_local_funs() {
    use dreamvm_core_word::{CLOSURE_FLAG_HAS_MOD_ID, FunIdentity, FunIdentityTable, FunLambda};

    let _guard = ORIGIN_LOCK.lock().unwrap();
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let funs = Arc::new(FunIdentityTable::default());
    let mod_atom = atoms.intern("local_fun_ms_mod");
    funs.record(
        0,
        FunIdentity {
            module_atom: mod_atom,
            uniq: [0x42; 16],
            lambdas: vec![
                FunLambda {
                    index: 0,
                    old_uniq: 1001,
                    arity: 2,
                },
                FunLambda {
                    index: 1,
                    old_uniq: 1002,
                    arity: 0,
                },
            ]
            .into(),
        },
    );
    atoms.attach_fun_table(funs);

    let tab = EtsTable::with_atoms(EtsTableType::Set, 2, Arc::clone(&atoms)).unwrap();
    let mut owner = RegionOwner::with_capacity(4096, 1024);
    owner
        .with_heap_mut(|heap| {
            // Local funs carry `(lambda_pos << 32) | mod_id` with `CLOSURE_FLAG_HAS_MOD_ID`.
            let mod_id = 0u64;
            let local_arity2 =
                heap.alloc_closure(CLOSURE_FLAG_HAS_MOD_ID, mod_id, &[RawWord::small(99)]);
            let local_arity0 =
                heap.alloc_closure(CLOSURE_FLAG_HAS_MOD_ID, (1u64 << 32) | mod_id, &[]);
            let r1 = heap.alloc_tuple(&[RawWord::small(10), local_arity2]);
            let r2 = heap.alloc_tuple(&[RawWord::small(20), local_arity0]);
            tab.insert_in_heap(heap, r1).unwrap();
            tab.insert_in_heap(heap, r2).unwrap();

            assert_eq!(select_tags(heap, &tab, &atoms, 2), vec![10]);
            assert_eq!(select_tags(heap, &tab, &atoms, 0), vec![20]);
            assert_eq!(select_tags(heap, &tab, &atoms, 1), Vec::<i64>::new());
            assert_eq!(select_tags(heap, &tab, &atoms, -1), Vec::<i64>::new());

            // Also verify `match_spec::test` directly on a local fun without returning Unsupported.
            let ms_word = clause_guarded_arity(heap, &atoms, 2);
            let table_atom = RawWord::atom(atoms.intern("table"));
            let hit = dreamvm_core_heap::match_spec::test(
                heap,
                &atoms,
                &NO_PROCESS,
                r1,
                ms_word,
                table_atom,
            )
            .expect("match_spec::test on local fun must succeed");
            let hit_elems = heap.object_tail(hit, dreamvm_core_word::TAG_TUPLE).unwrap();
            assert_eq!(hit_elems[1], RawWord::atom(dreamvm_core_word::ATOM_OK));
            assert_eq!(hit_elems[2], RawWord::small(10));

            let miss = dreamvm_core_heap::match_spec::test(
                heap,
                &atoms,
                &NO_PROCESS,
                r2,
                ms_word,
                table_atom,
            )
            .expect("match_spec::test non-matching arity must succeed");
            let miss_elems = heap
                .object_tail(miss, dreamvm_core_word::TAG_TUPLE)
                .unwrap();
            assert_eq!(miss_elems[1], RawWord::atom(dreamvm_core_word::ATOM_OK));
            assert_eq!(miss_elems[2], RawWord::atom(dreamvm_core_word::ATOM_FALSE));
        })
        .unwrap();
}
