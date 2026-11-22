//! Public differential for ETS slot traversal and serialized continuations.
//!
//! Slot numbers and continuation tuple layouts are backend-private. This probe
//! compares the public contracts instead: a fixed hash-table slot walk remains
//! complete while deleting the objects it visits, and a continuation survives
//! ETF transport through `repair_continuation/2` before it is resumed.

#[allow(unused_imports)]
use crate::support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript,
};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell

walk_slots(Table, Slot, Seen) ->
    case ets:slot(Table, Slot) of
        '$end_of_table' ->
            {Seen, Slot};
        Objects when is_list(Objects) ->
            [ets:delete(Table, element(1, Object)) || Object <- Objects],
            walk_slots(Table, Slot + 1, Objects ++ Seen)
    end.

slot_delete_case(Type, Options, Label) ->
    Table = ets:new(ets_slot_delete, [Type | Options]),
    Objects = [{N, N * N} || N <- lists:seq(1, 64)],
    true = ets:insert(Table, Objects),
    true = ets:safe_fixtable(Table, true),
    {Seen, EndSlot} = walk_slots(Table, 0, []),
    true = ets:safe_fixtable(Table, false),
    Summary = {length(Seen) =:= length(Objects),
               length(lists:usort(Seen)) =:= length(Objects),
               ets:info(Table, size) =:= 0,
               EndSlot > 0},
    io:format("slot_delete_~s|~0p~n", [Label, Summary]).

drain('$end_of_table', Acc) ->
    lists:sort(Acc);
drain(Continuation, Acc) ->
    case ets:select(Continuation) of
        '$end_of_table' -> lists:sort(Acc);
        {Page, Next} -> drain(Next, Page ++ Acc)
    end.

continuation_case(Type) ->
    Table = ets:new(ets_continuation, [Type]),
    Objects = [{N, N * N} || N <- lists:seq(1, 12)],
    true = ets:insert(Table, Objects),
    MatchSpec = [{{'$1', '$2'}, [], ['$_']}],
    Compiled = ets:match_spec_compile(MatchSpec),
    {First, Continuation} = ets:select(Table, MatchSpec, 3),
    Transported = binary_to_term(term_to_binary(Continuation)),
    RawRepaired = ets:repair_continuation(Transported, MatchSpec),
    CompiledRepaired = ets:repair_continuation(Transported, Compiled),
    Expected = lists:sort(Objects),
    SavedTable = term_to_binary(Table),
    RestoredTable = binary_to_term(SavedTable),
    LiveHandle = ets:lookup(RestoredTable, 1) =:= [{1, 1}],
    ContinuationSummary = {is_tuple(Continuation),
               lists:sort(First ++ drain(RawRepaired, [])) =:= Expected,
               lists:sort(First ++ drain(CompiledRepaired, [])) =:= Expected},
    true = ets:delete(Table),
    %% Neither an already recovered marker nor saved bytes retain the table.
    ExistingRejected = try ets:lookup(RestoredTable, 1) of
        _ -> false
    catch error:badarg -> true end,
    DecodedRejected = try ets:lookup(binary_to_term(SavedTable), 1) of
        _ -> false
    catch error:badarg -> true end,
    Summary = {ContinuationSummary, LiveHandle,
               ExistingRejected, DecodedRejected},
    io:format("continuation_~s|~0p~n", [Type, Summary]).

main(_) ->
    [slot_delete_case(Type, [], Type) || Type <- [set, bag, duplicate_bag]],
    slot_delete_case(set, [{read_concurrency, true}], set_read_concurrency),
    [continuation_case(Type) || Type <- [set, ordered_set]],
    halt(0).
"#;

#[test]
fn ets_slot_and_serialized_continuation_contracts_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = support::executable_tempfile("ets-slot-continuation", ".escript", PROBE);
    let otp_out = run_otp_escript(&otp_root, &script, &[]);
    let dream_out = run_dream_escript(&otp_root, &script, &[]);
    let otp = result_lines(&otp_out);
    let dream = result_lines(&dream_out);

    assert_eq!(
        otp,
        vec![
            "slot_delete_set|{true,true,true,true}",
            "slot_delete_bag|{true,true,true,true}",
            "slot_delete_duplicate_bag|{true,true,true,true}",
            "slot_delete_set_read_concurrency|{true,true,true,true}",
            "continuation_set|{{true,true,true},true,true,true}",
            "continuation_ordered_set|{{true,true,true},true,true,true}",
        ],
        "sanity: pinned OTP ETS traversal baseline changed:\n{otp:#?}\nfull output:\n{otp_out}",
    );
    assert_result_lines_match(
        &dream,
        &otp,
        &dream_out,
        "DREAM ETS slot/continuation behavior diverged from pinned OTP",
    );
}
