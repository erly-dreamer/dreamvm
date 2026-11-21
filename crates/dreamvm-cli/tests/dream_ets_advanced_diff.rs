//! Differential sweep of ETS ADVANCED operations vs OTP 29.0.5.
//!
//! ETS runs as DREAM's native registry + match-spec engine (no `ets.beam` --
//! the stdlib `ets.erl` forms are pure `nif_error(undef)` shims), so every
//! divergence in the advanced surface routes straight into the DREAM
//! `dreamvm-ets` BIF / match-spec / table engine. This test drives the whole
//! stack end-to-end through `dreamvm escript` (real bytecode: the escript body is
//! compiled by the same toolchain on both sides, then the ETS BIFs execute
//! natively) and asserts DREAM's printed result for each probe is byte-identical
//! to OTP 29.0.5's `escript` on the same driver.
//!
//! The basic ETS path (new/insert/lookup/delete) is covered elsewhere; this
//! sweep targets the advanced/edge surface where divergences hide.
//!
//! ## Surface covered
//!
//! - `update_counter/3,4`: threshold/`SetValue` wrap+clamp (positive and
//!   negative increment), the `/4` default-object form (key absent -> insert
//!   default with key overridden, then update), failure atomicity, list-of-ops,
//!   and badarg shapes.
//!   The `/4` default form is the regression lock for the missing-NIF gap.
//! - `update_element/3,4`: single + list updates, the `/4` default-object form
//!   (regression lock for the missing-NIF gap), failure atomicity, and
//!   keypos/out-of-range badarg.
//! - `new/2`: atom-only names and the `{heir, Pid}` shorthand's silent
//!   ownership transfer. An owner's exit passes its tables to their heirs
//!   before its links and monitors fire.
//! - `select_replace/2`: atomic CAS via match-spec, key-change badarg,
//!   `ordered_set` + `bag` behaviour.
//! - `select/3` + `match/3` + `match_object/3` continuation drain (paged to
//!   exhaustion); `select_count/2`, `select_delete/2`, `match_delete/2`.
//!   A continuation stays resumable after any number of later selects.
//! - `ordered_set`: mixed-type term-compare iteration order, `first/last`,
//!   `next/prev`, partially-bound keys, bound-range select, `select_reverse/2`.
//! - `bag` / `duplicate_bag`: duplicate insert, `delete_object`, `member`.
//! - `info/1,2`, `whereis/1`, `rename/2`, `setopts/2`.
//! - `fun2ms` (compiled via the `ms_transform` parse-transform) feeding
//!   `select/2` -- the match-spec it produces must run identically.
//! - Error shapes: malformed match-spec body -> badarg (the regression lock for
//!   the bare-Expr-body fix), dead-table ops -> badarg, type violations.
//!
//! ## Why differential, not golden
//!
//! The driver prints one `tag|term` line per probe. OTP runs live as a sanity
//! gate (a baseline shift fails loudly) and DREAM must emit the identical lines.
//! Every probe reduces its result to a deterministic, node-independent shape
//! (lists sorted where order is unspecified, exceptions caught to a normalised
//! `{error,Reason}`, continuations reduced to their drained page contents -- the
//! opaque continuation term itself carries a node-local ref and is never
//! printed).

mod support;

use std::path::Path;
use std::process::Command;
use support::{TempFile, executable_tempfile};

/// The ETS-advanced driver escript. Each probe prints exactly one `<tag>|<term>`
/// line via `p/2`. The escript is compiled (`-mode(compile)`) so the
/// `ms_transform` parse-transform expands `ets:fun2ms/1` at compile time on both
/// VMs. Continuations are drained inside each probe; the opaque continuation
/// term is never printed (it carries a node-local ref).
const DRIVER: &str = r#"#!/usr/bin/env escript
%%! -noshell
-mode(compile).
-include_lib("stdlib/include/ms_transform.hrl").

main(_) ->
    table_creation(),
    update_counter(),
    update_element(),
    select_replace(),
    continuations(),
    select_family(),
    ordered_set(),
    bags(),
    table_info(),
    fun2ms_select(),
    errors(),
    magic_refs(),
    halt(0).

%% Print one normalised result line. Exceptions collapse to {error,Reason}
%% (the class is dropped: OTP raises error:badarg, the term shape is what we pin).
p(Tag, F) ->
    R = try F() catch _:E -> {error, E} end,
    io:format("~s|~0p~n", [Tag, R]).

failure_and_contents(F, T) ->
    R = try F() catch error:badarg -> badarg end,
    {R, ets:tab2list(T)}.

%% ---- new/2 validation + heir shorthand ----
table_creation() ->
    p("insert_list_atomicity", fun() ->
        T = ets:new(t, [set]),
        true = ets:insert(T, {existing, original}),
        Invalid = failure_and_contents(fun() -> ets:insert(T, [{new, 1}, not_tuple]) end, T),
        Improper = failure_and_contents(fun() -> ets:insert(T, [{new, 1} | invalid_tail]) end, T),
        Exists = ets:insert_new(T, [{new, 1}, {existing, replaced}]),
        Unchanged = lists:sort(ets:tab2list(T)),
        Added = ets:insert_new(T, [{duplicate, first}, {duplicate, last}]),
        {Invalid, Improper, Exists, Unchanged, Added, ets:lookup(T, duplicate)}
    end),
    p("new_non_atom_name_badarg", fun() ->
        ets:new({not_an_atom, value}, [])
    end),
    p("new_heir2_default_data", fun() ->
        Parent = self(),
        Owner = spawn(fun() ->
            T = ets:new(t, [public, {heir, Parent}]),
            Parent ! {table_ready, T},
            receive stop -> ok end
        end),
        receive
            {table_ready, T} ->
                Monitor = monitor(process, Owner),
                Owner ! stop,
                receive
                    {'DOWN', Monitor, process, Owner, normal} -> ok
                after 3000 -> owner_exit_timeout
                end,
                receive
                    {'ETS-TRANSFER', T, Owner, Data} -> {unexpected_message, Data}
                after 0 ->
                    {silent_transfer,
                     ets:info(T, owner) =:= Parent,
                     ets:info(T, heir) =:= Parent}
                end
        after 3000 ->
            create_timeout
        end
    end),
    %% The owner's exit hands the table over before its links and monitors
    %% fire, so the heir's 'ETS-TRANSFER' precedes the owner's 'EXIT' and 'DOWN'.
    p("heir_transfer_precedes_exit_signals", fun() ->
        Parent = self(),
        spawn(fun() ->
            process_flag(trap_exit, true),
            Heir = self(),
            Owner = spawn(fun() ->
                T = ets:new(t, [public, {heir, Heir, gift}]),
                Heir ! {table_ready, T},
                receive stop -> ok end
            end),
            link(Owner),
            Monitor = monitor(process, Owner),
            receive {table_ready, T} -> ok end,
            Owner ! stop,
            Tag = fun
                ({'ETS-TRANSFER', Tab, From, gift}) when Tab =:= T, From =:= Owner -> ets_transfer;
                ({'EXIT', From, normal}) when From =:= Owner -> exit;
                ({'DOWN', Ref, process, From, normal}) when Ref =:= Monitor, From =:= Owner -> down;
                (Other) -> {other, Other}
            end,
            Order = [receive M -> Tag(M) after 3000 -> timeout end || _ <- [1, 2, 3]],
            Parent ! {heir_order, Order, ets:info(T, owner) =:= Heir}
        end),
        receive {heir_order, Order, Owned} -> {Order, Owned} after 10000 -> heir_timeout end
    end).

%% ---- update_counter/3,4 ----
update_counter() ->
    p("uc_threshold_wrap", fun() ->
        T = ets:new(t, [set]), ets:insert(T, {k, 5}),
        R1 = ets:update_counter(T, k, {2, 10, 12, 0}),  %% 15 > 12 -> 0
        R2 = ets:update_counter(T, k, {2, 3, 12, 99}),  %% 3 =< 12 -> 3
        {R1, R2}
    end),
    p("uc_threshold_neg", fun() ->
        T = ets:new(t, [set]), ets:insert(T, {k, 5}),
        ets:update_counter(T, k, {2, -10, -3, 100})     %% -5 < -3 -> 100
    end),
    p("uc_default", fun() ->
        T = ets:new(t, [set]),
        R = ets:update_counter(T, k, {2, 1}, {k, 0}),   %% absent -> insert default
        {R, ets:lookup(T, k)}
    end),
    p("uc_default_keyoverride", fun() ->
        T = ets:new(t, [set]),
        R = ets:update_counter(T, k, {2, 7}, {other, 0}),  %% default key overridden
        {R, ets:lookup(T, k)}
    end),
    p("uc_default_present", fun() ->
        T = ets:new(t, [set]), ets:insert(T, {k, 7}),
        ets:update_counter(T, k, {2, 1}, {k, 0})        %% present -> default ignored
    end),
    p("uc_default_invalid_shape_atomic", fun() ->
        T = ets:new(t, [set]),
        failure_and_contents(fun() -> ets:update_counter(T, k, bad, {k, 0}) end, T)
    end),
    p("uc_default_invalid_position_atomic", fun() ->
        T = ets:new(t, [set]),
        failure_and_contents(fun() -> ets:update_counter(T, k, {3, 1}, {k, 0}) end, T)
    end),
    p("uc_default_invalid_field_atomic", fun() ->
        T = ets:new(t, [set]),
        failure_and_contents(fun() -> ets:update_counter(T, k, {2, 1}, {k, not_integer}) end, T)
    end),
    p("uc_default_invalid_list_atomic", fun() ->
        T = ets:new(t, [set]),
        failure_and_contents(
            fun() -> ets:update_counter(T, k, [{2, 1}, {3, 1}], {k, 0}) end,
            T)
    end),
    p("uc_present_invalid_default_atomic", fun() ->
        T = ets:new(t, [set]), ets:insert(T, {k, 7}),
        failure_and_contents(fun() -> ets:update_counter(T, k, {2, 1}, bad) end, T)
    end),
    p("uc_list_ops", fun() ->
        T = ets:new(t, [set]), ets:insert(T, {k, 1, 2, 3}),
        R = ets:update_counter(T, k, [{2, 10}, {3, 20}]),
        {R, ets:lookup(T, k)}
    end),
    p("uc_wide_repeat_empty", fun() ->
        Big = 1 bsl 130,
        [begin
            T = ets:new(t, [Type]),
            ets:insert(T, {k, Big}),
            Values = ets:update_counter(T, k,
                [{2, Big}, {2, -3 * Big, -Big, Big + 7},
                 {2, 0, -Big - 1, 3 * Big}]),
            Empty = ets:update_counter(T, empty, [],
                {ignored_key, #{payload => [Big, <<1, 2, 3>>]}}),
            {Type, Values, ets:lookup(T, k), Empty, ets:lookup(T, empty)}
        end || Type <- [set, ordered_set]]
    end),
    p("uc_missing_badarg", fun() ->
        T = ets:new(t, [set]), ets:update_counter(T, missing, {2, 1})
    end),
    p("uc_notint_badarg", fun() ->
        T = ets:new(t, [set]), ets:insert(T, {k, notint}),
        ets:update_counter(T, k, {2, 1})
    end).

%% ---- update_element/3,4 ----
update_element() ->
    p("ue_list", fun() ->
        T = ets:new(t, [set]), ets:insert(T, {k, 1, 2, 3}),
        R = ets:update_element(T, k, [{2, a}, {4, c}]),
        {R, ets:lookup(T, k)}
    end),
    p("ue_missing", fun() ->
        T = ets:new(t, [set]), ets:update_element(T, k, {2, a})
    end),
    p("ue_default4_absent", fun() ->
        T = ets:new(t, [set]),
        R = ets:update_element(T, k, {2, a}, {k, x, y, z}),
        {R, ets:lookup(T, k)}
    end),
    p("ue_default4_keyoverride", fun() ->
        T = ets:new(t, [set]),
        R = ets:update_element(T, kk, {2, a}, {other, x, y, z}),
        {R, ets:lookup(T, kk)}
    end),
    p("ue_default4_present", fun() ->
        T = ets:new(t, [set]), ets:insert(T, {p, 1, 2, 3}),
        R = ets:update_element(T, p, {2, 9}, {p, 0, 0, 0}),
        {R, ets:lookup(T, p)}
    end),
    p("ue_default4_invalid_position_atomic", fun() ->
        T = ets:new(t, [set]),
        failure_and_contents(fun() -> ets:update_element(T, q, {3, a}, {q, 1}) end, T)
    end),
    p("ue_default4_keypos_atomic", fun() ->
        T = ets:new(t, [set]),
        failure_and_contents(fun() -> ets:update_element(T, q, {1, a}, {q, 1}) end, T)
    end),
    p("ue_default4_invalid_list_atomic", fun() ->
        T = ets:new(t, [set]),
        failure_and_contents(
            fun() -> ets:update_element(T, q, [{2, a}, {4, b}], {q, 1, 2}) end,
            T)
    end),
    p("ue_present_invalid_default_atomic", fun() ->
        T = ets:new(t, [set]), ets:insert(T, {q, 7}),
        failure_and_contents(fun() -> ets:update_element(T, q, {2, a}, bad) end, T)
    end),
    p("ue_default4_posrange_badarg", fun() ->
        T = ets:new(t, [set]),
        ets:update_element(T, q, {5, a}, {q, 1, 2, 3})
    end),
    p("ue_keypos_badarg", fun() ->
        T = ets:new(t, [set]), ets:insert(T, {k, 1}),
        ets:update_element(T, k, {1, newkey})
    end).

%% ---- select_replace/2 atomic CAS ----
select_replace() ->
    p("sr_basic", fun() ->
        T = ets:new(t, [set]), ets:insert(T, [{a, 1}, {b, 2}, {c, 3}]),
        N = ets:select_replace(T, [{{'$1', '$2'}, [{'>', '$2', 1}], [{{'$1', {'+', '$2', 100}}}]}]),
        {N, lists:sort(ets:tab2list(T))}
    end),
    p("sr_keychange_badarg", fun() ->
        T = ets:new(t, [set]), ets:insert(T, {a, 1}),
        ets:select_replace(T, [{{'$1', '$2'}, [], [{{'$2', '$1'}}]}])
    end),
    p("sr_signed_zero_key_badarg_atomic", fun() ->
        T = ets:new(t, [set]), ets:insert(T, {0.0, old}),
        Spec = [{{0.0, '_'}, [], [{const, {-0.0, replaced}}]}],
        failure_and_contents(fun() -> ets:select_replace(T, Spec) end, T)
    end),
    p("sr_ordered", fun() ->
        T = ets:new(t, [ordered_set]), ets:insert(T, [{1, x}, {2, y}, {3, z}]),
        N = ets:select_replace(T, [{{'$1', '$2'}, [{'==', '$1', 2}], [{{'$1', replaced}}]}]),
        {N, ets:tab2list(T)}
    end),
    p("sr_duplicate_windows_identity", fun() ->
        T = ets:new(t, [duplicate_bag]),
        A = binary:part(binary:copy(<<1>>, 1024), {100, 80}),
        B = binary:part(binary:copy(<<1>>, 256), {0, 80}),
        true = ets:insert(T, [{k, A}, {k, B}]),
        Sizes = fun() ->
            lists:sort([binary:referenced_byte_size(V) || {_, V} <- ets:lookup(T, k)])
        end,
        Before = Sizes(),
        Result = try ets:select_replace(T, [{{'$1', '$2'}, [], ['$_']}])
                 catch Class:Reason -> {Class, Reason} end,
        {Before, Result, Sizes()}
    end),
    p("sr_bag_badarg", fun() ->
        T = ets:new(t, [bag]), ets:insert(T, [{a, 1}, {a, 2}]),
        ets:select_replace(T, [{{'$1', '$2'}, [], [{{'$1', {'+', '$2', 1}}}]}])
    end).

%% ---- select/3 + match/3 + match_object/3 continuation drain ----
drain(Init) ->
    drain(Init, []).
drain('$end_of_table', Acc) -> lists:reverse(Acc);
drain({Page, Cont}, Acc) -> drain(ets:select(Cont), [Page | Acc]).

drain_m('$end_of_table', Acc) -> lists:reverse(Acc);
drain_m({Page, Cont}, Acc) -> drain_m(ets:match(Cont), [Page | Acc]).

drain_mo('$end_of_table', Acc) -> lists:reverse(Acc);
drain_mo({Page, Cont}, Acc) -> drain_mo(ets:match_object(Cont), [Page | Acc]).

continuations() ->
    p("continuation_terminal_aliases", fun() ->
        E = '$end_of_table',
        {ets:select(E), ets:select_reverse(E), ets:match(E), ets:match_object(E)}
    end),
    p("sel3_pages", fun() ->
        T = ets:new(t, [ordered_set]),
        [ets:insert(T, {N, N * N}) || N <- lists:seq(1, 10)],
        drain(ets:select(T, [{{'$1', '$2'}, [], ['$_']}], 3))
    end),
    p("sel3_buffered_resume", fun() ->
        T = ets:new(t, [ordered_set]),
        ets:insert(T, [{1, a}, {2, b}, {3, c}]),
        {[{1, a}], C} = ets:select(T, [{'_', [], ['$_']}], 1),
        B = setelement(8, setelement(6, C, [buffer_b, buffer_a]), 2),
        {Page, Next} = ets:select(B),
        {Page, element(2, Next), element(6, Next), element(8, Next),
         ets:select(setelement(4, B, 0))}
    end),
    p("sel3_bound_key_terminal", fun() ->
        T = ets:new(t, [ordered_set, {keypos, 2}]),
        ets:insert(T, [{a, {k, 1}}, {b, {k, 2}}, {c, {k, 3}}]),
        MS = [{{'$1', {k, 2}}, [], ['$_']}],
        {ets:select(T, MS, 1), ets:select_reverse(T, MS, 1)}
    end),
    p("sel3_ground_map_key_pages", fun() ->
        T = ets:new(t, [ordered_set]),
        ets:insert(T, [{#{}, empty}, {#{k => 1}, superset}]),
        MS = [{{#{}, '$1'}, [], ['$1']}],
        {drain(ets:select(T, MS, 1)),
         drain(ets:select_reverse(T, MS, 1))}
    end),
    p("sel3_partial_key_end", fun() ->
        T = ets:new(t, [ordered_set]),
        ets:insert(T, [{{a, 1}, first}, {{a, 2}, second}, {{b, 1}, outside}]),
        MS = [{{{a, '$1'}, '$2'}, [], ['$_']}],
        Forward = ets:select(T, MS, 1),
        Reverse = ets:select_reverse(T, MS, 1),
        {element(3, element(2, Forward)), element(3, element(2, Reverse)),
         drain(Forward), drain(Reverse)}
    end),
    p("sel3_multi_key_end", fun() ->
        T = ets:new(t, [ordered_set]),
        ets:insert(T, [{{a, 1}, first}, {{a, 2}, second},
                       {{c, 1}, third}, {{c, 2}, fourth}, {{z, 1}, outside}]),
        MS = [{{{a, '$1'}, '$2'}, [], ['$_']},
              {{{c, '$1'}, '$2'}, [], ['$_']}],
        Forward = ets:select(T, MS, 1),
        Reverse = ets:select_reverse(T, MS, 1),
        ets:insert(T, [{{1, b, 1}, integer}, {{1.0, a, 1}, float}]),
        NumericMS = [{{{1, b, '$1'}, '$2'}, [], ['$_']},
                     {{{1.0, a, '$1'}, '$2'}, [], ['$_']}],
        NumericForward = ets:select(T, NumericMS, 1),
        NumericReverse = ets:select_reverse(T, NumericMS, 1),
        {element(3, element(2, Forward)), element(3, element(2, Reverse)),
         drain(Forward), drain(Reverse),
         element(3, element(2, NumericForward)),
         element(3, element(2, NumericReverse)),
         drain(NumericForward), drain(NumericReverse)}
    end),
    p("sel3_resume_end_boundary", fun() ->
        T = ets:new(t, [ordered_set]),
        ets:insert(T, [{N, row} || N <- lists:seq(1, 1002)]),
        MS = [{{'$1', '$2'}, [{'orelse', {'=:=', '$1', 1},
                                      {'=:=', '$1', 1002}}], ['$_']}],
        {[{1, row}], C} = ets:select(T, MS, 1),
        Stopped = ets:select(setelement(3, C, 0)),
        Resumed = drain(ets:select(C)),
        true = ets:delete(T, 1),
        {Stopped, Resumed, drain(ets:select(T, MS, 1))}
    end),
    p("sel3_bag_surplus", fun() ->
        T = ets:new(t, [bag]),
        ets:insert(T, [{k, N} || N <- lists:seq(1, 7)]),
        {Page, C} = ets:select(T, [{'_', [], ['$_']}], 2),
        Rest = element(5, C),
        {length(Page), lists:sort(drain({Page, C})),
         Rest =:= element(5, C)}
    end),
    %% A continuation's compiled match spec lives as long as a term names it:
    %% neither later selects nor later compiles retire it.
    p("sel3_cont_outlives_later_selects", fun() ->
        T = ets:new(t, [ordered_set]),
        ets:insert(T, [{N, row} || N <- lists:seq(1, 3)]),
        MS = [{'_', [], ['$_']}],
        {First, C} = ets:select(T, MS, 1),
        Compiled = ets:match_spec_compile(MS),
        [ets:select(T, MS, 1) || _ <- lists:seq(1, 20000)],
        [ets:match_spec_compile(MS) || _ <- lists:seq(1, 20000)],
        {First, drain(ets:select(C)), ets:is_compiled_ms(Compiled),
         ets:is_compiled_ms(element(5, C)), ets:match_spec_run([{a}], Compiled)}
    end),
    p("sel3_eot", fun() ->
        T = ets:new(t, [set]), ets:insert(T, {a, 1}),
        drain(ets:select(T, [{'_', [], ['$_']}], 5))
    end),
    p("match3_pages", fun() ->
        T = ets:new(t, [ordered_set]),
        [ets:insert(T, {N, x}) || N <- lists:seq(1, 5)],
        drain_m(ets:match(T, {'$1', '_'}, 2), [])
    end),
    p("match_object3_pages", fun() ->
        T = ets:new(t, [ordered_set]),
        [ets:insert(T, {N, x}) || N <- lists:seq(1, 5)],
        drain_mo(ets:match_object(T, {'$1', '_'}, 2), [])
    end).

select_family() ->
    p("select_count", fun() ->
        T = ets:new(t, [set]),
        [ets:insert(T, {N, N rem 2}) || N <- lists:seq(1, 10)],
        ets:select_count(T, [{{'$1', '$2'}, [{'==', '$2', 0}], [true]}])
    end),
    p("select_delete", fun() ->
        T = ets:new(t, [set]),
        [ets:insert(T, {N, N}) || N <- lists:seq(1, 10)],
        N = ets:select_delete(T, [{{'$1', '_'}, [{'>', '$1', 5}], [true]}]),
        {N, lists:sort(ets:tab2list(T))}
    end),
    p("select_delete_exact_body_copies", fun() ->
        T = ets:new(t, [duplicate_bag]),
        Object = {k, #{nested => [1, <<5:3>>]}},
        true = ets:insert(T, [Object, Object, {k, keep}]),
        Head = {k, '$1'}, Guard = [{is_map, '$1'}],
        N1 = ets:select_delete(T, [{Head, Guard, [false]}]),
        N2 = ets:select_delete(T, [{Head, Guard, [1]}]),
        N3 = ets:select_delete(T, [{Head, Guard, [{'div', 1, 0}]}]),
        Spec = [{Head, Guard, [{'div', 1, 0}, true]}],
        N4 = ets:select_delete(T, Spec),
        N5 = ets:select_delete(T, Spec),
        {[N1, N2, N3, N4, N5], ets:lookup(T, k), ets:info(T, size)}
    end),
    p("match_delete", fun() ->
        T = ets:new(t, [set]), ets:insert(T, [{a, 1}, {b, 2}, {a, 3}]),
        ets:match_delete(T, {a, '_'}),
        lists:sort(ets:tab2list(T))
    end).

%% ---- ordered_set specifics ----
ordered_set() ->
    p("os_order_mixed", fun() ->
        T = ets:new(t, [ordered_set]),
        Keys = [3, 1.0, a, "str", <<"bin">>, {tup}, [list], 2, 1],
        [ets:insert(T, {K, v}) || K <- Keys],
        [K || {K, _} <- ets:tab2list(T)]
    end),
    p("os_first_last", fun() ->
        T = ets:new(t, [ordered_set]),
        [ets:insert(T, {N, v}) || N <- [5, 2, 8, 1, 9]],
        {ets:first(T), ets:last(T)}
    end),
    p("os_next_prev", fun() ->
        T = ets:new(t, [ordered_set]),
        [ets:insert(T, {N, v}) || N <- [1, 2, 3, 4, 5]],
        {ets:next(T, 3), ets:prev(T, 3), ets:next(T, 5), ets:prev(T, 1)}
    end),
    p("os_partial_key", fun() ->
        T = ets:new(t, [ordered_set]),
        [ets:insert(T, {{a, N}, v}) || N <- [1, 2, 3]],
        [ets:insert(T, {{b, N}, v}) || N <- [1, 2]],
        ets:select(T, [{{{a, '$1'}, '_'}, [], ['$1']}])
    end),
    %% A partly bound key range longer than one 1000-object select round.
    p("os_partial_key_rounds", fun() ->
        T = ets:new(t, [ordered_set]),
        true = ets:insert(T, [{{a, N}, v} || N <- lists:seq(1, 2500)]),
        true = ets:insert(T, [{{b, N}, v} || N <- lists:seq(1, 10)]),
        true = ets:insert(T, [{N, v} || N <- lists:seq(1, 10)]),
        Head = {{a, '$1'}, '_'},
        Sel = ets:select(T, [{Head, [], ['$1']}]),
        Rev = ets:select_reverse(T, [{Head, [], ['$1']}]),
        {length(Sel), Sel =:= lists:seq(1, 2500), Rev =:= lists:reverse(Sel),
         ets:select_count(T, [{Head, [{'>', '$1', 1500}], [true]}]),
         length(ets:match_object(T, {{a, '_'}, '_'})),
         length(ets:match(T, {{b, '$1'}, '_'}))}
    end),
    p("os_range_select", fun() ->
        T = ets:new(t, [ordered_set]),
        [ets:insert(T, {N, v}) || N <- lists:seq(1, 20)],
        ets:select(T, [{{'$1', '_'}, [{'>=', '$1', 5}, {'=<', '$1', 10}], ['$1']}])
    end),
    p("os_select_reverse", fun() ->
        T = ets:new(t, [ordered_set]),
        [ets:insert(T, {N, v}) || N <- lists:seq(1, 5)],
        ets:select_reverse(T, [{{'$1', '_'}, [], ['$1']}])
    end).

%% ---- bag / duplicate_bag ----
bags() ->
    p("bag_insert_dup", fun() ->
        T = ets:new(t, [bag]), ets:insert(T, [{a, 1}, {a, 2}, {a, 1}]),
        lists:sort(ets:lookup(T, a))
    end),
    p("dbag_insert_dup", fun() ->
        T = ets:new(t, [duplicate_bag]), ets:insert(T, [{a, 1}, {a, 2}, {a, 1}]),
        ets:lookup(T, a)
    end),
    p("bag_delete_object", fun() ->
        T = ets:new(t, [bag]), ets:insert(T, [{a, 1}, {a, 2}, {a, 3}]),
        ets:delete_object(T, {a, 2}),
        lists:sort(ets:lookup(T, a))
    end),
    p("bag_member", fun() ->
        T = ets:new(t, [bag]), ets:insert(T, [{a, 1}, {a, 2}]),
        {ets:member(T, a), ets:member(T, z)}
    end).

%% ---- info / whereis / rename / setopts ----
table_info() ->
    p("info_set", fun() ->
        T = ets:new(named_t, [set, named_table, {keypos, 1}, public]),
        ets:insert(T, [{a, 1}, {b, 2}]),
        {ets:info(T, size), ets:info(T, type), ets:info(T, keypos),
         ets:info(T, protection), ets:info(T, named_table),
         ets:info(T, compressed), is_integer(ets:info(T, memory))}
    end),
    p("info_undefined", fun() ->
        ets:info(nonexistent_table_xyz)
    end),
    p("whereis", fun() ->
        ets:new(wt, [named_table]),
        {is_reference(ets:whereis(wt)), ets:whereis(no_such_table_abc)}
    end),
    p("rename", fun() ->
        ets:new(oldname, [named_table]), ets:insert(oldname, {x, 1}),
        New = ets:rename(oldname, newname),
        {New, ets:lookup(newname, x)}
    end),
    p("rename_identity_and_collision_atomicity", fun() ->
        T = ets:new(rename_anon_before, [public]),
        ets:insert(T, {x, anon}),
        R = ets:rename(T, rename_anon_after),
        ets:new(rename_collision_a, [named_table]),
        ets:new(rename_collision_b, [named_table]),
        ets:insert(rename_collision_a, {x, first}),
        ets:insert(rename_collision_b, {x, second}),
        Collision = try ets:rename(rename_collision_a, rename_collision_b)
                    catch error:badarg -> badarg end,
        {R =:= T, ets:info(T, id) =:= T,
         ets:info(T, name), ets:lookup(T, x), Collision,
         ets:info(rename_collision_a, name),
         ets:info(rename_collision_b, name),
         ets:lookup(rename_collision_a, x),
         ets:lookup(rename_collision_b, x)}
    end),
    p("setopts_heir_none", fun() ->
        T = ets:new(t, [public]), ets:setopts(T, {heir, none})
    end),
    p("setopts_options_atomicity_and_gift", fun() ->
        Parent = self(),
        Gift = {gift, [1, 2], #{key => value}},
        Owner = spawn(fun() ->
            T = ets:new(setopts_owned, [public]),
            true = ets:insert(T, {x, payload}),
            true = ets:setopts(T, [{protection, private}, {heir, Parent, Gift}]),
            Bad = try ets:setopts(T, [{protection, public}, {protection, private}])
                  catch error:badarg -> badarg end,
            Parent ! {options_ready, T, Bad, ets:info(T, protection)},
            receive release -> ok end
        end),
        receive
            {options_ready, T, Bad, Unchanged} ->
                Owner ! release,
                receive
                    {'ETS-TRANSFER', T, Owner, Received} ->
                        true = ets:setopts(T, {protection, public}),
                        true = ets:setopts(T, {heir, none}),
                        {Bad, Unchanged, ets:info(T, protection),
                         Received =:= Gift, ets:lookup(T, x), ets:info(T, heir)}
                after 3000 -> error(transfer_timeout)
                end
        after 3000 -> error(options_timeout)
        end
    end),
    %% Fixation preserves deleted-key traversal anchors and its logical state
    %% must be visible through info/2. Reduce the
    %% non-portable pieces (the now/monotonic time + the local pid) to a shape.
    p("info_fixed_state", fun() ->
        T = ets:new(t, [set]), ets:insert(T, [{a, 1}]),
        Unfixed = {ets:info(T, fixed), ets:info(T, safe_fixed),
                   ets:info(T, safe_fixed_monotonic_time)},
        ets:safe_fixtable(T, true),
        FixedShape = case {ets:info(T, fixed), ets:info(T, safe_fixed),
                           ets:info(T, safe_fixed_monotonic_time)} of
            {true, {{_, _, _}, [{P, 1}]}, {Mono, [{P, 1}]}}
              when is_pid(P), is_integer(Mono) -> fixed_ok;
            Other -> {bad, Other}
        end,
        ets:safe_fixtable(T, false),
        Refixed = {ets:info(T, fixed), ets:info(T, safe_fixed)},
        {Unfixed, FixedShape, Refixed}
    end),
    p("info_nested_exit_and_fixed_walk", fun() ->
        T = ets:new(t, [set, public]),
        [ets:insert(T, {K, K}) || K <- lists:seq(1, 6)],
        true = ets:safe_fixtable(T, true),
        true = ets:safe_fixtable(T, true),
        {Time, [{_, 2}]} = ets:info(T, safe_fixed_monotonic_time),
        Parent = self(),
        {Child, Monitor} = spawn_monitor(fun() ->
            true = ets:safe_fixtable(T, true),
            true = ets:safe_fixtable(T, true),
            Parent ! {fixed, self()},
            receive finish -> ok end
        end),
        receive {fixed, Child} -> ok after 3000 -> error(fix_timeout) end,
        {Time, Counts} = ets:info(T, safe_fixed_monotonic_time),
        Walk = fun W('$end_of_table', Acc) -> lists:sort(Acc);
                   W(K, Acc) -> ets:delete(T, K), W(ets:next(T, K), [K | Acc])
               end,
        Seen = Walk(ets:first(T), []),
        Child ! finish,
        receive {'DOWN', Monitor, process, Child, normal} -> ok
        after 3000 -> error(exit_timeout) end,
        {Time, [{_, 2}]} = ets:info(T, safe_fixed_monotonic_time),
        true = ets:safe_fixtable(T, false),
        {Time, [{_, 1}]} = ets:info(T, safe_fixed_monotonic_time),
        true = ets:delete_all_objects(T),
        true = ets:safe_fixtable(T, false),
        {lists:sort([N || {_, N} <- Counts]), Seen, ets:info(T, safe_fixed)}
    end).

%% ---- fun2ms feeding select ----
fun2ms_select() ->
    p("fun2ms_guard", fun() ->
        T = ets:new(t, [set]),
        [ets:insert(T, {N, N * 2}) || N <- lists:seq(1, 5)],
        MS = ets:fun2ms(fun({K, V}) when V > 4 -> {K, V} end),
        lists:sort(ets:select(T, MS))
    end),
    p("fun2ms_dollar", fun() ->
        T = ets:new(t, [ordered_set]),
        [ets:insert(T, {N, v}) || N <- lists:seq(1, 6)],
        MS = ets:fun2ms(fun({K, _}) when K rem 2 =:= 0 -> K end),
        ets:select(T, MS)
    end).

%% ---- error shapes ----
errors() ->
    p("dead_table_badarg", fun() ->
        T = ets:new(t, [set]), ets:delete(T), ets:insert(T, {a, 1})
    end),
    p("bad_matchspec_body_badarg", fun() ->
        T = ets:new(t, [set]), ets:insert(T, {a, 1}),
        ets:select(T, [{'_', [], not_a_list}])
    end),
    p("bad_matchspec_int_badarg", fun() ->
        T = ets:new(t, [set]), ets:insert(T, {a, 1}),
        ets:select(T, [{'_', [], 5}])
    end),
    p("empty_matchspec", fun() ->
        T = ets:new(t, [set]), ets:insert(T, {a, 1}),
        ets:select(T, [])
    end),
    %% ets:info/2 with an unknown key on a LIVE table must raise badarg.
    %% OTP `erl_db.c::ets_info_2` switches on a fixed atom set; any atom not
    %% in that set falls through to BIF_ERROR(BADARG). Regression lock:
    %% DREAM was previously returning `undefined` (the dead-table sentinel)
    %% instead of raising badarg.
    p("info2_bad_key_badarg", fun() ->
        T = ets:new(t, [set]),
        ets:info(T, no_such_ets_info_key_xyz)
    end),
    %% ets:info/2 on a dead table returns `undefined` (not badarg) for ANY key,
    %% including unknown ones -- distinct from the live-table case above.
    p("info2_dead_table_undefined", fun() ->
        ets:info(no_table_named_like_this_xyz_abc, size)
    end).

%% ---- N5 (ADR 0013 section 3): magic references ----
%% OTP 27+: unnamed ets:new/2 tid is a reference; compiled match-spec from
%% ets:match_spec_compile/1 is a reference; is_compiled_ms/1 recognises it.
magic_refs() ->
    p("tid_is_reference", fun() ->
        T = ets:new(t, []),
        {is_reference(T), is_integer(T)}
    end),
    p("tid_ref_round_trip", fun() ->
        T = ets:new(t, [set, public]),
        ets:insert(T, {k, 99}),
        [{k, V}] = ets:lookup(T, k),
        V
    end),
    p("compiled_ms_is_reference", fun() ->
        MS = ets:match_spec_compile([{'_', [], [true]}]),
        {is_reference(MS), ets:is_compiled_ms(MS)}
    end),
    p("compiled_ms_false_for_raw", fun() ->
        {ets:is_compiled_ms([{'_', [], [true]}]),
         ets:is_compiled_ms(not_a_compiled_ms)}
    end),
    p("compiled_ms_run", fun() ->
        MS = ets:match_spec_compile([{'$1', [{'>', '$1', 1}], ['$1']}]),
        ets:match_spec_run([1, 2, 3], MS)
    end),
    %% ets:info(T, id) must return the same reference that ets:new/2 returned
    %% (OTP 27+: `tb->common.id` is the magic ref). Regression lock: DREAM was
    %% returning an integer (the internal numeric TableId) instead.
    p("info_id_is_ref", fun() ->
        T = ets:new(t, []),
        Id = ets:info(T, id),
        {is_reference(Id), Id =:= T}
    end).
"#;

/// Write the driver to a temp `.escript` and `chmod +x` it.
fn write_driver() -> TempFile {
    executable_tempfile("ets-adv", ".escript", DRIVER)
}

/// Run the driver under `bin` (prefixing `escript` for the dream subcommand) and
/// return the `tag|term` result lines, in driver order. A result line is exactly
/// `<tag>|<term>` where `<tag>` is a non-empty lowercase / digit / underscore
/// token, which filters out any boot or compiler chatter.
fn run_driver(bin: &Path, prefix_args: &[&str], script: &Path, otp_root: &Path) -> Vec<String> {
    let out = Command::new(bin)
        .args(prefix_args)
        .arg(script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn ets-advanced driver");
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

/// Every advanced ETS operation in the driver produces a byte-identical result
/// on DREAM (`dreamvm escript` -- native `dreamvm-ets` engine) and OTP 29.0.5
/// (`escript`). OTP runs live as a sanity gate; a baseline drift fails loudly
/// rather than silently re-pinning.
///
/// This is the regression lock for the `update_counter/4` and `update_element/4`
/// default-object NIF forms, including the rule that validation failure leaves
/// no default row behind. It also pins `ets:new/2`'s atom-only name and
/// two-element heir option, and the match-spec body validation fix (a non-list
/// body such as `not_a_list` / `5` must raise `badarg`, not silently succeed as
/// a bare expression). It also pins `select_replace/2` atomicity, `update_counter`
/// threshold wrap/clamp, `ordered_set` mixed-type iteration order, the chunked
/// `select/3` + `match/3` + `match_object/3` continuation drain, `fun2ms`
/// match-spec compilation through `select/2`, `ets:info/2` bad-key badarg
/// (live table + unknown key must raise, not return `undefined`), and
/// `ets:info(T, id)` returning the reference tid (not an integer).
#[test]
fn dream_ets_advanced_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: dream_ets_advanced_matches_otp requires mise OTP 29.0.5");
        return;
    };
    let script = write_driver();

    let otp_lines = run_driver(
        &support::tool_bin(&otp_root, "escript"),
        &[],
        &script,
        &otp_root,
    );
    assert!(
        otp_lines.len() >= 40,
        "sanity: OTP 29.0.5 ETS driver emitted too few lines ({}); the driver \
         likely failed before completing -- output:\n{}",
        otp_lines.len(),
        otp_lines.join("\n")
    );

    let dream_lines = run_driver(&support::dream_bin(), &["escript"], &script, &otp_root);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM ETS advanced-op result diverged from OTP 29.0.5 \
         (a divergence routes into the DREAM ETS BIF / match-spec / table engine)"
    );
}
