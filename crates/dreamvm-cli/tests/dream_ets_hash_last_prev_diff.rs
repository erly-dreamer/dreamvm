//! Differential test: `ets:last/1` and `ets:prev/2` on hash-backed tables
//! (`set` and `bag`) must match OTP 29.0.1 semantics.
//!
//! ## The contract
//!
//! OTP's `erl_db_hash.c` dispatch table wires two identities for unordered
//! (hash-backed) tables:
//!
//!   last == first  (`db_first_hash, /* last == first */`)
//!   prev == next   (`db_next_hash,  /* prev == next  */`)
//!
//! Concretely:
//!
//! - `ets:last(Tab)` on a `set` or `bag` returns the same key as
//!   `ets:first(Tab)` -- there is no meaningful "last" for an unordered
//!   structure.
//! - `ets:prev(Tab, Key)` on a `set` or `bag` returns the same key as
//!   `ets:next(Tab, Key)` -- it advances forward in hash-bucket iteration
//!   order, not backward.
//!
//! For `ordered_set`, `last` and `prev` ARE meaningful (largest key and
//! predecessor key respectively), and the test also asserts these are correct.
//!
//! ## What this regression-locks
//!
//! DREAM previously returned `.last()` of the HashMap iterator for `ets:last/1`
//! on hash tables and implemented `ets:prev/2` as a backward scan.  Both diverge
//! from OTP: `ets:last/1` returned a *different key* from `ets:first/1`, and
//! `ets:prev/2` returned a predecessor rather than a successor.  The fix
//! (verified against OTP source line `db_first_hash, /* last == first */` and
//! `db_next_hash, /* prev == next */` in `erl_db_hash.c`) makes `last` call
//! the same iterator `.next()` as `first`, and `prev` use the same forward scan
//! as `next`.  This test locks both contracts.
//!
//! ## Why differential, not golden
//!
//! The iteration order of hash-backed tables is implementation-defined and DOES
//! differ between DREAM's `DetHasher`-keyed HashMap and C BEAM's `erl_db_hash.c`
//! linear hash.  The important invariant is not which key is returned but that
//! `first == last` and `next == prev` hold on both VMs.  The driver prints
//! boolean probes (`first =:= last`, `next_of_first =:= prev_of_first`) and
//! ordered-set numeric probes; these are portable and byte-identical.

use std::path::{Path, PathBuf};
use std::process::Command;

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn otp_bin(otp_root: &Path, name: &str) -> PathBuf {
    otp_root.join("bin").join(name)
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm-cli missing: {bin:?}");
    bin
}

/// Driver escript. All probes print boolean results or concrete ordered-set
/// values -- the hash-order details of *which* key is first are not asserted,
/// only the OTP contracts `last==first` and `prev==next`.
const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell

main(_) ->
    set_last_eq_first(),
    bag_last_eq_first(),
    set_prev_eq_next(),
    oset_last_and_prev(),
    mnesia_bag_first(),
    halt(0).

p(Tag, V) -> io:format("~s|~0p~n", [Tag, V]).

set_last_eq_first() ->
    %% OTP erl_db_hash.c: last == first for set tables.
    T = ets:new(s, [set, public]),
    [ets:insert(T, {K, K}) || K <- [k1, k2, k3]],
    F = ets:first(T),
    L = ets:last(T),
    p("set_first_eq_last", F =:= L),
    %% After delete: still holds with one element.
    ets:delete(T, F),
    F2 = ets:first(T),
    L2 = ets:last(T),
    p("set_single_first_eq_last", F2 =:= L2),
    %% Empty table: both return '$end_of_table'.
    ets:delete_all_objects(T),
    p("set_empty_first", ets:first(T)),
    p("set_empty_last", ets:last(T)).

bag_last_eq_first() ->
    %% OTP erl_db_hash.c: last == first for bag tables.
    T = ets:new(b, [bag, public]),
    ets:insert(T, {k1, v1}),
    ets:insert(T, {k1, v2}),  %% same key, different value
    ets:insert(T, {k2, v3}),
    F = ets:first(T),
    L = ets:last(T),
    p("bag_first_eq_last", F =:= L).

set_prev_eq_next() ->
    %% OTP erl_db_hash.c: prev == next for hash-backed tables.
    T = ets:new(s2, [set, public]),
    [ets:insert(T, {K, K}) || K <- [k1, k2, k3]],
    First = ets:first(T),
    p("set_prev_first_eq_next_first", ets:prev(T, First) =:= ets:next(T, First)),
    %% For the middle key (next after first):
    case ets:next(T, First) of
        '$end_of_table' -> p("set_only_one_key", true);
        Mid ->
            p("set_prev_mid_eq_next_mid", ets:prev(T, Mid) =:= ets:next(T, Mid))
    end,
    %% prev/next at the end of hash chain: both return '$end_of_table'.
    Last = ets:last(T),   %% == first for hash table
    Next = ets:next(T, Last),
    Prev = ets:prev(T, Last),
    p("set_tail_next_eq_prev", Next =:= Prev).

oset_last_and_prev() ->
    %% ordered_set: last IS the largest key, prev IS the predecessor.
    O = ets:new(o, [ordered_set, public]),
    [ets:insert(O, {K, K}) || K <- [5, 1, 3, 2, 4]],
    p("oset_first", ets:first(O)),
    p("oset_last", ets:last(O)),
    p("oset_prev_3", ets:prev(O, 3)),
    p("oset_next_3", ets:next(O, 3)),
    p("oset_prev_1", ets:prev(O, 1)),
    p("oset_next_5", ets:next(O, 5)).

mnesia_bag_first() ->
    %% Prove the same last==first contract holds inside mnesia with a bag table.
    application:set_env(mnesia, schema_location, ram),
    ok = mnesia:start(),
    {atomic, ok} = mnesia:create_table(mb, [{attributes,[k,v]},{type,bag}]),
    mnesia:dirty_write({mb, k1, v1}),
    mnesia:dirty_write({mb, k2, v2}),
    F = mnesia:dirty_first(mb),
    L = mnesia:dirty_last(mb),
    p("mnesia_bag_first_eq_last", F =:= L),
    mnesia:stop().
"#;

fn write_driver() -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!(
        "dream-ets-hash-last-prev-{}-{nanos}.escript",
        std::process::id()
    ));
    std::fs::write(&p, DRIVER).expect("write driver escript");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perm = std::fs::metadata(&p).expect("stat driver").permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&p, perm).expect("chmod driver");
    }
    p
}

fn run_driver(bin: &Path, prefix_args: &[&str], script: &Path, otp_root: &Path) -> Vec<String> {
    let out = Command::new(bin)
        .args(prefix_args)
        .arg(script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn ets-hash-last-prev driver");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| {
            l.split_once('|').is_some_and(|(tag, _)| {
                !tag.is_empty()
                    && tag
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            })
        })
        .map(|l| l.to_string())
        .collect()
}

/// `ets:last/1` on a hash-backed table (`set`/`bag`) must return the same key
/// as `ets:first/1` (OTP: `last == first` in `erl_db_hash.c`), and `ets:prev/2`
/// must return the same key as `ets:next/2` (`prev == next`).  For
/// `ordered_set`, `last` and `prev` have the standard sorted semantics.  All
/// probes print boolean invariants or concrete ordered-set keys -- the specific
/// hash-bucket key returned by `first` is not asserted (it is implementation-
/// defined and differs between C BEAM and DREAM).
#[test]
fn dream_ets_hash_last_prev_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_ets_hash_last_prev_matches_otp requires mise OTP 29.0.1");
        return;
    };
    let script = write_driver();

    let otp_lines = run_driver(&otp_bin(&otp_root, "escript"), &[], &script, &otp_root);
    assert!(
        otp_lines.len() >= 10,
        "sanity: OTP 29.0.1 ets-hash-last-prev driver emitted too few lines ({}); \
         driver likely failed:\n{}",
        otp_lines.len(),
        otp_lines.join("\n")
    );

    let dream_lines = run_driver(&dream_bin(), &["escript"], &script, &otp_root);
    let _ = std::fs::remove_file(&script);

    assert_eq!(
        dream_lines, otp_lines,
        "DREAM ets last/prev hash-table contract diverged from OTP 29.0.1.\n\
         Root cause surface: dreamvm-ets::Table::last and ::prev for Hash backend.\n\
         OTP contract: last==first and prev==next for set/bag (erl_db_hash.c dispatch table)."
    );
}
