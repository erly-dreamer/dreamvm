//! Public differential for ETS's exported internal request/delete protocol.

#[allow(unused_imports)]
use crate::support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript,
};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell

capture(Fun) ->
    try Fun() of
        Value -> {ok, Value}
    catch
        error:badarg -> error_badarg;
        Class:Reason -> {Class, Reason}
    end.

collect_replies(_Ref, 0, Acc) ->
    lists:reverse(Acc);
collect_replies(Ref, N, Acc) ->
    receive
        {Ref, Tables} -> collect_replies(Ref, N - 1, [Tables | Acc])
    after 5000 ->
        timeout
    end.

request_once(Named, Anonymous) ->
    Ref = ets:internal_request_all(),
    Schedulers = erlang:system_info(schedulers),
    Replies = collect_replies(Ref, Schedulers, []),
    case Replies of
        timeout ->
            timeout;
        _ ->
            Flat = lists:append(Replies),
            Public = ets:all(),
            Extra = receive {Ref, _} -> true after 0 -> false end,
            {Ref,
             is_reference(Ref),
             Schedulers > 0,
             length(Replies) =:= Schedulers,
             lists:all(fun is_list/1, Replies),
             length(Flat) =:= length(lists:usort(Flat)),
             lists:sort(Flat) =:= lists:sort(Public),
             lists:member(Named, Flat),
             lists:member(Anonymous, Flat),
             not Extra}
    end.

request_case() ->
    Named = ets:new(ets_internal_named, [named_table]),
    Anonymous = ets:new(ets_internal_anon, []),
    First = request_once(Named, Anonymous),
    Second = request_once(Named, Anonymous),
    Summary = case {First, Second} of
        {{Ref1, A, B, C, D, E, F, G, H, I},
         {Ref2, A2, B2, C2, D2, E2, F2, G2, H2, I2}} ->
            {A, B, C, D, E, F, G, H, I,
             A2, B2, C2, D2, E2, F2, G2, H2, I2,
             Ref1 =/= Ref2};
        Other -> Other
    end,
    io:format("request_all|~0p~n", [capture(fun() -> Summary end)]).

seed(duplicate_bag) ->
    [{a, 1}, {a, 1}, {b, 2}, {c, 3}];
seed(_) ->
    [{a, 1}, {b, 2}, {c, 3}].

delete_all_case(Type) ->
    Table = ets:new(ets_internal_delete_all, [Type, {read_concurrency, true}]),
    true = ets:insert(Table, seed(Type)),
    Before = ets:info(Table, size),
    Deleted = ets:internal_delete_all(Table, undefined),
    Empty = ets:info(Table, size),
    true = ets:insert(Table, seed(Type)),
    Continued = ets:internal_delete_all(Table, continuation_holder),
    AfterContinuation = ets:info(Table, size),
    true = ets:delete_all_objects(Table),
    PublicEmpty = ets:info(Table, size),
    io:format("delete_all_~s|~0p~n",
              [Type, {Before, Deleted, Empty, Continued,
                      AfterContinuation, PublicEmpty}]).

select_seed(duplicate_bag) ->
    [{a, 1}, {b, 2}, {b, 2}, {c, 3}];
select_seed(_) ->
    [{a, 1}, {b, 2}, {c, 3}].

select_delete_case(Type) ->
    Table = ets:new(ets_internal_select_delete,
                    [Type, {read_concurrency, true}]),
    true = ets:insert(Table, select_seed(Type)),
    Spec = [{{'$1', '$2'}, [{'>', '$2', 1}], [true]}],
    Deleted = ets:internal_select_delete(Table, Spec),
    Remaining = lists:sort(ets:tab2list(Table)),
    FalseBody = ets:internal_select_delete(Table, [{{'$1', '$2'}, [], [false]}]),
    AfterFalse = ets:info(Table, size),
    true = ets:insert(Table, [{x, 7}, {y, 8}]),
    BeforeAll = ets:info(Table, size),
    DirectAll = ets:internal_select_delete(Table, [{'_', [], [true]}]),
    Empty = ets:info(Table, size),
    true = ets:insert(Table, [{x, 7}, {y, 8}]),
    PublicAll = ets:select_delete(Table, [{'_', [], [true]}]),
    PublicEmpty = ets:info(Table, size),
    io:format("select_delete_~s|~0p~n",
              [Type, {Deleted, Remaining, FalseBody, AfterFalse,
                      BeforeAll, DirectAll, Empty, PublicAll, PublicEmpty}]).

error_case() ->
    Table = ets:new(ets_internal_errors, [protected]),
    true = ets:insert(Table, {a, 1}),
    Missing = make_ref(),
    BadSpec = capture(fun() -> ets:internal_select_delete(Table, bad_spec) end),
    MissingAll = capture(fun() -> ets:internal_delete_all(Missing, undefined) end),
    MissingSelect = capture(fun() ->
        ets:internal_select_delete(Missing, [{'_', [], [true]}])
    end),
    Parent = self(),
    spawn(fun() ->
        Parent ! {foreign,
                  capture(fun() -> ets:internal_delete_all(Table, undefined) end),
                  capture(fun() ->
                      ets:internal_select_delete(Table, [{'_', [], [true]}])
                  end)}
    end),
    Foreign = receive {foreign, A, B} -> {A, B} after 5000 -> timeout end,
    io:format("errors|~0p~n", [{BadSpec, MissingAll, MissingSelect, Foreign}]).

main(_) ->
    request_case(),
    Types = [set, bag, duplicate_bag, ordered_set],
    lists:foreach(fun delete_all_case/1, Types),
    lists:foreach(fun select_delete_case/1, Types),
    error_case(),
    halt(0).
"#;

#[test]
fn ets_exported_internal_protocol_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = support::executable_tempfile("ets-internal-protocol", ".escript", PROBE);
    let otp_out = run_otp_escript(&otp_root, &script, &[]);
    let dream_out = run_dream_escript(&otp_root, &script, &[]);
    let otp = result_lines(&otp_out);
    let dream = result_lines(&dream_out);

    assert_eq!(
        otp,
        vec![
            "request_all|{ok,{true,true,true,true,true,true,true,true,true,true,true,true,true,true,true,true,true,true,true}}",
            "delete_all_set|{3,3,0,continuation_holder,3,0}",
            "delete_all_bag|{3,3,0,continuation_holder,3,0}",
            "delete_all_duplicate_bag|{4,4,0,continuation_holder,4,0}",
            "delete_all_ordered_set|{3,3,0,continuation_holder,3,0}",
            "select_delete_set|{2,[{a,1}],0,1,3,3,0,2,0}",
            "select_delete_bag|{2,[{a,1}],0,1,3,3,0,2,0}",
            "select_delete_duplicate_bag|{3,[{a,1}],0,1,3,3,0,2,0}",
            "select_delete_ordered_set|{2,[{a,1}],0,1,3,3,0,2,0}",
            "errors|{error_badarg,error_badarg,error_badarg,{error_badarg,error_badarg}}",
        ],
        "sanity: pinned OTP ETS internal protocol baseline changed:\n{otp:#?}\nfull output:\n{otp_out}",
    );
    assert_result_lines_match(
        &dream,
        &otp,
        &dream_out,
        "DREAM ETS exported internal protocol diverged from pinned OTP",
    );
}
