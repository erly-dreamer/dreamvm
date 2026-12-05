//! Differential: the `binary` module's argument validation and EEP-54
//! `error_info`, DREAM vs the pinned OTP 29.
//!
//! Four defects. The first three surfaced in `binary_module_SUITE` once that
//! suite became reachable; the fourth in the Rustler sub-binary oracle:
//!
//! 1. **A compiled pattern's `bm`/`ac` tag was not checked against the
//!    automaton it names.** `binary:compile_pattern/1` returns `{bm, Ref}` for
//!    one pattern and `{ac, Ref}` for several. DREAM runs both through one
//!    Aho-Corasick engine, so it accepted `{bm, AcRef}` and matched happily;
//!    OTP compares the tag against the magic binary's destructor
//!    (`cleanup_my_data_bm` vs `cleanup_my_data_ac`,
//!    `erts/emulator/beam/erl_bif_binary.c` `get_binary_match_data`) and raises
//!    `badarg`. The tag is part of the VALUE even where it is not part of the
//!    algorithm. The `Ref` is a magic reference, so `is_reference/1` holds and a
//!    hand-built `{bm, [<<1>>]}` or a compiled pair passed back to
//!    `compile_pattern/1` is `badarg`.
//!
//! 2. **Nine `binary` functions raised a bare `badarg`.** OTP implements
//!    `bin_to_list/1,2,3`, `join/2`, `replace/3,4`, `encode_hex/1,2`, and
//!    `decode_hex/1` in Erlang (`lib/stdlib/src/binary.erl`), where they call
//!    `badarg_with_info/1` to attach `#{module => erl_stdlib_errors}`. That
//!    marker is all `erl_stdlib_errors:format_error/2` needs to compute the
//!    `*** argument N: ...` lines from the MFA and args. DREAM implements them
//!    natively, so nothing supplied the marker and every argument explanation
//!    silently disappeared while the class and reason stayed correct.
//!
//! 3. **`binary:replace/4` lost the `badopt` cause.** The `*** argument 4:
//!    invalid options` line is only produced when the error_info carries
//!    `cause => badopt`, OR when the first three arguments are all valid
//!    (`erl_stdlib_errors:format_binary_error/3`). DREAM validated the subject
//!    before the options, so a call wrong in both -- which the suite asserts
//!    explains arguments 1 AND 4 -- never reached the option parse.
//!
//! 4. **`binary:copy/1,2` and `iolist_to_binary/1` rejected a binary at a bit
//!    offset.** Matching `<<_:3, U:100/binary, _/bitstring>>` yields a binary
//!    whose first byte starts three bits into its parent. OTP reads each
//!    argument with `ERTS_GET_BITSTRING`, which yields the bit offset
//!    (`do_binary_copy` in `erl_bif_binary.c`, `iolist_to_binary_1` and
//!    `list_to_bitstring_bif` in `erl_iolist.c`). DREAM read them with its
//!    byte-aligned view only and raised `badarg`.
//!
//! ## Why this shape
//!
//! The `error_info` half is driven as an ENUMERATION rather than a hand-picked
//! sample: the probe replays the `binary:*` calls from `binary_module_SUITE`'s
//! own `error_info/1` list and prints, per call, the rendered exception,
//! normalized to one line and pruned to the faulting `binary` frame, so a
//! missing or wrongly-named marker surfaces as a changed `*** argument N`
//! line. The probe's list omits the suite's `{bm, make_ref()}` pattern cases
//! and its two-bad-argument `encode_hex/2` row, uses its own invalid
//! `decode_hex/1` inputs, and adds a `replace/4` bad-scope row. Sweeping the
//! whole list keeps a fix to one function from hiding divergence in its
//! siblings.
//!
//! Rendering goes through `erl_error:format_exception/4` rather than comparing
//! the map directly, because the map is the input to the behaviour users see;
//! a marker that is present but names the wrong formatter would still read as
//! equal at the map level.

#[allow(unused_imports)]
use crate::support;

use support::{otp_root, tempdir};

use std::path::{Path, PathBuf};
use std::process::Command;

/// The probe. Every line prints one verdict; nothing else is compared.
const PROBE_SRC: &str = r#"-module(dream_binary_module_probe).
-export([main/0]).

%% The `binary:*` calls from binary_module_SUITE:error_info/1, with the
%% differences listed in the module documentation.
error_info_cases() ->
    [{at, [[no,binary], bad_pos]},
     {at, [<<77:7>>, -1]},
     {bin_to_list, [{no,binary}]},
     {bin_to_list, [<<1:1>>]},
     {bin_to_list, [<<3:3>>, bad_pos_len]},
     {bin_to_list, [<<"abc">>, {0, 99}]},
     {bin_to_list, [<<1,2,3>>, {1,4}]},
     {bin_to_list, [<<1,2,3>>, 1, 4]},
     {bin_to_list, [<<1,2,3>>, a, b]},
     {bin_to_list, [<<1,2,3>>, a, 0]},
     {bin_to_list, [<<1,2,3>>, 1, -10]},
     {compile_pattern, [42]},
     {copy, [no_binary]},
     {copy, [no_binary, -42]},
     {copy, [<<1:1>>, no_integer]},
     {decode_unsigned, [<<1:1>>]},
     {decode_unsigned, [<<0,42>>, middle]},
     {encode_unsigned, [abc]},
     {encode_unsigned, [42, middle]},
     {encode_unsigned, [abc, big]},
     {first, [<<1:1>>]},
     {first, [<<>>]},
     {last, [<<1:1>>]},
     {last, [<<>>]},
     {join, [no_list, <<>>]},
     {join, [[a|b], <<>>]},
     {join, [[a], <<>>]},
     {join, [[], <<1:7>>]},
     {join, [[], bad_separator]},
     {list_to_bin, [<<1,2,3>>]},
     {list_to_bin, [{1,2,3}]},
     {longest_common_prefix, [abc]},
     {longest_common_suffix, [abc]},
     {match, [<<1:1>>, no_pattern]},
     {match, [<<"abc">>, no_pattern]},
     {match, [<<"abc">>, <<"a">>, [{scope,{2,-8}}]]},
     {match, [<<"abc">>, <<"a">>, [bad_option]]},
     {matches, [<<1:1>>, no_pattern]},
     {matches, [<<"abc">>, no_pattern]},
     {matches, [<<"abc">>, <<"a">>, [{scope,{0,-1}}]]},
     {matches, [<<"abc">>, <<"a">>, [bad_option]]},
     {part, [<<3:3>>, bad_pos_len]},
     {part, [<<"abc">>, {0, 99}]},
     {part, [<<1,2,3>>, {1,4}]},
     {part, [<<1,2,3>>, 1, 4]},
     {part, [<<1,2,3>>, a, b]},
     {part, [<<1,2,3>>, a, 0]},
     {part, [<<1,2,3>>, 1, -10]},
     {referenced_byte_size, [a]},
     {replace, [<<"xyz">>, <<"x">>, <<1:1>>]},
     {replace, [<<"xyz",1:1>>, <<"x">>, <<"y">>]},
     {replace, [<<"xyz">>, <<"x">>, <<1:1>>, []]},
     {replace, [<<"xyz",1:1>>, <<"x">>, <<"y">>, []]},
     {replace, [<<"xyz",1:1>>, <<"x">>, <<"y">>, [bad_option]]},
     {replace, [<<"xyz">>, <<"x">>, <<"y">>, [{scope, notatuple}]]},
     {split, [<<1:15>>, <<"a">>]},
     {split, [<<1:15>>, <<"a">>, []]},
     {split, [<<1,2,3>>, <<"2">>, [bad_option]]},
     {encode_hex, [{no,binary}]},
     {encode_hex, [{no,binary}, lowercase]},
     {encode_hex, [<<"foobar">>, othercase]},
     {decode_hex, [{no,binary}]},
     {decode_hex, [<<"A">>]},
     {decode_hex, [<<"AZ">>]}].

%% The rendered exception, which is what a user sees and what carries the
%% `*** argument N: ...` lines the error_info marker unlocks.
render(F, Args) ->
    R = try apply(binary, F, Args) of
            V -> io_lib:format("ok ~p", [V])
        catch error:Reason:Stk ->
            erl_error:format_exception(error, Reason, prune(Stk), #{})
        end,
    io:format("~p/~p -> ~ts~n",
              [F, length(Args), re:replace(iolist_to_binary(R), "\n\\s*", " ", [global])]).

%% Keep only the faulting `binary` frame: the frames below it are the probe's
%% own and differ in incidental line numbers between runs.
prune([{binary,_,_,_} = Top|_]) -> [Top];
prune(Stk) -> Stk.

%% A `cp()` must be used under the tag it was minted with.
compiled_pattern_tags() ->
    {bm, BM} = binary:compile_pattern([<<1,2,3>>]),
    {ac, AC} = binary:compile_pattern([<<1,2,3>>, <<4,5>>]),
    Try = fun(Fun) -> try Fun() of V -> V catch C:E -> {C, class(E)} end end,
    io:format("bm_own    -> ~p~n", [Try(fun() -> binary:match(<<1,2,3>>, {bm,BM}, [{scope,{0,3}}]) end)]),
    io:format("ac_own    -> ~p~n", [Try(fun() -> binary:match(<<1,2,3>>, {ac,AC}, [{scope,{0,3}}]) end)]),
    io:format("bm_holds_ac -> ~p~n", [Try(fun() -> binary:match(<<1,2,3>>, {bm,AC}, [{scope,{0,1}}]) end)]),
    io:format("ac_holds_bm -> ~p~n", [Try(fun() -> binary:match(<<1,2,3>>, {ac,BM}, [{scope,{0,1}}]) end)]),
    io:format("split_mismatch -> ~p~n", [Try(fun() -> binary:split(<<1,2,3>>, {bm,AC}) end)]),
    io:format("matches_mismatch -> ~p~n", [Try(fun() -> binary:matches(<<1,2,3>>, {ac,BM}) end)]),
    %% A magic ref that is not a compiled pattern at all stays badarg.
    MS = ets:match_spec_compile([{'_',[],['$_']}]),
    io:format("bm_holds_ms -> ~p~n", [Try(fun() -> binary:match(<<1,2,3>>, {bm,MS}, [{scope,{0,1}}]) end)]),
    %% The second element is a magic reference; a hand-built pair is not a pattern.
    io:format("compiled_refs -> ~p~n", [{is_reference(BM), is_reference(AC)}]),
    io:format("hand_built_bm -> ~p~n", [Try(fun() -> binary:match(<<1,2,3>>, {bm,[<<1>>]}) end)]),
    io:format("hand_built_ac -> ~p~n", [Try(fun() -> binary:matches(<<1,2,3>>, {ac,[<<1>>,<<2>>]}) end)]),
    io:format("recompile -> ~p~n", [Try(fun() -> binary:compile_pattern({bm,BM}) end)]),
    io:format("compiled_in_list -> ~p~n", [Try(fun() -> binary:match(<<1,2,3>>, [{bm,BM}]) end)]).

%% The exception class (and a bare-atom reason tag); the fully rendered
%% messages are compared separately by render/2 below.
class({R,_}) -> R;
class(R) -> R.

referenced_sizes() ->
    Parent = binary:copy(<<16#A5>>, 1024),
    <<_:5, Small:511/bitstring, _/bitstring>> = Parent,
    <<_:5, Boundary:512/bitstring, _/bitstring>> = Parent,
    <<_:5, Large:513/bitstring, _/bitstring>> = Parent,
    io:format("referenced_sizes -> ~p~n",
              [{binary:referenced_byte_size(Small),
                binary:referenced_byte_size(Boundary),
                binary:referenced_byte_size(Large)}]).

byte_access_windows() ->
    Parent = binary:copy(<<16#12,16#34,16#56>>, 100),
    <<_:3, Unaligned:16/bitstring, _/bitstring>> = Parent,
    <<_:3, Partial:15/bitstring, _/bitstring>> = Parent,
    Badarg = fun(F) -> try F() catch error:Reason -> {error, class(Reason)} end end,
    io:format("byte_windows -> ~p~n",
              [{binary:first(Unaligned), binary:last(Unaligned),
                binary:at(Unaligned, 1),
                Badarg(fun() -> binary:first(Partial) end),
                Badarg(fun() -> binary:last(Partial) end)}]).

%% A whole-byte binary that starts at a bit offset is still a binary. Each
%% reader must accept it, not only the byte-addressed ones above.
unaligned_whole_bytes() ->
    Parent = binary:copy(<<16#12,16#34,16#56,16#78>>, 50),
    <<_:3, U:100/binary, _/bitstring>> = Parent,
    Aligned = list_to_binary(binary_to_list(U)),
    Result = fun(F) -> try F() catch error:Reason -> {error, class(Reason)} end end,
    io:format("unaligned_whole_bytes -> ~p~n",
              [[Result(F) || F <- [
                  fun() -> binary:copy(U) =:= Aligned end,
                  fun() -> binary:copy(U, 3) =:= <<Aligned/binary, Aligned/binary, Aligned/binary>> end,
                  fun() -> binary:referenced_byte_size(binary:copy(U)) end,
                  fun() -> iolist_to_binary(U) =:= Aligned end,
                  fun() -> iolist_to_binary([1, U, [U]]) =:= <<1, Aligned/binary, Aligned/binary>> end,
                  fun() -> iolist_to_binary([1 | U]) =:= <<1, Aligned/binary>> end,
                  fun() -> list_to_binary([U, 2]) =:= <<Aligned/binary, 2>> end,
                  fun() -> erlang:md5(U) =:= erlang:md5(Aligned) end,
                  fun() -> erlang:phash2(U) =:= erlang:phash2(Aligned) end]]]).

copy_count_bounds() ->
    Result = fun(N) ->
                 try binary:copy(<<0,1>>, N)
                 catch error:Reason -> {error, class(Reason)} end
             end,
    io:format("copy_count_bounds -> ~p~n",
              [{Result(1 bsl 62), Result(1 bsl 70)}]).

main() ->
    compiled_pattern_tags(),
    referenced_sizes(),
    byte_access_windows(),
    unaligned_whole_bytes(),
    copy_count_bounds(),
    [render(F, Args) || {F, Args} <- error_info_cases()],
    io:format("done~n"),
    halt(0).
"#;

fn run(binary: PathBuf, dream: bool, otp_root: &Path, dir: &Path) -> String {
    let mut command = Command::new(binary);
    if dream {
        command.arg("erl");
    }
    let out = command
        .args(["-noshell", "-pa"])
        .arg(dir)
        .args(["-eval", "dream_binary_module_probe:main()."])
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("DREAMVM_LOG", "off")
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
fn dream_binary_module_validation_and_error_info_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("binary-module-parity");
    let erlc = otp_root.join("bin").join("erlc");
    support::erlc(&erlc, &dir, &[("dream_binary_module_probe", PROBE_SRC)]);

    let oracle = run(otp_root.join("bin").join("erl"), false, &otp_root, &dir);
    let oracle_verdicts = support::verdicts(&oracle, "->");

    // State the oracle's own claim explicitly, so a future OTP that stopped
    // rejecting the mismatched tag or stopped attaching the stdlib marker fails
    // here rather than quietly turning the comparison into a tautology.
    for expected in [
        "bm_own    -> {0,3}",
        "ac_own    -> {0,3}",
        "bm_holds_ac -> {error,badarg}",
        "ac_holds_bm -> {error,badarg}",
        "split_mismatch -> {error,badarg}",
        "matches_mismatch -> {error,badarg}",
        "bm_holds_ms -> {error,badarg}",
        "compiled_refs -> {true,true}",
        "hand_built_bm -> {error,badarg}",
        "recompile -> {error,badarg}",
        "referenced_sizes -> {63,64,1024}",
        "byte_windows -> {145,162,162,{error,badarg},{error,badarg}}",
        "unaligned_whole_bytes -> [true,true,100,true,true,true,true,true,true]",
        "copy_count_bounds -> {{error,system_limit},{error,badarg}}",
        "*** argument 1: not a binary",
        "*** argument 4: invalid options",
    ] {
        assert!(
            oracle_verdicts.contains(expected),
            "the pinned OTP oracle must report {expected:?}; it said:\n{oracle_verdicts}"
        );
    }

    let dream = run(support::dream_bin(), true, &otp_root, &dir);
    assert_eq!(
        support::verdicts(&dream, "->"),
        oracle_verdicts,
        "DREAM's `binary` validation and error_info must match OTP.\n\
         DREAM raw output:\n{dream}"
    );
}
