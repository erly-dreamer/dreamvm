//! `counters` runs OTP's own `counters.erl` over `atomics` and the
//! `erts_internal:counters_*` write-concurrency BIFs (`erl_bif_counters.c`).
//!
//! Both engines run the same escript: the reference shapes of both backends,
//! 64-bit wrapping `add`/`sub` with OTP's `Sint64`-or-`Uint64` increment range,
//! `put`'s `Sint64` range, index and option errors with their `error_info`,
//! concurrent adds from many processes, and `info/1`, whose `memory` is the
//! magic binary's `orig_size`. A `write_concurrency` array's follows the
//! scheduler count, so the probe pins both engines to four schedulers.

#[allow(unused_imports)]
use crate::support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript,
};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell +S 4
main(_) ->
    Max = (1 bsl 63) - 1,
    Min = -(1 bsl 63),
    UMax = (1 bsl 64) - 1,
    emit(schedulers, erlang:system_info(schedulers)),
    emit(shape_wc, shape(counters:new(4, [write_concurrency]))),
    emit(shape_atomics, shape(counters:new(4, [atomics]))),
    emit(shape_default, shape(counters:new(4, []))),
    emit(bare_wc_ref, is_reference(erts_internal:counters_new(4))),
    [backend(Opt, Max, Min, UMax) || Opt <- [write_concurrency, atomics]],
    emit(new_badopt, try_call(fun() -> counters:new(4, [write_concurrency, atomics]) end)),
    emit(new_bad_opt_atom, try_call(fun() -> counters:new(4, [bogus]) end)),
    emit(new_zero, try_call(fun() -> counters:new(0, [write_concurrency]) end)),
    emit(new_negative, try_call(fun() -> counters:new(-1, [write_concurrency]) end)),
    emit(new_huge, try_call(fun() -> counters:new(1 bsl 64, [write_concurrency]) end)),
    emit(new_wordmax, try_call(fun() -> counters:new(1 bsl 62, [write_concurrency]) end)),
    emit(new_float, try_call(fun() -> counters:new(1.0, [write_concurrency]) end)),
    emit(ei_new_zero, try_call(fun() -> erts_internal:counters_new(0) end)),
    emit(ei_new_huge, try_call(fun() -> erts_internal:counters_new(1 bsl 64) end)),
    emit(ei_new_atom, try_call(fun() -> erts_internal:counters_new(a) end)),
    Atomics = atomics:new(1, []),
    emit(ei_get_atomics_ref, try_call(fun() -> erts_internal:counters_get(Atomics, 1) end)),
    emit(ei_get_plain_ref, try_call(fun() -> erts_internal:counters_get(make_ref(), 1) end)),
    emit(ei_info_plain_ref, try_call(fun() -> erts_internal:counters_info(make_ref()) end)),
    emit(ei_add_tuple, try_call(fun() -> erts_internal:counters_add({a}, 1, 1) end)),
    emit(get_bad_ref, try_call(fun() -> counters:get({write_concurrency, Atomics}, 1) end)),
    emit(get_bad_tag, try_call(fun() -> counters:get({other, Atomics}, 1) end)),
    emit(info_bad_ref, try_call(fun() -> counters:info({write_concurrency, make_ref()}) end)),
    Shared = counters:new(3, [write_concurrency]),
    Parent = self(),
    Pids = [spawn(fun() ->
                      [counters:add(Shared, Ix, Ix) || _ <- lists:seq(1, 1000), Ix <- [1, 2, 3]],
                      counters:sub(Shared, 3, 7),
                      Parent ! {done, self()}
                  end) || _ <- lists:seq(1, 16)],
    [receive {done, P} -> ok end || P <- Pids],
    emit(concurrent_sums, [counters:get(Shared, Ix) || Ix <- [1, 2, 3]]),
    ok = counters:put(Shared, 2, 5),
    ok = counters:add(Shared, 2, 1),
    emit(put_after_concurrent, counters:get(Shared, 2)),
    Info17 = counters:info(counters:new(17, [write_concurrency])),
    Info2 = counters:info(counters:new(2, [write_concurrency])),
    Mem17 = maps:get(memory, Info17),
    Mem2 = maps:get(memory, Info2),
    emit(info_size_17, {maps:get(size, Info17), Mem2 > 0, Mem17 > Mem2}).

backend(Opt, Max, Min, UMax) ->
    R = counters:new(2, [Opt]),
    T = fun(Label, Value) -> emit(list_to_atom(atom_to_list(Opt) ++ "_" ++ atom_to_list(Label)), Value) end,
    T(initial, [counters:get(R, 1), counters:get(R, 2)]),
    ok = counters:put(R, 1, Max),
    ok = counters:add(R, 1, 1),
    T(add_wraps_to_min, counters:get(R, 1)),
    ok = counters:sub(R, 1, 1),
    T(sub_wraps_to_max, counters:get(R, 1)),
    ok = counters:put(R, 2, 10),
    ok = counters:add(R, 2, UMax),
    T(add_uint64_max_wraps, counters:get(R, 2)),
    ok = counters:add(R, 2, 1 bsl 63),
    T(add_two_pow_63, counters:get(R, 2)),
    ok = counters:sub(R, 2, Min),
    T(sub_min, counters:get(R, 2)),
    ok = counters:sub(R, 2, -Max - 1),
    T(sub_neg_two_pow_63, counters:get(R, 2)),
    ok = counters:put(R, 2, Min),
    T(put_min, counters:get(R, 2)),
    ok = counters:put(R, 2, Max),
    T(put_max, counters:get(R, 2)),
    T(add_two_pow_64, try_call(fun() -> counters:add(R, 1, 1 bsl 64) end)),
    T(add_below_min, try_call(fun() -> counters:add(R, 1, Min - 1) end)),
    T(add_float, try_call(fun() -> counters:add(R, 1, 1.0) end)),
    T(sub_two_pow_64, try_call(fun() -> counters:sub(R, 1, 1 bsl 64) end)),
    T(sub_uint64_max, try_call(fun() -> counters:sub(R, 1, UMax) end)),
    T(sub_atom, try_call(fun() -> counters:sub(R, 1, a) end)),
    T(put_two_pow_63, try_call(fun() -> counters:put(R, 1, 1 bsl 63) end)),
    T(put_below_min, try_call(fun() -> counters:put(R, 1, Min - 1) end)),
    T(get_ix_zero, try_call(fun() -> counters:get(R, 0) end)),
    T(get_ix_past_end, try_call(fun() -> counters:get(R, 3) end)),
    T(get_ix_negative, try_call(fun() -> counters:get(R, -1) end)),
    T(get_ix_bignum, try_call(fun() -> counters:get(R, 1 bsl 64) end)),
    T(add_ix_atom, try_call(fun() -> counters:add(R, a, 1) end)),
    T(put_ix_past_end, try_call(fun() -> counters:put(R, 3, 1) end)),
    T(after_errors, [counters:get(R, 1), counters:get(R, 2)]),
    Info = counters:info(R),
    T(info_keys, lists:sort(maps:keys(Info))),
    Mem = maps:get(memory, Info),
    BigInfo = counters:info(counters:new(17, [Opt])),
    BigMem = maps:get(memory, BigInfo),
    T(info, lists:sort(maps:to_list(Info#{memory := (is_integer(Mem) andalso Mem > 0 andalso BigMem > Mem)}))).

shape({Tag, Ref}) -> {Tag, is_reference(Ref)};
shape(Other) -> {unexpected, Other}.

try_call(F) ->
    try F() of
        V -> {ok, V}
    catch
        Class:Reason:Stack ->
            [{M, Fn, Args, Extra} | _] = Stack,
            Arity = if is_list(Args) -> length(Args); true -> Args end,
            {Class, Reason, {M, Fn, Arity}, proplists:get_value(error_info, Extra)}
    end.

emit(Label, Value) ->
    io:format("~s|~0p~n", [Label, Value]).
"#;

#[test]
fn counters_over_erts_internal_counters_match_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        eprintln!("skip: requires the mise-pinned OTP");
        return;
    };
    let script = support::executable_tempfile("counters-wc", ".escript", PROBE);
    let otp_out = run_otp_escript(&otp_root, &script, &[]);
    let otp = result_lines(&otp_out);
    for expected in [
        "schedulers|4",
        "shape_wc|{write_concurrency,true}",
        "write_concurrency_add_uint64_max_wraps|9",
        "write_concurrency_info_keys|[memory,size]",
        "write_concurrency_info|[{memory,true},{size,2}]",
        "info_size_17|{17,true,true}",
        "atomics_info_keys|[max,memory,min,size]",
        "concurrent_sums|[16000,32000,47888]",
    ] {
        assert!(
            otp.iter().any(|line| line == expected),
            "pinned OTP baseline changed, missing {expected}: {otp_out}"
        );
    }
    let dream_out = run_dream_escript(&otp_root, &script, &[]);
    assert_result_lines_match(&result_lines(&dream_out), &otp, &dream_out, "counters");
}
