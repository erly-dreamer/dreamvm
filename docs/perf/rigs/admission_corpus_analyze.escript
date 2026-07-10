#!/usr/bin/env escript
%%! -noshell
%% corpus-analyze.escript OUTCSV BEAMGLOB...
%%
%% Static model of DREAM's JIT native-recursion admission (post lane-S widening)
%% applied to real OTP .beam corpora. See corpus-sizing-report.md for the model
%% and its caveats. MEASURE-ONLY: reads .beam via OTP's own beam_disasm, never
%% runs DREAM.

-mode(compile).

%% ----- hot-module proxy (BEAM-hot compute modules) -------------------------
hot_modules() ->
    sets:from_list([
        %% stdlib collections / text / scan-parse
        lists, maps, dict, orddict, gb_trees, gb_sets, sets, ordsets, sofs,
        string, binary, re, proplists, unicode, base64, queue, array,
        digraph, digraph_utils, math, erl_scan, erl_parse, erl_anno,
        erl_lint, erl_eval, erl_pp, erl_expand_records, io_lib, io_lib_format,
        io_lib_pretty, erl_internal, calendar, filename, zip,
        %% compiler passes
        beam_ssa, beam_ssa_opt, beam_ssa_type, beam_ssa_codegen,
        beam_ssa_pre_codegen, beam_ssa_bsm, beam_ssa_dead, beam_ssa_recv,
        beam_ssa_bc_size, beam_ssa_throw, beam_core_to_ssa,
        beam_kernel_to_ssa, beam_disasm, beam_asm, beam_validator, beam_jump,
        beam_trim, beam_flatten, beam_a, beam_z, beam_clean, beam_dict,
        beam_utils, beam_block, beam_call_types, beam_bounds, beam_types,
        beam_digraph, sys_core_fold, sys_core_alias, cerl, cerl_clauses,
        cerl_trees, core_lib, v3_core, erl_bifs, compile, sys_core_inline
    ]).

hot_factor(Mod, Hot) ->
    case sets:is_element(Mod, Hot) of true -> 8; false -> 1 end.

main([OutCsv | Globs]) ->
    Hot = hot_modules(),
    Beams = lists:usort(lists:flatmap(fun filelib:wildcard/1, Globs)),
    {ok, F} = file:open(OutCsv, [write]),
    io:format(F, "module,fn,arity,ncode,scc_size,shape,category,reason_class,reason,uses_w1,uses_w2,hot,weight~n", []),
    Acc0 = #{mods => 0, funs => 0, rec => 0, rows => []},
    Acc = lists:foldl(fun(Beam, A) -> do_module(Beam, Hot, F, A) end, Acc0, Beams),
    file:close(F),
    report(Acc, Hot).

do_module(Beam, Hot, F, Acc) ->
    case (catch beam_disasm:file(Beam)) of
        {beam_file, Mod, _Exp, _Attr, _Comp, Fns} ->
            FnTab = build_fntab(Fns),
            Adj = build_adj(Mod, Fns),
            Scc = tarjan(maps:keys(FnTab), Adj),
            HotF = hot_factor(Mod, Hot),
            NFuns = maps:size(FnTab),
            Rows = classify_module(Mod, FnTab, Adj, Scc, HotF),
            lists:foreach(fun(R) -> emit_csv(F, Mod, R) end, Rows),
            RecN = length(Rows),
            Acc#{mods := maps:get(mods, Acc) + 1,
                 funs := maps:get(funs, Acc) + NFuns,
                 rec := maps:get(rec, Acc) + RecN,
                 rows := Rows ++ maps:get(rows, Acc)};
        _ ->
            Acc
    end.

%% ----- function table + call graph ----------------------------------------
build_fntab(Fns) ->
    lists:foldl(fun({function, N, A, _Entry, Code}, M) ->
        M#{{N, A} => #{code => Code, ncode => length(Code)}}
    end, #{}, Fns).

%% adjacency: {F,A} => [ {{F2,A2}, tail::boolean()} ] for LOCAL call edges.
build_adj(Mod, Fns) ->
    lists:foldl(fun({function, N, A, _E, Code}, M) ->
        Edges = lists:foldl(fun(I, Es) ->
            case local_call_edge(Mod, I) of
                {edge, Tgt, Tail} -> [{Tgt, Tail} | Es];
                none -> Es
            end
        end, [], Code),
        M#{{N, A} => lists:usort(Edges)}
    end, #{}, Fns).

local_call_edge(Mod, {call, _Ar, {M, Fn, A}}) when M =:= Mod -> {edge, {Fn, A}, false};
local_call_edge(Mod, {call_only, _Ar, {M, Fn, A}}) when M =:= Mod -> {edge, {Fn, A}, true};
local_call_edge(Mod, {call_last, _Ar, {M, Fn, A}, _D}) when M =:= Mod -> {edge, {Fn, A}, true};
local_call_edge(_, _) -> none.

%% ----- Tarjan SCC ----------------------------------------------------------
%% returns #{ node => SccId } and #{ SccId => [nodes] }
tarjan(Nodes, Adj) ->
    St0 = #{index => 0, stack => [], onstack => #{}, idx => #{},
            low => #{}, sccid => #{}, sccs => #{}, nextscc => 0},
    St = lists:foldl(fun(N, S) ->
        case maps:is_key(N, maps:get(idx, S)) of
            true -> S;
            false -> strongconnect(N, Adj, S)
        end
    end, St0, Nodes),
    {maps:get(sccid, St), maps:get(sccs, St)}.

strongconnect(V, Adj, S0) ->
    I = maps:get(index, S0),
    S1 = S0#{index := I + 1,
             idx := maps:put(V, I, maps:get(idx, S0)),
             low := maps:put(V, I, maps:get(low, S0)),
             stack := [V | maps:get(stack, S0)],
             onstack := maps:put(V, true, maps:get(onstack, S0))},
    Succs = [T || {T, _Tail} <- maps:get(V, Adj, [])],
    S2 = lists:foldl(fun(W, S) ->
        case maps:is_key(W, maps:get(idx, S)) of
            false ->
                SW = strongconnect(W, Adj, S),
                LowV = min(maps:get(V, maps:get(low, SW)),
                           maps:get(W, maps:get(low, SW))),
                SW#{low := maps:put(V, LowV, maps:get(low, SW))};
            true ->
                case maps:get(W, maps:get(onstack, S), false) of
                    true ->
                        LowV = min(maps:get(V, maps:get(low, S)),
                                   maps:get(W, maps:get(idx, S))),
                        S#{low := maps:put(V, LowV, maps:get(low, S))};
                    false -> S
                end
        end
    end, S1, Succs),
    case maps:get(V, maps:get(low, S2)) =:= maps:get(V, maps:get(idx, S2)) of
        true ->
            Id = maps:get(nextscc, S2),
            {Members, S3} = pop_scc(V, S2, []),
            SccId = maps:get(sccid, S3),
            SccId2 = lists:foldl(fun(N, Acc) -> maps:put(N, Id, Acc) end, SccId, Members),
            S3#{sccid := SccId2,
                sccs := maps:put(Id, Members, maps:get(sccs, S3)),
                nextscc := Id + 1};
        false ->
            S2
    end.

pop_scc(V, S, Acc) ->
    [W | Rest] = maps:get(stack, S),
    S2 = S#{stack := Rest,
            onstack := maps:remove(W, maps:get(onstack, S))},
    case W =:= V of
        true -> {[W | Acc], S2};
        false -> pop_scc(V, S2, [W | Acc])
    end.

%% ----- classification ------------------------------------------------------
classify_module(Mod, FnTab, Adj, {SccId, Sccs}, HotF) ->
    Nodes = maps:keys(FnTab),
    lists:filtermap(fun(Node) ->
        Members = maps:get(maps:get(Node, SccId), Sccs),
        SelfLoop = has_self_loop(Node, Adj),
        Recursive = (length(Members) > 1) orelse SelfLoop,
        case Recursive of
            false -> false;
            true ->
                R = classify_fn(Mod, Node, Members, FnTab, Adj, HotF, {SccId, Sccs}),
                {true, R#{mod => Mod}}
        end
    end, Nodes).

has_self_loop(Node, Adj) ->
    lists:any(fun({T, _}) -> T =:= Node end, maps:get(Node, Adj, [])).

classify_fn(_Mod, Node, Members, FnTab, Adj, HotF, SccInfo) ->
    {N, A} = Node,
    Info = maps:get(Node, FnTab),
    NCode = maps:get(ncode, Info),
    MemberSet = sets:from_list(Members),
    %% cycle shape
    HeadCycleCall = any_member_edge_to(Members, Node, Adj, false),  %% nontail edge -> head
    HeadTailMulti = any_member_edge_to([M || M <- Members, M =/= Node], Node, Adj, true),
    SelfTail = lists:any(fun({T, Tail}) -> T =:= Node andalso Tail end, maps:get(Node, Adj, [])),
    Shape =
        case HeadCycleCall orelse HeadTailMulti of
            true -> body_recursive;
            false ->
                case (length(Members) =:= 1) andalso SelfTail of
                    true -> self_tail_s3b;
                    false -> body_recursive  %% defensive; shouldn't occur
                end
        end,
    Base = #{fn => N, arity => A, ncode => NCode, scc_size => length(Members),
             shape => Shape, weight => NCode * HotF, hot => (HotF > 1)},
    %% A function whose OWN body IS the filter-rem-ne-zero shim shape is admitted
    %% as a HEAD by compile_list_filter_rem_ne_zero (checked before recursion_scc),
    %% independent of lane S. Classify it as shim_accept, not via the buckets.
    case filter_rem_ne_zero(maps:get(code, Info)) of
        true ->
            Base#{shape => shim_head, category => shim_accept,
                  reason_class => none, reason => none, blockers => [],
                  detail => [], uses_w1 => false, uses_w2 => false};
        false ->
            classify_fn_shape(Base, Shape, Node, Members, MemberSet, Info, FnTab, Adj, SccInfo)
    end.

classify_fn_shape(Base, Shape, Node, Members, MemberSet, Info, FnTab, Adj, SccInfo) ->
    case Shape of
        self_tail_s3b ->
            %% orthogonal to lane S (leaf/S3b path). Report opcode-cleanliness as
            %% a proxy but do not fold into the recursion acceptance buckets.
            Clean = s3b_clean(maps:get(code, Info)),
            Cat = case Clean of true -> s3b_accept_proxy; false -> s3b_reject_proxy end,
            Base#{category => Cat, reason_class => none, reason => none,
                  blockers => [], detail => [], uses_w1 => false, uses_w2 => false};
        body_recursive ->
            %% Collect the FULL blocker set (never short-circuit) so we can do
            %% marginal-unlock analysis: forward-closure cap + every member's
            %% opcode reject classes + call-out single-shot failure.
            Fwd = forward_closure(Node, Adj),
            CapBlocked = sets:size(Fwd) > 8,
            {OpClasses, W1, Callouts0, Detail} = scan_members_full(Members, MemberSet, FnTab),
            Callouts = lists:usort(Callouts0),
            CalloutBad = case check_callouts(Callouts, FnTab, Adj, SccInfo) of
                             ok -> false; {reject, _} -> true
                         end,
            Blk0 = OpClasses,
            Blk1 = case CapBlocked of true -> sets:add_element(scc_size, Blk0); false -> Blk0 end,
            Blk2 = case CalloutBad of true -> sets:add_element(callout, Blk1); false -> Blk1 end,
            Blockers = Blk2,
            case sets:size(Blockers) =:= 0 of
                true ->
                    W2 = Callouts =/= [],
                    Cat = case W1 orelse W2 of true -> newly_accepted; false -> pre_widening end,
                    Base#{category => Cat, reason_class => none, reason => none,
                          blockers => [], detail => [], uses_w1 => W1, uses_w2 => W2};
                false ->
                    BlkList = lists:sort(sets:to_list(Blockers)),
                    Primary = primary_reason(BlkList),
                    Base#{category => rejected, reason_class => Primary,
                          reason => string:join([atom_to_list(B) || B <- BlkList], "+"),
                          blockers => BlkList, detail => sets:to_list(Detail),
                          uses_w1 => false, uses_w2 => false}
            end
    end.

%% Priority for the single "primary" label: opcode/structural blockers that are
%% NOT liftable by widening rank above the liftable ones, so the primary reason
%% points at the real obstacle rather than the cap when both are present.
primary_reason(BlkList) ->
    Order = [receive_op, exception, fun_call, ext_call, bit_syntax, float_op,
             update_record, err_terminal, cmp_op, trim, jump, bif0,
             callonly_nonmember, callonly_yopen, callout, yreg, scc_size, other],
    case [C || C <- Order, lists:member(C, BlkList)] of
        [P | _] -> P;
        [] -> hd(BlkList)
    end.

%% Scan every member, unioning reject classes; collect W1 usage + nonmember calls
%% + fine-grained reason strings (for the yreg-position drill-down).
scan_members_full(Members, MemberSet, FnTab) ->
    lists:foldl(fun(M, {Cls, W1, Co, Det}) ->
        Info = maps:get(M, FnTab),
        {Cls2, W1b, Co2, Det2} = scan_member_full(maps:get(code, Info), MemberSet),
        {sets:union(Cls, Cls2), W1 orelse W1b, Co ++ Co2, sets:union(Det, Det2)}
    end, {sets:new(), false, [], sets:new()}, Members).

scan_member_full(Code, MS) -> smf(Code, MS, 0, sets:new(), false, [], sets:new()).
smf([], _MS, _Y, Cls, W1, Co, Det) -> {Cls, W1, lists:reverse(Co), Det};
smf([I | Rest], MS, Y, Cls, W1, Co, Det) ->
    case classify_instr(I, MS, Y) of
        {reject, C, R} ->
            smf(Rest, MS, Y, sets:add_element(C, Cls), W1, Co, sets:add_element(R, Det));
        {ok, Y2, W1b, MaybeCall} ->
            Co2 = case MaybeCall of {callout, T} -> [T | Co]; none -> Co end,
            smf(Rest, MS, Y2, Cls, W1 orelse W1b, Co2, Det)
    end.

any_member_edge_to(Members, Target, Adj, WantTail) ->
    lists:any(fun(M) ->
        lists:any(fun({T, Tail}) -> T =:= Target andalso Tail =:= WantTail end,
                  maps:get(M, Adj, []))
    end, Members).

forward_closure(Start, Adj) ->
    fc([Start], Adj, sets:new()).
fc([], _Adj, Seen) -> Seen;
fc([N | Rest], Adj, Seen) ->
    case sets:is_element(N, Seen) of
        true -> fc(Rest, Adj, Seen);
        false ->
            Seen2 = sets:add_element(N, Seen),
            Succs = [T || {T, _} <- maps:get(N, Adj, [])],
            fc(Succs ++ Rest, Adj, Seen2)
    end.

%% classify_instr -> {reject,Class,Reason} | {ok, NewY, UsesW1, CallOut}
classify_instr(I, MS, Y) ->
    case I of
        %% frame ops
        {allocate, S, _L} -> {ok, Y + S, false, none};
        {allocate_zero, S, _L} -> {ok, Y + S, false, none};
        {allocate_heap, S, _H, _L} -> {ok, Y + S, false, none};
        {allocate_heap_zero, S, _H, _L} -> {ok, Y + S, false, none};
        {deallocate, D} -> {ok, max(0, Y - D), false, none};
        {init_yregs, _} -> {ok, Y, false, none};
        {label, _} -> {ok, Y, false, none};
        {line, _} -> {ok, Y, false, none};
        {func_info, _, _, _} -> {ok, Y, false, none};
        return -> {ok, Y, false, none};
        {test_heap, _, _} -> {ok, Y, false, none};
        {move, _, _} -> {ok, Y, false, none};   %% all Y combos supported
        %% local calls
        {call, _Ar, {_M, Fn, A}} ->
            case sets:is_element({Fn, A}, MS) of
                true -> {ok, Y, false, none};       %% member Call (non-tail)
                false -> {ok, Y, false, {callout, {Fn, A}}} %% W2 nonmember Call
            end;
        {call_only, _Ar, {_M, Fn, A}} ->
            tail_call(Fn, A, MS, Y);
        {call_last, _Ar, {_M, Fn, A}, D} ->
            tail_call(Fn, A, MS, max(0, Y - D));
        %% external / fun / apply -> reject (unless static ++)
        {call_ext, 2, {extfunc, erlang, '++', 2}} -> {ok, Y, false, none};
        %% W3b: never-returning call-out to erlang:error/1 / nif_error/1 -- a
        %% single-shot call that can only raise; the existing deopt/unwind path
        %% re-runs and raises faithfully, so it no longer blocks admission.
        {call_ext, 1, {extfunc, erlang, error, 1}} -> {ok, Y, false, none};
        {call_ext, 1, {extfunc, erlang, nif_error, 1}} -> {ok, Y, false, none};
        {call_ext_only, 1, {extfunc, erlang, error, 1}} -> {ok, Y, false, none};
        {call_ext_only, 1, {extfunc, erlang, nif_error, 1}} -> {ok, Y, false, none};
        {call_ext, _, _} -> {reject, ext_call, "CallExt"};
        {call_ext_only, _, _} -> {reject, ext_call, "CallExtOnly"};
        {call_ext_last, _, _, _} -> {reject, ext_call, "CallExtLast"};
        {call_fun, _} -> {reject, fun_call, "CallFun"};
        {call_fun2, _, _, _} -> {reject, fun_call, "CallFun2"};
        {make_fun2, _} -> {reject, fun_call, "MakeFun2"};
        {make_fun3, _, _, _} -> {reject, fun_call, "MakeFun3"};
        {apply, _} -> {reject, fun_call, "Apply"};
        {apply_last, _, _} -> {reject, fun_call, "ApplyLast"};
        %% exceptions
        {'catch', _, _} -> {reject, exception, "Catch"};
        {catch_end, _} -> {reject, exception, "CatchEnd"};
        {'try', _, _} -> {reject, exception, "Try"};
        {try_case, _} -> {reject, exception, "TryCase"};
        {try_end, _} -> {reject, exception, "TryEnd"};
        {try_case_end, _} -> {reject, exception, "TryCaseEnd"};
        {raise, _, _} -> {reject, exception, "Raise"};
        raw_raise -> {reject, exception, "RawRaise"};
        build_stacktrace -> {reject, exception, "BuildStacktrace"};
        %% receive / message
        {loop_rec, _, _} -> {reject, receive_op, "LoopRec"};
        {loop_rec_end, _} -> {reject, receive_op, "LoopRecEnd"};
        remove_message -> {reject, receive_op, "RemoveMessage"};
        {wait, _} -> {reject, receive_op, "Wait"};
        {wait_timeout, _, _} -> {reject, receive_op, "WaitTimeout"};
        timeout -> {reject, receive_op, "Timeout"};
        send -> {reject, receive_op, "Send"};
        {recv_marker_reserve, _} -> {reject, receive_op, "RecvMarker"};
        {recv_marker_bind, _, _} -> {reject, receive_op, "RecvMarker"};
        {recv_marker_clear, _} -> {reject, receive_op, "RecvMarker"};
        {recv_marker_use, _} -> {reject, receive_op, "RecvMarker"};
        %% control / error terminals
        {jump, _} -> {reject, jump, "Jump"};
        {case_end, _} -> {reject, err_terminal, "CaseEnd"};
        {badmatch, _} -> {reject, err_terminal, "BadMatch"};
        if_end -> {reject, err_terminal, "IfEnd"};
        {badrecord, _} -> {reject, err_terminal, "BadRecord"};
        {trim, _, _} -> {reject, trim, "Trim"};
        {update_record, _, _, _, _, _} -> {reject, update_record, "UpdateRecord"};
        {update_record, _, _, _, _} -> {reject, update_record, "UpdateRecord"};
        %% float ops
        {fmove, _, _} -> {reject, float_op, "Fmove"};
        {fconv, _, _} -> {reject, float_op, "Fconv"};
        {fadd, _, _, _, _} -> {reject, float_op, "Float"};
        {fsub, _, _, _, _} -> {reject, float_op, "Float"};
        {fmul, _, _, _, _} -> {reject, float_op, "Float"};
        {fdiv, _, _, _, _} -> {reject, float_op, "Float"};
        {fnegate, _, _} -> {reject, float_op, "Float"};
        %% bit syntax construction / misc
        {bs_create_bin, _, _, _, _, _, _} -> {reject, bit_syntax, "BsCreateBin"};
        {bs_init_writable} -> {reject, bit_syntax, "BsInitWritable"};
        bs_init_writable -> {reject, bit_syntax, "BsInitWritable"};
        {bs_get_tail, _, _, _} -> {reject, bit_syntax, "BsGetTail"};
        {bs_set_position, _, _} -> {reject, bit_syntax, "BsSetPosition"};
        {bs_get_position, _, _, _} -> {reject, bit_syntax, "BsGetPosition"};
        {bs_start_match4, _, _, _, _} -> {reject, bit_syntax, "BsStartMatch4"};
        {bs_match, _, _, _} -> {reject, bit_syntax, "BsMatch"};
        nif_start -> {reject, other, "NifStart"};
        on_load -> {reject, other, "OnLoad"};
        %% data ops with Y-register rules
        {get_tuple_element, Src, _Idx, Dst} ->
            {ok, Y, is_y(Src) orelse is_y(Dst), none};   %% W3: Y src/dst widen
        {get_hd, Src, Dst} -> yreg_reject([Src, Dst], yreg, "GetHd-YReg", Y);
        {get_tl, Src, Dst} -> yreg_reject([Src, Dst], yreg, "GetTl-YReg", Y);
        {get_list, Src, Hd, Tl} ->
            case is_y(Src) of
                true -> {reject, yreg, "GetList-YRegSrc"};
                false ->
                    W1 = is_y(Hd) orelse is_y(Tl),   %% Y dest = lane-S widen
                    {ok, Y, W1, none}
            end;
        {put_list, Hd, Tl, Dst} ->
            case is_y(Dst) of
                true -> {reject, yreg, "PutList-YRegDst"};
                false ->
                    W1 = is_y(Hd) orelse is_y(Tl),   %% Y source = lane-S widen
                    {ok, Y, W1, none}
            end;
        {put_tuple2, Dst, {list, Elems}} ->
            {ok, Y, lists:any(fun is_y/1, [Dst | Elems]), none}; %% W3: Y dst/elem widen
        {swap, Ra, Rb} -> {ok, Y, is_y(Ra) orelse is_y(Rb), none}; %% W3: Y operand widen
        {get_map_elements, _Fail, Src, {list, KVs}} ->
            yreg_reject([Src | KVs], yreg, "GetMapElements-YReg", Y);
        {has_map_fields, _Fail, Src, {list, Keys}} ->
            yreg_reject([Src | Keys], yreg, "HasMapFields-YReg", Y);
        {put_map_assoc, _Fail, Src, Dst, _Live, {list, KVs}} ->
            yreg_reject([Src, Dst | KVs], yreg, "PutMap-YReg", Y);
        {put_map_exact, _Fail, Src, Dst, _Live, {list, KVs}} ->
            yreg_reject([Src, Dst | KVs], yreg, "PutMap-YReg", Y);
        {select_val, Src, _Fail, {list, _}} ->
            yreg_reject([Src], yreg, "SelectVal-YReg", Y);
        {select_tuple_arity, Src, _Fail, {list, _}} ->
            yreg_reject([Src], yreg, "SelectTupleArity-YReg", Y);
        {bif, Name, _Fail, Args, Dst} ->
            case Args of
                [] -> {reject, bif0, "Bif0"};
                _ -> pdict_reject(Name, [Dst | Args], Y)  %% bif Y ok, but pdict reject
            end;
        {gc_bif, _Name, _Fail, _Live, _Args, _Dst} -> {ok, Y, false, none};
        {bif0, _Name, _Dst} -> {reject, bif0, "Bif0"};
        %% type tests (wrapped in {test,...})
        {test, TN, _Fail, Args} -> classify_test(TN, Args, Y);
        {test, TN, _Fail, _Live, Args} -> classify_test(TN, Args, Y);
        %% anything else
        Other ->
            Tag = if is_tuple(Other) -> element(1, Other); true -> Other end,
            {reject, other, "Other:" ++ atom_to_list_safe(Tag)}
    end.

tail_call(Fn, A, MS, Y) ->
    case sets:is_element({Fn, A}, MS) of
        false -> {reject, callonly_nonmember, "recursion-call-only-nonmember"};
        true ->
            case Y =:= 0 of
                true -> {ok, 0, false, none};
                false -> {reject, callonly_yopen, "recursion-call-only-y-open"}
            end
    end.

%% pdict bifs stay interpreter-only
pdict_reject(Name, _Regs, Y) ->
    case lists:member(Name, ['get', 'put', 'erase', 'get_keys']) of
        true -> {reject, pdict, "Bif-pdict"};
        false -> {ok, Y, false, none}
    end.

classify_test(TN, Args0, Y) ->
    Args = case Args0 of
               {list, L} -> L;
               L when is_list(L) -> L;
               Other -> [Other]
           end,
    Bin = lists:member(TN, [bs_match_string, bs_skip_bits2, bs_test_tail2,
                            bs_test_unit, bs_get_integer2, bs_get_binary2,
                            bs_get_float2, bs_get_utf8, bs_get_utf16,
                            bs_get_utf32, bs_skip_utf8, bs_skip_utf16,
                            bs_skip_utf32, bs_start_match2, bs_start_match3,
                            bs_get_position]),
    Cmp2 = lists:member(TN, [is_eq_exact, is_ge, is_lt]),
    Bad = lists:member(TN, [is_ne_exact, is_eq, is_ne, is_record]),
    %% W3b: is_tuple / test_arity admit a Y-register src (the keywalk shape:
    %% a Y-saved tuple guard-tested after a call). The shim decodes the Y slot
    %% via decode_operand, so the Y src no longer blocks.
    YOkTest = lists:member(TN, [is_tuple, test_arity]),
    if
        Bin -> {reject, bit_syntax, "BsTest:" ++ atom_to_list(TN)};
        Bad -> {reject, cmp_op, atom_to_list(TN)};
        YOkTest -> {ok, Y, false, none};
        Cmp2 ->
            %% both operands must be non-Y
            case lists:any(fun is_y/1, Args) of
                true -> {reject, yreg, atom_to_list(TN) ++ "-YReg"};
                false -> {ok, Y, false, none}
            end;
        true ->
            %% single-source type test cohort: src is first arg; reject if Y
            case Args of
                [Src | _] ->
                    case is_y(Src) of
                        true -> {reject, yreg, atom_to_list(TN) ++ "-YReg"};
                        false -> {ok, Y, false, none}
                    end;
                [] -> {ok, Y, false, none}
            end
    end.

yreg_reject(Regs, Cls, R, Y) ->
    case lists:any(fun is_y/1, Regs) of
        true -> {reject, Cls, R};
        false -> {ok, Y, false, none}
    end.

is_y({y, _}) -> true;
is_y({tr, R, _}) -> is_y(R);
is_y(_) -> false.

atom_to_list_safe(A) when is_atom(A) -> atom_to_list(A);
atom_to_list_safe(X) -> lists:flatten(io_lib:format("~p", [X])).

%% ----- call-out single-shot check (W2) -------------------------------------
check_callouts([], _FnTab, _Adj, _SccInfo) -> ok;
check_callouts([C | Rest], FnTab, Adj, SccInfo) ->
    case single_shot_ok(C, FnTab, Adj, SccInfo, sets:new(), 0) of
        true -> check_callouts(Rest, FnTab, Adj, SccInfo);
        false -> {reject, "call-out-not-single-shot"}
    end.

single_shot_ok(Fn, FnTab, Adj, {SccId, Sccs} = SccInfo, Visited, Depth) ->
    case Depth > 8 orelse sets:is_element(Fn, Visited) of
        true -> false;
        false ->
            case maps:is_key(Fn, FnTab) of
                false -> false;  %% unresolved
                true ->
                    Code = maps:get(code, maps:get(Fn, FnTab)),
                    %% callee_is_single_shot checks the filter-rem-ne-zero shim
                    %% FIRST -- its own IR carries a self-tail backedge, so it
                    %% must be recognised before the !recursive / backedge check.
                    case filter_rem_ne_zero(Code) of
                        true -> true;
                        false ->
                            Members = maps:get(maps:get(Fn, SccId), Sccs),
                            Recursive = (length(Members) > 1) orelse has_self_loop(Fn, Adj),
                            case Recursive of
                                true -> false;  %% requires !recursive
                                false ->
                                    V2 = sets:add_element(Fn, Visited),
                                    leaf_clean(Code, FnTab, Adj, SccInfo, V2, Depth)
                            end
                    end
            end
    end.

%% Detect the exact `[X || X <- Xs, X rem P =/= 0]` list-comprehension helper
%% that lane S's `compile_list_filter_rem_ne_zero` shim compiles as a single-shot
%% native callee. Hyper-specific 17-instruction shape (registers + layout must
%% match); mirrors list_filter_rem_ne_zero_plan in compiler.rs.
filter_rem_ne_zero(Code) ->
    case body_slice(Code) of
        [{label, _Entry},
         {test, is_nonempty_list, {f, FailNil}, [{x, 0}]},
         {get_list, {x, 0}, {x, 2}, {x, 0}},
         {gc_bif, 'rem', {f, RemFail}, _, [{x, 2}, {x, 1}], {x, 3}},
         {test, is_ne_exact, {f, NeFail}, [Arg3, {integer, 0}]},
         {allocate, 1, _},
         {move, {x, 2}, {y, 0}},
         {call, 2, Self},
         {test_heap, 2, 1},
         {put_list, {y, 0}, {x, 0}, {x, 0}},
         {deallocate, 1},
         return,
         {label, SkipL},
         {call_only, 2, Self2},
         {label, NilL},
         {test, is_nil, _, [{x, 0}]},
         return
         | _] ->
            unwrap_reg(Arg3) =:= {x, 3}
                andalso RemFail =:= NeFail
                andalso SkipL =:= NeFail
                andalso NilL =:= FailNil
                andalso Self =:= Self2
                andalso is_tuple(Self) andalso tuple_size(Self) =:= 3;
        _ -> false
    end.

unwrap_reg({tr, R, _}) -> R;
unwrap_reg(R) -> R.

body_slice([{func_info, _, _, _} | T]) -> T;
body_slice([_ | T]) -> body_slice(T);
body_slice([]) -> [].

%% leaf admissibility: opcode-clean AND local (nontail/tail) calls recurse into
%% single_shot_ok. Conservative: any reject in the recursion whitelist -> not clean.
leaf_clean([], _FnTab, _Adj, _SccInfo, _V, _D) -> true;
leaf_clean([I | Rest], FnTab, Adj, SccInfo, V, D) ->
    case I of
        {call, _, {_M, Fn, A}} ->
            case single_shot_ok({Fn, A}, FnTab, Adj, SccInfo, V, D + 1) of
                true -> leaf_clean(Rest, FnTab, Adj, SccInfo, V, D);
                false -> false
            end;
        {call_only, _, {_M, Fn, A}} ->
            case single_shot_ok({Fn, A}, FnTab, Adj, SccInfo, V, D + 1) of
                true -> leaf_clean(Rest, FnTab, Adj, SccInfo, V, D);
                false -> false
            end;
        {call_last, _, {_M, Fn, A}, _} ->
            case single_shot_ok({Fn, A}, FnTab, Adj, SccInfo, V, D + 1) of
                true -> leaf_clean(Rest, FnTab, Adj, SccInfo, V, D);
                false -> false
            end;
        _ ->
            %% reuse the member classifier with an empty member set: any local
            %% call was handled above, so a leftover {callout,_} cannot occur here.
            case classify_instr(I, sets:new(), 0) of
                {reject, _, _} -> false;
                {ok, _, _, _} -> leaf_clean(Rest, FnTab, Adj, SccInfo, V, D)
            end
    end.

%% ----- S3b (pure self-tail) opcode proxy -----------------------------------
%% Approximate: body passes the recursion whitelist (self-tail call to self ok).
s3b_clean(Code) ->
    lists:all(fun(I) ->
        case I of
            {call_only, _, _} -> true;   %% self-tail
            {call_last, _, _, _} -> true;
            _ ->
                case classify_instr(I, sets:new(), 0) of
                    {reject, _, _} -> false;
                    _ -> true
                end
        end
    end, Code).

%% ----- output --------------------------------------------------------------
emit_csv(F, Mod, R) ->
    io:format(F, "~p,~p,~p,~p,~p,~p,~p,~p,~s,~p,~p,~p,~p~n",
        [Mod, maps:get(fn, R), maps:get(arity, R), maps:get(ncode, R),
         maps:get(scc_size, R), maps:get(shape, R), maps:get(category, R),
         maps:get(reason_class, R), reason_str(maps:get(reason, R)),
         maps:get(uses_w1, R), maps:get(uses_w2, R), maps:get(hot, R),
         maps:get(weight, R)]).

reason_str(none) -> "none";
reason_str(S) when is_list(S) -> S;
reason_str(X) -> lists:flatten(io_lib:format("~p", [X])).

report(#{mods := M, funs := Fu, rec := Rc, rows := Rows}, _Hot) ->
    io:format("~n================ CORPUS SIZING (static model) ================~n"),
    io:format("modules=~p  functions=~p  recursive_functions=~p~n", [M, Fu, Rc]),
    Body = [R || R <- Rows, maps:get(shape, R) =:= body_recursive],
    S3b = [R || R <- Rows, maps:get(shape, R) =:= self_tail_s3b],
    Shim = [R || R <- Rows, maps:get(shape, R) =:= shim_head],
    io:format("body_recursive=~p  self_tail_s3b=~p  filter_shim_head=~p~n",
              [length(Body), length(S3b), length(Shim)]),

    io:format("~n-- BODY-RECURSIVE acceptance (recursion mode target) --~n"),
    print_buckets(Body),

    Rej = [R || R <- Body, maps:get(category, R) =:= rejected],

    io:format("~n-- PRIMARY reject reason (real-obstacle ranked) by count --~n"),
    print_class_hist(Rej, count),
    io:format("~n-- PRIMARY reject reason by weight --~n"),
    print_class_hist(Rej, weight),

    io:format("~n-- BLOCKER PRESENCE (fn has this blocker anywhere) by count --~n"),
    print_presence(Rej, count),
    io:format("~n-- BLOCKER PRESENCE by weight --~n"),
    print_presence(Rej, weight),

    io:format("~n-- MARGINAL UNLOCK: fns whose ONLY blocker is this class --~n"),
    io:format("   (lifting exactly this class would admit them)~n"),
    print_marginal(Rej, count),
    io:format("~n-- MARGINAL UNLOCK by weight --~n"),
    print_marginal(Rej, weight),

    io:format("~n-- YREG-ONLY drill-down: which Y-position blocks (the next Y lever) --~n"),
    YregOnly = [R || R <- Rej, maps:get(blockers, R) =:= [yreg]],
    YTab = lists:foldl(fun(R, Outer) ->
        lists:foldl(fun(D, Inner) ->
            case is_list(D) andalso string:find(D, "YReg") =/= nomatch of
                true -> maps:update_with(D, fun(X) -> X + 1 end, 1, Inner);
                false -> Inner
            end
        end, Outer, maps:get(detail, R))
    end, #{}, YregOnly),
    lists:foreach(fun({D, C}) -> io:format("  ~-28s ~5B~n", [D, C]) end,
        lists:reverse(lists:keysort(2, maps:to_list(YTab)))),

    io:format("~n-- CAP interaction --~n"),
    CapBlk = [R || R <- Rej, lists:member(scc_size, maps:get(blockers, R))],
    CapOnly = [R || R <- CapBlk, maps:get(blockers, R) =:= [scc_size]],
    io:format("cap-blocked total          ~p (weight ~p)~n",
              [length(CapBlk), sumw(CapBlk)]),
    io:format("cap is the ONLY blocker    ~p (weight ~p)~n",
              [length(CapOnly), sumw(CapOnly)]),

    io:format("~n-- SELF-TAIL (S3b, orthogonal to lane S) proxy --~n"),
    S3bAcc = length([R || R <- S3b, maps:get(category, R) =:= s3b_accept_proxy]),
    io:format("opcode-clean (S3b would accept) ~p / ~p~n", [S3bAcc, length(S3b)]),

    io:format("~n-- TOP-20 hottest still-rejected body-recursive --~n"),
    Top = lists:sublist(lists:reverse(lists:keysort(1,
             [{maps:get(weight, R), R} || R <- Rej])), 20),
    lists:foreach(fun({W, R}) ->
        io:format("  w=~6B ~-20s ~w/~w  [~s]~n",
            [W, atom_to_list(maps:get(mod, R, '?')), maps:get(fn, R),
             maps:get(arity, R), reason_str(maps:get(reason, R))])
    end, Top).

sumw(Rows) -> lists:sum([maps:get(weight, R) || R <- Rows]).

print_presence(Rows, Mode) ->
    Classes = all_classes(Rows),
    Rank = [{C, presence_val(C, Rows, Mode)} || C <- Classes],
    L = lists:reverse(lists:keysort(2, Rank)),
    Denom = length(Rows),
    DenomW = sumw(Rows),
    lists:foreach(fun({C, V}) ->
        Base = case Mode of count -> Denom; weight -> DenomW end,
        io:format("  ~-20w ~8B (~5.1f% of rejected)~n", [C, V, pct(V, Base)])
    end, L).

presence_val(C, Rows, Mode) ->
    lists:sum([case Mode of count -> 1; weight -> maps:get(weight, R) end
               || R <- Rows, lists:member(C, maps:get(blockers, R))]).

print_marginal(Rows, Mode) ->
    Classes = all_classes(Rows),
    Rank = [{C, marginal_val(C, Rows, Mode)} || C <- Classes],
    L = lists:reverse(lists:keysort(2, [{C, V} || {C, V} <- Rank, V > 0])),
    lists:foreach(fun({C, V}) ->
        io:format("  ~-20w ~8B~n", [C, V])
    end, L).

marginal_val(C, Rows, Mode) ->
    lists:sum([case Mode of count -> 1; weight -> maps:get(weight, R) end
               || R <- Rows, maps:get(blockers, R) =:= [C]]).

all_classes(Rows) ->
    lists:usort(lists:flatten([maps:get(blockers, R) || R <- Rows])).

print_buckets(Rows) ->
    Total = length(Rows),
    TotalW = lists:sum([maps:get(weight, R) || R <- Rows]),
    Cats = [pre_widening, newly_accepted, rejected],
    lists:foreach(fun(C) ->
        Rs = [R || R <- Rows, maps:get(category, R) =:= C],
        N = length(Rs),
        W = lists:sum([maps:get(weight, X) || X <- Rs]),
        io:format("  ~-16w  count ~5B (~5.1f%)   weight ~8B (~5.1f%)~n",
            [C, N, pct(N, Total), W, pct(W, TotalW)])
    end, Cats).

print_class_hist(Rows, Mode) ->
    Tab = lists:foldl(fun(R, M) ->
        K = maps:get(reason_class, R),
        V = case Mode of count -> 1; weight -> maps:get(weight, R) end,
        maps:update_with(K, fun(X) -> X + V end, V, M)
    end, #{}, Rows),
    L = lists:reverse(lists:keysort(2, maps:to_list(Tab))),
    Total = lists:sum([V || {_, V} <- L]),
    lists:foreach(fun({K, V}) ->
        io:format("  ~-20w ~8B (~5.1f%)~n", [K, V, pct(V, Total)])
    end, L).

pct(_, 0) -> 0.0;
pct(A, B) -> 100.0 * A / B.
