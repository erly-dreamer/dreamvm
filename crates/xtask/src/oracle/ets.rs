//! `gen-ets-oracle` subcommand: spot-check the committed ETS oracle against
//! the pinned OTP toolchain.
//!
//! # Oracle curation policy
//!
//! The oracle file (`crates/dreamvm-ets/tests/oracles/ets_oracle.toml`) is
//! curated by the maintainer and verified manually against OTP 29.0.1. This
//! command does NOT regenerate the file from scratch; per ADR 0008, the oracle
//! is the committed proof and should only be updated via a deliberate
//! regeneration when the OTP version is bumped.
//!
//! # Spot-checks
//!
//! Runs representative ETS operations against `erl -noshell -eval`. These are
//! curated samples -- one per significant semantic area -- not a 1:1 mapping
//! to every oracle entry. When new oracle entries are added (new guard BIFs,
//! new table operations, new match-spec forms), review this list and add a
//! spot-check for the new area if it is not already covered.
//!
//! Current coverage (spot-check number -> oracle area):
//!
//! - 1:  new/member (fresh table)
//! - 2:  insert/lookup roundtrip
//! - 3:  ordered_set first/1 returns smallest key
//! - 4:  bag multi-entry per key
//! - 5:  select/2 guard filter
//! - 6:  select/3 batched fold + select/1 continuation
//! - 7:  select_delete/2 count + deletion (body=true rule)
//! - 8:  match_delete/2 on duplicate_bag
//! - 9:  Tracker `{rep}` constant-tuple constructor in guard
//! - 10: guard `==` (arithmetic) vs `=:=` (exact): `1 == 1.0` / `1 =:= 1.0`
//! - 11: cross-type term order in guards (number < atom < tuple)
//! - 12: bare tuple in expr position rejected; `{{...}}` ctor accepted
//! - 13: `is_integer` / `is_number` guards match a stored bignum (`1 bsl 65`)
//! - 14: `is_record/3` guard -- exact arity + tag test; 2-arity form is badarg
//! - 15: `dmc_list` -- list construction in body/guard: `'$N'` substituted,
//!   improper-list tail substituted, call forms evaluated

use std::process::Command;

use super::{mise_available, read_pinned_otp_version, workspace_root};

pub fn gen_ets_oracle() -> Result<(), String> {
    if !mise_available() {
        return Err("mise not found on PATH; install via https://mise.jdx.dev/ \
             then run `mise install` to activate the pinned OTP toolchain"
            .to_string());
    }

    let workspace_root = workspace_root()?;
    let otp_version = read_pinned_otp_version(&workspace_root)?;

    // Spot-check 1: member/2 returns false on a fresh table.
    let spot1 = "T = ets:new(t,[set,public]), false = ets:member(T, 1), \
                  io:format(\"ok~n\"), halt(0).";
    run_spot_check(1, spot1, "ok", &otp_version)?;

    // Spot-check 2: insert + lookup roundtrip.
    let spot2 = "T = ets:new(t,[set,public]), \
                  ets:insert(T, {42, hello}), \
                  [{42,hello}] = ets:lookup(T, 42), \
                  io:format(\"ok~n\"), halt(0).";
    run_spot_check(2, spot2, "ok", &otp_version)?;

    // Spot-check 3: ordered_set first/1 returns smallest key.
    let spot3 = "T = ets:new(t,[ordered_set,public]), \
                  ets:insert(T, {3,c}), ets:insert(T, {1,a}), ets:insert(T, {2,b}), \
                  1 = ets:first(T), \
                  io:format(\"ok~n\"), halt(0).";
    run_spot_check(3, spot3, "ok", &otp_version)?;

    // Spot-check 4: bag allows multiple entries per key.
    let spot4 = "T = ets:new(t,[bag,public]), \
                  ets:insert(T, {1,a}), ets:insert(T, {1,b}), \
                  2 = length(ets:lookup(T, 1)), \
                  io:format(\"ok~n\"), halt(0).";
    run_spot_check(4, spot4, "ok", &otp_version)?;

    // Spot-check 5: select with guard filter.
    let spot5 = "T = ets:new(t,[set,public]), \
                  lists:foreach(fun(I) -> ets:insert(T, {I, I*10}) end, lists:seq(1,5)), \
                  MS = [{{'$1','_'},[{'>','$1',3}],['$_']}], \
                  2 = length(ets:select(T, MS)), \
                  io:format(\"ok~n\"), halt(0).";
    run_spot_check(5, spot5, "ok", &otp_version)?;

    // Spot-check 6: select/3 batched fold + select/1 continuation
    // (Phoenix.Tracker.State.foldl over ets:select/3, state.ex:679-685).
    let spot6 = "T = ets:new(f,[ordered_set,public]), \
                  [ets:insert(T, {N, N*10}) || N <- lists:seq(1,5)], \
                  {[{1,10},{2,20}], C1} = ets:select(T, [{'_',[],['$_']}], 2), \
                  {[{3,30},{4,40}], C2} = ets:select(C1), \
                  {[{5,50}], '$end_of_table'} = ets:select(C2), \
                  io:format(\"ok~n\"), halt(0).";
    run_spot_check(6, spot6, "ok", &otp_version)?;

    // Spot-check 7: select_delete/2 count + actual deletion (Tracker leave,
    // state.ex:571). Body must be `true` for the row to be deleted.
    let spot7 = "T = ets:new(values,[ordered_set,public]), \
                  ets:insert(T, {{tx, px, kx}, m1, c1}), \
                  ets:insert(T, {{ty, py, ky}, m2, c2}), \
                  1 = ets:select_delete(T, [{{{tx, px, kx}, '_', '_'}, [], [true]}]), \
                  1 = length(ets:tab2list(T)), \
                  io:format(\"ok~n\"), halt(0).";
    run_spot_check(7, spot7, "ok", &otp_version)?;

    // Spot-check 8: match_delete/2 on a duplicate_bag (Tracker pids,
    // state.ex:358,516).
    let spot8 = "T = ets:new(pids,[duplicate_bag,public]), \
                  ets:insert(T, {pidA, t1, k1}), \
                  ets:insert(T, {pidA, t2, k2}), \
                  ets:insert(T, {pidB, t3, k3}), \
                  true = ets:match_delete(T, {pidA, '_', '_'}), \
                  [{pidB, t3, k3}] = ets:tab2list(T), \
                  io:format(\"ok~n\"), halt(0).";
    run_spot_check(8, spot8, "ok", &otp_version)?;

    // Spot-check 9: the {rep} constant-tuple constructor in a not_in/2 guard
    // (Tracker online_list/1, state.ex:138). rep is a {name, vsn} replica ref.
    let spot9 = "T = ets:new(values,[ordered_set,public]), \
                  RepA = {nodea, 111}, RepB = {nodeb, 222}, \
                  ets:insert(T, {{topic1, p1, k1}, m1, {RepA, 0}}), \
                  ets:insert(T, {{topic2, p2, k2}, m2, {RepB, 0}}), \
                  MS = [{ {'_','_',{'$1','_'}}, [{'not', {'=:=', '$1', {RepA}}}], ['$_'] }], \
                  [{{topic2,p2,k2},m2,{{nodeb,222},0}}] = ets:select(T, MS), \
                  io:format(\"ok~n\"), halt(0).";
    run_spot_check(9, spot9, "ok", &otp_version)?;

    // Spot-check 10: guard `==` is ARITHMETIC (1 == 1.0 -> match) while `=:=`
    // is EXACT (1 =:= 1.0 -> no match). Catches the latent bug where DREAM
    // collapsed the two operators. OTP: erl_db_util.h CMP_EQ vs eq.
    let spot10 = "T = ets:new(t,[set,public]), \
                  ets:insert(T, {1, a}), \
                  [matched] = ets:select(T, [{{'$1','_'}, [{'==', '$1', 1.0}], [matched]}]), \
                  [] = ets:select(T, [{{'$1','_'}, [{'=:=', '$1', 1.0}], [matched]}]), \
                  io:format(\"ok~n\"), halt(0).";
    run_spot_check(10, spot10, "ok", &otp_version)?;

    // Spot-check 11: cross-type term order in a guard. BEAM order is
    // number < atom < ... < tuple, so `1 < a` and `a < {x}` are both true.
    // Verifies the guard `<` uses BEAM total term order (Term's Ord), not a
    // same-type-only comparison. OTP: utils.c compare_terms.
    let spot11 = "T = ets:new(t,[set,public]), \
                  ets:insert(T, {1, a}), \
                  [matched] = ets:select(T, [{{'$1','$2'}, [{'<', '$1', '$2'}], [matched]}]), \
                  [matched] = ets:select(T, [{{'_','$2'}, [{'<', '$2', {{x}}}], [matched]}]), \
                  io:format(\"ok~n\"), halt(0).";
    run_spot_check(11, spot11, "ok", &otp_version)?;

    // Spot-check 12: a bare tuple in EXPR position is rejected with badarg
    // (\"tuples are written {{ ... }}\"); the OTP-canonical `{{...}}` ctor is
    // accepted. OTP: erl_db_util.c dmc_expr. Catches the old lenient
    // element-wise path (\"passes while reality is broken\").
    let spot12 = "T = ets:new(t,[set,public]), \
                  ets:insert(T, {1, 2}), \
                  {'EXIT', {badarg, _}} = (catch ets:select(T, [{{'$1','$2'}, [], [{'$1','$2'}]}])), \
                  [{2,1}] = ets:select(T, [{{'$1','$2'}, [], [{{'$2','$1'}}]}]), \
                  io:format(\"ok~n\"), halt(0).";
    run_spot_check(12, spot12, "ok", &otp_version)?;

    // Spot-check 13: is_integer/is_number guards match a stored bignum. DREAM's
    // eager-demote invariant stores `1 bsl 65` as Repr::BigInt; the guards must
    // accept BigInt or the row is silently dropped. OTP 29.0.1: is_integer(1 bsl
    // 65) and is_number(1 bsl 65) are both true. OTP: erl_db_util.c
    // matchIsInteger / matchIsNumber -> is_integer / is_number.
    let spot13 = "T = ets:new(t,[set,public]), \
                  Big = 1 bsl 65, \
                  ets:insert(T, {Big, big}), \
                  ets:insert(T, {notint, nope}), \
                  [{Big2, big}] = ets:select(T, [{{'$1','_'}, [{is_integer, '$1'}], ['$_']}]), \
                  true = (Big2 =:= Big), \
                  [{Big3, big}] = ets:select(T, [{{'$1','_'}, [{is_number, '$1'}], ['$_']}]), \
                  true = (Big3 =:= Big), \
                  io:format(\"ok~n\"), halt(0).";
    run_spot_check(13, spot13, "ok", &otp_version)?;

    // Spot-check 14: is_record/3 guard -- exact arity + first-element tag.
    // guard_tab[] carries ONLY the arity-3 entry (erl_db_util.c line 671,
    // am_is_record); the 2-arity form raises badarg. Verified against OTP
    // 29.0.1: see oracle entry `select_is_record_guard_matches_tag_and_size`
    // and `select_is_record_2arity_guard_raises_badarg`.
    let spot14 = "T = ets:new(t,[set,public]), \
                  ets:insert(T, {foo,1,2}), \
                  ets:insert(T, {bar,1}), \
                  ets:insert(T, {baz}), \
                  [{foo,1,2}] = ets:select(T, [{'$1',[{is_record,'$1',foo,3}],['$1']}]), \
                  [] = ets:select(T, [{'$1',[{is_record,'$1',foo,2}],['$1']}]), \
                  [{baz}] = ets:select(T, [{'$1',[{is_record,'$1',baz,1}],['$1']}]), \
                  {'EXIT',{badarg,_}} = \
                      (catch ets:select(T, [{'$1',[{is_record,'$1',foo}],['$1']}])), \
                  io:format(\"ok~n\"), halt(0).";
    run_spot_check(14, spot14, "ok", &otp_version)?;

    // Spot-check 15: dmc_list -- list construction in body and guard position.
    // OTP routes a LIST in a match-spec body through dmc_list
    // (erl_db_util.c:4269): '$N' elements are substituted, call forms are
    // evaluated, and improper-list tails are substituted. Verified against OTP
    // 29.0.1: see oracle entries `select_body_list_substitutes_bound_vars`,
    // `select_body_improper_list_substitutes_both_ends`, and
    // `select_guard_list_construction_compares_values`.
    let spot15 = "T = ets:new(t,[set,public]), \
                  ets:insert(T, {a,1,2}), \
                  [[1,2]] = ets:select(T, [{{'$1','$2','$3'},[],[['$2','$3']]}]), \
                  [[1|2]] = ets:select(T, [{{'$1','$2','$3'},[],[['$2'|'$3']]}]), \
                  [a] = ets:select(T, [{{'$1','$2','$3'},[{'==',['$2'],[1]}],['$1']}]), \
                  io:format(\"ok~n\"), halt(0).";
    run_spot_check(15, spot15, "ok", &otp_version)?;

    eprintln!(
        "gen-ets-oracle: all spot-checks passed against OTP {otp_version}:\n\
         - member/2 returns false on fresh table\n\
         - insert/lookup roundtrip\n\
         - ordered_set first/1 returns smallest key\n\
         - bag allows multiple entries per key\n\
         - select/2 with guard filter\n\
         - select/3 batched fold + select/1 continuation\n\
         - select_delete/2 count + deletion (body=true rule)\n\
         - match_delete/2 on duplicate_bag\n\
         - {{rep}} constant-tuple constructor in not_in/2 guard\n\
         - guard == (arithmetic) vs =:= (exact): 1 == 1.0 / 1 =:= 1.0\n\
         - cross-type term order in guards (number < atom < tuple)\n\
         - bare tuple in expr position rejected; {{...}} ctor accepted\n\
         - is_integer/is_number guards match a stored bignum (1 bsl 65)\n\
         - is_record/3 guard: exact arity + tag; 2-arity form is badarg\n\
         - dmc_list: list ctor in body/guard; '$N' substituted; improper list"
    );
    eprintln!("gen-ets-oracle: oracle still valid against OTP {otp_version}");
    eprintln!(
        "gen-ets-oracle: to regenerate the oracle after an OTP bump, update \
         crates/dreamvm-ets/tests/oracles/ets_oracle.toml manually \
         and update the provenance block. See ADR 0008."
    );
    Ok(())
}

fn run_spot_check(n: u32, expr: &str, expected: &str, otp_version: &str) -> Result<(), String> {
    let out = Command::new("mise")
        .args(["exec", "--", "erl", "-noshell", "-eval", expr])
        .output()
        .map_err(|e| format!("spawning erl -noshell for spot-check {n}: {e}"))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "spot-check {n} erl -noshell failed (exit {}):\n{}",
            out.status.code().unwrap_or(-1),
            stderr.trim()
        ));
    }

    let stdout = String::from_utf8_lossy(&out.stdout);
    let result = stdout.trim();
    if result != expected {
        return Err(format!(
            "spot-check {n} failed: expected '{expected}', got '{result}'\n\
             The pinned OTP ({otp_version}) may not match the committed oracle. \
             Check that `mise install` installed the correct OTP version."
        ));
    }

    eprintln!("gen-ets-oracle: spot-check {n} passed against OTP {otp_version}");
    Ok(())
}
