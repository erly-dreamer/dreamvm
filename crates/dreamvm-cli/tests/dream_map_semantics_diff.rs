//! Differential: map key ordering, iteration-order consistency, and the
//! degenerate-operation sharing fast paths, DREAM vs the pinned OTP 29.
//!
//! Four `maps_SUITE` cases diverged, and reducing each one gave a defect that
//! is visible from ordinary Erlang. This pins all four.
//!
//! 1. **The exact term order interleaved integers and floats by value.**
//!    OTP's `CMP_TERM` (`erts_cmp(a, b, 1, 0)`) segregates numbers by TYPE:
//!    `utils.c`'s `SMALL_FLOAT` / `FLOAT_SMALL` / `BIG_FLOAT` / `FLOAT_BIG`
//!    cases all `goto exact_fall_through` when `exact` is set, and that label
//!    is `j = b_tag - a_tag`, a pure type-tag compare. Every integer therefore
//!    sorts before every float. DREAM compared by value and only broke a
//!    numeric TIE toward the integer, so it diverged whenever magnitude and
//!    type order disagreed -- `erts_internal:cmp_term(2, 1.5)` answered `1`
//!    where OTP answers `-1`. Because map keys are stored in this order, the
//!    same defect reordered `maps:to_list/1` AND changed the bytes
//!    `term_to_binary/1` produces for a map, which is a wire-format
//!    divergence rather than a cosmetic one. (`maps_SUITE:t_iterator_2`.)
//!
//! 2. **Map iteration order disagreed with `keys`/`values`/`to_list`.** BEAM
//!    leaves a map's order unspecified but requires it to be CONSISTENT.
//!    DREAM's `keys/1`, `values/1`, and `to_list/1` sorted a large map's
//!    pairs while `maps:iterator/1` walked the HAMT's own traversal, so the
//!    iterator and a `K := V <- Map` comprehension disagreed with the other
//!    three on any map big enough to be a HAMT.
//!    (`maps_SUITE:t_order_consistency`.)
//!
//! 3. **`maps:put/3` rebuilt a map that did not change.** OTP returns the
//!    source map itself when the key already holds the identical value
//!    (`erl_map.c`, the `found_key` label: `if (*vs == value) { ...; return
//!    map; }`). (`maps_SUITE:t_put_opt`.)
//!
//! 4. **`maps:merge/2` never returned an argument.** OTP's `flatmap_merge`
//!    starts `if (n1 == 0) return map2; if (n2 == 0) return map1;`.
//!    (`maps_SUITE:t_merge_opt`.)
//!
//! ## Why this shape
//!
//! Every probe line is a value both engines print, so the comparison is over
//! observable Erlang results rather than over DREAM's internals. In
//! particular:
//!
//! - The ordering probe reports `erts_internal:cmp_term/2` AND the two places
//!   the order leaks into user-visible data (`maps:to_list/1` and the
//!   `term_to_binary/1` bytes). Asserting only `cmp_term` would pin the
//!   symptom the suite happened to catch rather than the consequences.
//! - It also reports `lists:sort/1`, `ets:ordered_set` iteration, and the
//!   `<` operator. Those use OTP's ARITHMETIC order, which the exact order
//!   must NOT be confused with -- and DREAM had exactly that confusion at
//!   three call sites, each masked while the two orders still coincided. A
//!   probe that checked only map ordering would have gone green on a change
//!   that broke `lists:sort([2, 1.5])`.
//! - The consistency probe compares the five orders against each other rather
//!   than against a fixed list, because the order itself is unspecified: OTP
//!   yields hash order and DREAM ascending order, and both are conforming.
//!   Only the agreement is contractual, so only agreement is compared.
//! - The sharing probe uses `erts_debug:same/2`, which is OTP's raw Eterm word
//!   comparison, and builds its map through `id/1` so the compiler cannot
//!   share the literals for us and answer `true` for the wrong reason.
//! - No probe line renders a map that has more than one atom key. A rendered
//!   map is not a comparable value; see below.
//!
//! ## Why a rendered map is not comparable
//!
//! A flat map's stored key order is NOT the term order. `erl_utils.h`'s
//! `erts_cmp_flatmap_keys` -- carrying the comment "Only to be used for the
//! *internal* sort order of flatmap keys" -- short-circuits the atom/atom
//! case to `key_a - key_b`, a raw `Eterm` subtraction. Atom keys therefore
//! sort by ATOM TABLE INDEX, that is by the order in which the running VM
//! happened to intern them, and `~p`, `maps:to_list/1`, `maps:keys/1` and a
//! `K := V <- Map` comprehension all report that order.
//!
//! For an atom the emulator preloads (`erts/emulator/beam/atom.names`) the
//! index is fixed, so `#{ok => 1, error => 2}` renders identically on every
//! run -- which is what makes the effect easy to miss. For an atom first
//! interned while the boot's concurrently running code loads modules, the
//! index is a race. `a` and `b` are both such atoms, and the pinned OTP 29
//! really does print
//!
//! ```text
//! 1> #{a => 1, b => 2}.
//! ```
//!
//! as `#{a => 1,b => 2}` on one VM start and `#{b => 2,a => 1}` on the next,
//! for the identical literal. Measured on the pinned OTP, the reversed branch
//! turns up in 10% to 40% of VM starts depending on machine load. It is a
//! property of the atom table and not of any one map: within a single VM the
//! compiled literal, a `maps:from_list/1` built at run time, and the same
//! expression typed into `-eval` always agree, and they flip together across
//! runs. This is legitimate -- the manual
//! specifies no map order, and OTP explicitly reserves the right to change it
//! -- so it is not a divergence for DREAM to close, and neither engine can be
//! held to the other's rendering. It does mean that asserting a rendered map,
//! against a literal or against the other engine, pins a coin flip. The merge
//! probe therefore compares `lists:sort(maps:to_list(M))`, whose order comes
//! from `lists:sort/1`'s arithmetic term order over atom NAMES and is stable.
//!
//! That makes three distinct orders live in this one file, which is the trap:
//! the arithmetic order (`<`, `lists:sort/1`, ETS `ordered_set`), the exact
//! order (`CMP_TERM`, `maps:iterator/2` in `ordered` mode, and the numeric
//! map keys above), and the flat map's internal index order, which is
//! reproducible by nobody, including OTP itself.
//!
//! The related quirk where OTP's `erts_internal:cmp_term/2` leaks this same
//! index when comparing two MAPS is recorded in
//! `docs/process/upstream-footguns.md` under "Map term ordering".

mod support;

use support::{otp_root, tempdir};

use std::path::{Path, PathBuf};
use std::process::Command;

/// The probe. Each line is `label -> value`; only those lines are compared.
const PROBE_SRC: &str = r#"-module(dream_map_semantics_probe).
-export([main/0]).
-compile({no_inline, [id/1]}).

id(X) -> X.

%% The five orders maps_SUITE:t_order_consistency requires to agree. The
%% orders themselves are unspecified, so this reports only whether they
%% match each other.
consistency(M) ->
    ToList = maps:to_list(M),
    {ToList =:= lists:zip(maps:keys(M), maps:values(M)),
     ToList =:= maps:to_list(maps:iterator(M)),
     ToList =:= [{K, V} || K := V <- M]}.

main() ->
    %% --- exact (CMP_TERM) order: integers before floats, by TYPE ---
    io:format("cmp_2_1.5    -> ~p~n", [erts_internal:cmp_term(2, 1.5)]),
    io:format("cmp_1.5_2    -> ~p~n", [erts_internal:cmp_term(1.5, 2)]),
    io:format("cmp_100_1.5  -> ~p~n", [erts_internal:cmp_term(100, 1.5)]),
    io:format("cmp_big_1.5  -> ~p~n", [erts_internal:cmp_term(1 bsl 100, 1.5)]),
    io:format("cmp_neg      -> ~p~n", [erts_internal:cmp_term(-100, -200.0)]),

    %% The order leaking into user-visible data.
    io:format("map_to_list  -> ~p~n", [maps:to_list(#{2 => a, 1.5 => b})]),
    io:format("map_big_key  -> ~p~n", [maps:to_list(#{(1 bsl 100) => a, 1.5 => b})]),
    io:format("map_etf      -> ~p~n",
              [binary_to_list(term_to_binary(#{2 => a, 1.5 => b}))]),
    io:format("iter_ordered -> ~p~n",
              [maps:to_list(maps:iterator(#{-1.0 => a, 0.0 => b, -1 => c, 0 => d},
                                          ordered))]),

    %% --- the ARITHMETIC order, which must stay interleaved by value ---
    io:format("op_lt        -> ~p~n", [{2 < 1.5, 1.5 < 2}]),
    io:format("lists_sort   -> ~p~n", [lists:sort([2, 1.5, 1, 1.0])]),
    io:format("lists_usort  -> ~p~n", [lists:usort([2, 1.5, 1, 1.0])]),
    io:format("lists_keysort-> ~p~n", [lists:keysort(1, [{2, a}, {1.5, b}])]),
    io:format("ordsets      -> ~p~n", [ordsets:from_list([2, 1.5])]),
    T = ets:new(t, [ordered_set]),
    ets:insert(T, [{2, x}, {1.5, y}, {1, i}, {1.0, f}]),
    io:format("ets_ordered  -> ~p~n", [ets:tab2list(T)]),
    io:format("ms_guard     -> ~p~n",
              [ets:select(T, [{{'$1', '_'}, [{'<', '$1', 1.75}], ['$1']}])]),

    %% --- iteration-order consistency across map sizes ---
    io:format("consist_small-> ~p~n", [consistency(#{a => 1, b => 2, c => 3})]),
    io:format("consist_100  -> ~p~n",
              [consistency(maps:from_list([{I, I} || I <- lists:seq(1, 100)]))]),
    io:format("consist_mixed-> ~p~n",
              [consistency(maps:from_list(
                             [{I, I} || I <- lists:seq(1, 50)] ++
                             [{list_to_atom("k" ++ integer_to_list(I)), I}
                              || I <- lists:seq(1, 50)]))]),

    %% --- degenerate operations return an ARGUMENT, not an equal copy ---
    V = id(#{complex => map}),
    Small = id(#{a => V}),
    io:format("put_small    -> ~p~n", [erts_debug:same(maps:put(a, V, Small), Small)]),
    Large = (maps:from_list([{I, I} || I <- lists:seq(1, 200)]))#{a => V},
    io:format("put_large    -> ~p~n", [erts_debug:same(maps:put(a, V, Large), Large)]),
    %% A DIFFERENT value must still build a new map.
    io:format("put_changed  -> ~p~n",
              [erts_debug:same(maps:put(a, id(other), Small), Small)]),

    S = id(#{a => 1}),
    L = maps:from_list([{I, I} || I <- lists:seq(1, 200)]),
    io:format("merge_es     -> ~p~n", [erts_debug:same(maps:merge(#{}, S), S)]),
    io:format("merge_se     -> ~p~n", [erts_debug:same(maps:merge(S, #{}), S)]),
    io:format("merge_ss     -> ~p~n", [erts_debug:same(maps:merge(S, S), S)]),
    io:format("merge_el     -> ~p~n", [erts_debug:same(maps:merge(#{}, L), L)]),
    io:format("merge_le     -> ~p~n", [erts_debug:same(maps:merge(L, #{}), L)]),
    io:format("merge_ll     -> ~p~n", [erts_debug:same(maps:merge(L, L), L)]),
    %% Merging DISTINCT maps must still produce a new map with both keys.
    %% Canonicalised: a flatmap's own key order is an internal artifact of the
    %% atom table, so the RENDERED map is not a comparable value. See the
    %% module doc.
    io:format("merge_value  -> ~p~n",
              [lists:sort(maps:to_list(maps:merge(#{a => 1}, #{b => 2})))]),
    io:format("merge_badmap -> ~p~n",
              [try maps:merge(id([a | b]), id([a | b])) of _ -> no_raise
               catch error:R -> R end]),
    halt(0).
"#;

/// Keep only the probe's own verdict lines, so banner or logging differences
/// between the engines cannot fail the comparison.
fn verdicts(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .filter(|line| line.contains("->"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn compile(erlc: &Path, dir: &Path, name: &str, source: &str) {
    let path = dir.join(format!("{name}.erl"));
    std::fs::write(&path, source).expect("write probe source");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&path)
        .status()
        .expect("run erlc");
    assert!(status.success(), "the pinned erlc must compile {name}.erl");
}

fn run(binary: PathBuf, dream: bool, otp_root: &Path, dir: &Path) -> String {
    let mut command = Command::new(binary);
    if dream {
        command.arg("erl");
    }
    let out = command
        .args(["-noshell", "-pa"])
        .arg(dir)
        .args(["-eval", "dream_map_semantics_probe:main()."])
        .env("DREAM_OTP_ROOT", otp_root)
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off")
        .output()
        .expect("run probe");
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn dream_map_semantics_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("map-semantics");
    let erlc = otp_root.join("bin").join("erlc");
    compile(&erlc, &dir, "dream_map_semantics_probe", PROBE_SRC);

    let oracle = run(otp_root.join("bin").join("erl"), false, &otp_root, &dir);
    let oracle_verdicts = verdicts(&oracle);

    // State the oracle's own claims explicitly. Without this the comparison
    // below would still pass if OTP changed, while silently pinning something
    // else -- and several of these lines are surprising enough that a reader
    // needs to see them asserted rather than inferred.
    for expected in [
        // The exact order is by TYPE: 2 precedes 1.5 despite being larger.
        "cmp_2_1.5    -> -1",
        "cmp_1.5_2    -> 1",
        "cmp_100_1.5  -> -1",
        "cmp_big_1.5  -> -1",
        "cmp_neg      -> -1",
        "map_to_list  -> [{2,a},{1.5,b}]",
        "iter_ordered -> [{-1,c},{0,d},{-1.0,a},{0.0,b}]",
        // ...while the arithmetic order is by VALUE, in the same run.
        "op_lt        -> {false,true}",
        "lists_sort   -> [1,1.0,1.5,2]",
        "lists_keysort-> [{1.5,b},{2,a}]",
        // ordered_set keys arithmetically, so `1` and `1.0` are ONE key.
        "ets_ordered  -> [{1.0,f},{1.5,y},{2,x}]",
        // Every consistency triple must be all-true.
        "consist_small-> {true,true,true}",
        "consist_100  -> {true,true,true}",
        "consist_mixed-> {true,true,true}",
        // Degenerate operations return an argument; a real change does not.
        "put_small    -> true",
        "put_large    -> true",
        "put_changed  -> false",
        "merge_es     -> true",
        "merge_ss     -> true",
        "merge_ll     -> true",
        "merge_value  -> [{a,1},{b,2}]",
    ] {
        assert!(
            oracle_verdicts.contains(expected),
            "OTP oracle drifted: expected {expected:?}\nOTP said:\n{oracle_verdicts}"
        );
    }

    let dream = run(support::dream_bin(), true, &otp_root, &dir);
    assert_eq!(
        verdicts(&dream),
        oracle_verdicts,
        "DREAM's map ordering, iteration consistency, and sharing fast paths \
         must answer exactly as OTP does\n=== DREAM ===\n{dream}\n=== ORACLE ===\n{oracle}"
    );
}
