//! Trace-pattern profile validation and dual-publication differential.
//!
//! OTP validates flags, compiles real source, rejects source paired only with
//! a profile class, and only then validates the subject. The same publication
//! helper also has to update independently selected `local`, `meta`, and
//! profile surfaces. This probe pins that ordering, proves that retained meta
//! state cannot pollute ordinary call tracing, and exercises `false`, `pause`,
//! and `restart` through every exposed funnel. It also pins narrow profile
//! operations underneath a broader wildcard for every profile class.
//!
//! The `shared_breakpoint_*` rows pin OTP's one-`GenericBp`-per-function rule
//! (`beam_bp.c::set_function_break`): `pause` and `restart` install nothing on
//! a function without a breakpoint, but on a function that already carries
//! another local, meta, or profile class they materialize the absent class
//! ACTIVE, for every ordered class pair, after `local`, after `meta`, within
//! one call (`local` is visited before the profile classes), and per function
//! under a wildcard. Meta read-back is a documented DREAM gap, so those rows
//! read only the ordinary and profile surfaces.

mod support;

use dreamvm_test_toolchain::OtpInstallation;
use support::{run_dream_escript, run_otp_escript};

fn canonical_otp() -> Option<OtpInstallation> {
    let otp = match OtpInstallation::discover() {
        Ok(otp) => otp,
        Err(error) if error.is_absent() => {
            eprintln!("SKIP: trace-profile differential requires pinned OTP: {error}");
            return None;
        }
        Err(error) => panic!("pinned OTP discovery failed: {error}"),
    };
    otp.require_pinned_version()
        .expect("trace-profile oracle must use the workspace OTP pin");
    otp.require_canonical_beam()
        .expect("trace-profile oracle must be C BEAM");
    Some(otp)
}

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell

-export([target_a/1, target_b/1, target_c/1, target_d/1,
         target_e/1, target_f/1, target_g/1, target_h/1,
         shared_t/1, shared_u/1]).

print(Tag, Value) -> io:format("~s|~0p~n", [Tag, Value]).

reason(Fun) ->
    try Fun() of
        _ -> ok
    catch
        error:Reason -> Reason
    end.

error_cause(Stack) ->
    case Stack of
        [{_, _, _, Info} | _] ->
            ErrorInfo = proplists:get_value(error_info, Info, #{}),
            case is_map(ErrorInfo) of
                true -> maps:get(cause, ErrorInfo, none);
                false -> none
            end;
        _ -> none
    end.

reason_cause(Fun) ->
    try Fun() of
        _ -> ok
    catch
        error:Reason:Stack -> {Reason, error_cause(Stack)}
    end.

nested_or(Depth) ->
    lists:foldl(
      fun(N, Acc) -> {'or', {'=:=', N, '$1'}, Acc} end,
      true,
      lists:seq(1, Depth)).

value({_, Value}) -> Value.

ordinary_pattern_absent(MFA) ->
    value(erlang:trace_info(MFA, traced)) =:= false andalso
    value(erlang:trace_info(MFA, match_spec)) =:= false.

profile_present(MFA, Class) ->
    value(erlang:trace_info(MFA, Class)) =/= false.

session_profile_present(Session, MFA, Class) ->
    value(trace:info(Session, MFA, Class)) =/= false.

state(MFA) ->
    {erlang:trace_info(MFA, traced),
     erlang:trace_info(MFA, match_spec),
     erlang:trace_info(MFA, call_count),
     erlang:trace_info(MFA, call_time),
     erlang:trace_info(MFA, call_memory)}.

profile_short_forms(MFA, Source, Class) ->
    True = reason(fun() -> erlang:trace_pattern(MFA, true, [Class]) end),
    TruePresent = profile_present(MFA, Class),
    erlang:trace_pattern(MFA, false, [Class]),
    Nil = reason(fun() -> erlang:trace_pattern(MFA, [], [Class]) end),
    NilPresent = profile_present(MFA, Class),
    SourceError = reason_cause(
                    fun() -> erlang:trace_pattern(MFA, Source, [Class]) end),
    SourcePreserved = profile_present(MFA, Class),
    erlang:trace_pattern(MFA, false, [Class]),
    {Class, True, TruePresent, Nil, NilPresent,
     SourceError, SourcePreserved}.

dual_surface(MFA, Source, Scope, Class) ->
    Flags = [Scope, Class],
    Set = reason(fun() -> erlang:trace_pattern(MFA, Source, Flags) end),
    SetTrace = case Scope of
                   local -> value(erlang:trace_info(MFA, traced)) =:= local;
                   meta -> ordinary_pattern_absent(MFA)
               end,
    SetProfile = profile_present(MFA, Class),
    Pause = reason(fun() -> erlang:trace_pattern(MFA, pause, Flags) end),
    PauseTrace = case Scope of
                     local -> value(erlang:trace_info(MFA, traced)) =:= local;
                     meta -> ordinary_pattern_absent(MFA)
                 end,
    PauseProfile = profile_present(MFA, Class),
    Restart = reason(fun() -> erlang:trace_pattern(MFA, restart, Flags) end),
    RestartTrace = case Scope of
                       local -> value(erlang:trace_info(MFA, traced)) =:= local;
                       meta -> ordinary_pattern_absent(MFA)
                   end,
    RestartProfile = profile_present(MFA, Class),
    Clear = reason(fun() -> erlang:trace_pattern(MFA, false, Flags) end),
    ClearTrace = value(erlang:trace_info(MFA, traced)) =:= false,
    ClearProfile = not profile_present(MFA, Class),
    {Scope, Class, Set, SetTrace, SetProfile, Pause, PauseTrace,
     PauseProfile, Restart, RestartTrace, RestartProfile, Clear,
     ClearTrace, ClearProfile}.

collector(Parent, Tag, Messages) ->
    receive
        {snapshot, Parent} ->
            Parent ! {snapshot, Tag, lists:reverse(Messages)},
            collector(Parent, Tag, []);
        stop -> ok;
        Message -> collector(Parent, Tag, [Message | Messages])
    end.

is_lists_seq_call(Message) when is_tuple(Message), tuple_size(Message) >= 4 ->
    TraceTag = element(1, Message),
    CallTag = element(3, Message),
    Call = element(4, Message),
    (TraceTag =:= trace orelse TraceTag =:= trace_ts) andalso
    CallTag =:= call andalso
    case Call of
        {lists, seq, _} -> true;
        _ -> false
    end;
is_lists_seq_call(_) -> false.

snapshot_has_call(Collector, Tag) ->
    Collector ! {snapshot, self()},
    receive
        {snapshot, Tag, Messages} -> lists:any(fun is_lists_seq_call/1, Messages)
    after 1000 -> timeout
    end.

meta_ordinary_isolation() ->
    Parent = self(),
    Ordinary = spawn(fun() -> collector(Parent, ordinary, []) end),
    Meta = spawn(fun() -> collector(Parent, meta, []) end),
    MFA = {lists, seq, 2},
    1 = erlang:trace(self(), true, [call, {tracer, Ordinary}]),
    Set = reason(
            fun() -> erlang:trace_pattern(
                       MFA, true, [{meta, Meta}, call_count]) end),
    SetOrdinaryAbsent = ordinary_pattern_absent(MFA),
    _ = lists:seq(1, 2),
    Delivered = erlang:trace_delivered(self()),
    receive
        {trace_delivered, _, Delivered} -> ok
    after 10000 -> halt(4)
    end,
    OrdinaryCall = snapshot_has_call(Ordinary, ordinary),
    MetaCall = snapshot_has_call(Meta, meta),
    Clear = reason(
              fun() -> erlang:trace_pattern(
                         MFA, false, [{meta, Meta}, call_count]) end),
    ClearOrdinaryAbsent = ordinary_pattern_absent(MFA),
    1 = erlang:trace(self(), false, [call]),
    Ordinary ! stop,
    Meta ! stop,
    {{Set, SetOrdinaryAbsent, OrdinaryCall =:= false,
      Clear, ClearOrdinaryAbsent}, MetaCall}.

global_funnel_2(MFA) ->
    False = reason(fun() -> erlang:trace_pattern(MFA, false) end),
    FalseState = value(erlang:trace_info(MFA, traced)),
    Pause = reason(fun() -> erlang:trace_pattern(MFA, pause) end),
    PauseState = value(erlang:trace_info(MFA, traced)),
    Restart = reason(fun() -> erlang:trace_pattern(MFA, restart) end),
    RestartState = value(erlang:trace_info(MFA, traced)),
    {False, FalseState, Pause, PauseState, Restart, RestartState}.

combined_funnel(MFA, Fun) ->
    Flags = [local, call_count],
    Set = reason(fun() -> Fun(true, Flags) end),
    Pause = reason(fun() -> Fun(pause, Flags) end),
    PauseState = {value(erlang:trace_info(MFA, traced)),
                  profile_present(MFA, call_count)},
    Restart = reason(fun() -> Fun(restart, Flags) end),
    RestartState = {value(erlang:trace_info(MFA, traced)),
                    profile_present(MFA, call_count)},
    Clear = reason(fun() -> Fun(false, Flags) end),
    ClearState = {value(erlang:trace_info(MFA, traced)),
                  profile_present(MFA, call_count)},
    {Set, Pause, PauseState, Restart, RestartState, Clear, ClearState}.

session_funnel(Session, MFA) ->
    Flags = [local, call_count],
    Set = reason(
            fun() -> erts_internal:trace_pattern(Session, MFA, true, Flags) end),
    Pause = reason(
              fun() -> erts_internal:trace_pattern(Session, MFA, pause, Flags) end),
    PauseState = {value(trace:info(Session, MFA, traced)),
                  session_profile_present(Session, MFA, call_count)},
    Restart = reason(
                fun() -> erts_internal:trace_pattern(Session, MFA, restart, Flags) end),
    RestartState = {value(trace:info(Session, MFA, traced)),
                    session_profile_present(Session, MFA, call_count)},
    Clear = reason(
              fun() -> erts_internal:trace_pattern(Session, MFA, false, Flags) end),
    ClearState = {value(trace:info(Session, MFA, traced)),
                  session_profile_present(Session, MFA, call_count)},
    {Set, Pause, PauseState, Restart, RestartState, Clear, ClearState}.

ordinary_state(Info) ->
    {value(Info(traced)), value(Info(match_spec))}.

ordinary_scope_interactions(Global, Breakpoint, Info) ->
    LocalSet = reason(fun() -> Breakpoint(true, [local]) end),
    GlobalFalse = reason(fun() -> Global(false) end),
    LocalSurvivesGlobalFalse = ordinary_state(Info) =:= {local, []},
    LocalClear = reason(fun() -> Breakpoint(false, [local]) end),

    GlobalForLocalFalse = reason(fun() -> Global(true) end),
    LocalFalse = reason(fun() -> Breakpoint(false, [local]) end),
    GlobalSurvivesLocalFalse = ordinary_state(Info) =:= {global, []},
    LocalTrue = reason(fun() -> Breakpoint(true, [local]) end),
    LocalTrueClearsGlobal = ordinary_state(Info) =:= {local, []},
    Breakpoint(false, [local]),

    GlobalForMetaFalse = reason(fun() -> Global(true) end),
    MetaFalse = reason(fun() -> Breakpoint(false, [meta]) end),
    GlobalSurvivesMetaFalse = ordinary_state(Info) =:= {global, []},
    MetaTrue = reason(fun() -> Breakpoint(true, [meta]) end),
    MetaTrueClearsGlobal = ordinary_state(Info) =:= {false, false},
    Breakpoint(false, [meta]),

    Profile =
        [begin
             GlobalForFalse = reason(fun() -> Global(true) end),
             ClassFalse = reason(fun() -> Breakpoint(false, [Class]) end),
             FalsePreservesGlobal = ordinary_state(Info) =:= {global, []},
             ClassTrue = reason(fun() -> Breakpoint(true, [Class]) end),
             TrueClearsGlobal = ordinary_state(Info) =:= {false, false},
             Breakpoint(false, [Class]),

             GlobalForPause = reason(fun() -> Global(true) end),
             ClassPause = reason(fun() -> Breakpoint(pause, [Class]) end),
             PauseClearsGlobal = ordinary_state(Info) =:= {false, false},
             Breakpoint(false, [Class]),

             GlobalForRestart = reason(fun() -> Global(true) end),
             ClassRestart = reason(fun() -> Breakpoint(restart, [Class]) end),
             RestartClearsGlobal = ordinary_state(Info) =:= {false, false},
             Breakpoint(false, [Class]),
             {Class, GlobalForFalse, ClassFalse, FalsePreservesGlobal,
              ClassTrue, TrueClearsGlobal, GlobalForPause, ClassPause,
              PauseClearsGlobal, GlobalForRestart, ClassRestart,
              RestartClearsGlobal}
         end || Class <- [call_count, call_time, call_memory]],

    {LocalSet, GlobalFalse, LocalSurvivesGlobalFalse, LocalClear,
     GlobalForLocalFalse, LocalFalse, GlobalSurvivesLocalFalse,
     LocalTrue, LocalTrueClearsGlobal, GlobalForMetaFalse, MetaFalse,
     GlobalSurvivesMetaFalse, MetaTrue, MetaTrueClearsGlobal, Profile}.

subject_suffix_shapes(Source) ->
    [reason(fun() -> erlang:trace_pattern(Subject, Source, []) end)
     || Subject <-
            [{?MODULE, target_a, '_'},
             {?MODULE, '_', '_'},
             {'_', '_', '_'},
             {?MODULE, target_a, -1},
             {?MODULE, target_a, 256},
             {'_', target_a, 1},
             {?MODULE, '_', 1},
             {'_', '_', 1},
             {42, target_a, 1},
             {?MODULE, target_a, 1152921504606846975}]].

profile_wildcard_exclusion(Class) ->
    Wildcard = {'_', '_', '_'},
    Exact = {lists, seq, 2},
    Sibling = {lists, reverse, 1},

    SetForGlobal = reason(
                     fun() -> erlang:trace_pattern(
                                Wildcard, true, [Class]) end),
    GlobalSet = reason(fun() -> erlang:trace_pattern(Exact, true, []) end),
    GlobalClearsExact = not profile_present(Exact, Class),
    GlobalKeepsSibling = profile_present(Sibling, Class),
    GlobalOrdinary = ordinary_pattern_absent(Exact) =:= false,
    erlang:trace_pattern(Exact, false, []),

    SetForFalse = reason(
                    fun() -> erlang:trace_pattern(
                               Wildcard, true, [Class]) end),
    ExactFalse = reason(
                   fun() -> erlang:trace_pattern(
                              Exact, false, [Class]) end),
    FalseClearsExact = not profile_present(Exact, Class),
    FalseKeepsSibling = profile_present(Sibling, Class),

    SetForPause = reason(
                    fun() -> erlang:trace_pattern(
                               Wildcard, true, [Class]) end),
    ExactPause = reason(
                   fun() -> erlang:trace_pattern(
                              Exact, pause, [Class]) end),
    PauseKeepsExactInstalled = profile_present(Exact, Class),
    PauseKeepsSiblingActive = profile_present(Sibling, Class),
    ExactRestart = reason(
                     fun() -> erlang:trace_pattern(
                                Exact, restart, [Class]) end),
    RestartKeepsExact = profile_present(Exact, Class),
    RestartKeepsSibling = profile_present(Sibling, Class),

    LocalSet = reason(
                 fun() -> erlang:trace_pattern(Exact, true, [local]) end),
    LocalKeepsProfile = profile_present(Exact, Class),
    LocalIsLocal = value(erlang:trace_info(Exact, traced)) =:= local,
    erlang:trace_pattern(Exact, false, [local]),
    MetaSet = reason(
                fun() -> erlang:trace_pattern(Exact, true, [meta]) end),
    MetaKeepsProfile = profile_present(Exact, Class),
    MetaKeepsOrdinaryAbsent = ordinary_pattern_absent(Exact),
    FinalGlobal = reason(fun() -> erlang:trace_pattern(Exact, true, []) end),
    FinalGlobalClearsProfile = not profile_present(Exact, Class),
    FinalGlobalKeepsSibling = profile_present(Sibling, Class),
    FinalGlobalIsGlobal = value(erlang:trace_info(Exact, traced)) =:= global,

    erlang:trace_pattern(Wildcard, false, [Class]),
    erlang:trace_pattern(Exact, false, []),
    {Class, SetForGlobal, GlobalSet, GlobalClearsExact,
     GlobalKeepsSibling, GlobalOrdinary, SetForFalse, ExactFalse,
     FalseClearsExact, FalseKeepsSibling, SetForPause, ExactPause,
     PauseKeepsExactInstalled, PauseKeepsSiblingActive, ExactRestart,
     RestartKeepsExact, RestartKeepsSibling, LocalSet,
     LocalKeepsProfile, LocalIsLocal, MetaSet, MetaKeepsProfile,
     MetaKeepsOrdinaryAbsent, FinalGlobal, FinalGlobalClearsProfile,
     FinalGlobalKeepsSibling, FinalGlobalIsGlobal}.

%% Shared-breakpoint rows. Accumulator shapes hide pids, wall time, and heap
%% words: `false`, `{count, N}`, `[]`, or the per-entry hit counts.
profile_shape(false) -> false;
profile_shape(N) when is_integer(N) -> {count, N};
profile_shape([]) -> [];
profile_shape([{_, _, _, _} | _] = Times) ->
    {entries, list_to_tuple([Count || {_, Count, _, _} <- Times])};
profile_shape([{_, _, _} | _] = Memories) ->
    {entries, list_to_tuple([Count || {_, Count, _} <- Memories])}.

shared_classes() -> [call_count, call_time, call_memory].

shared_state(MFA) ->
    {value(erlang:trace_info(MFA, traced)),
     value(erlang:trace_info(MFA, match_spec)),
     [{Class, profile_shape(value(erlang:trace_info(MFA, Class)))}
      || Class <- shared_classes()]}.

shared_reset(MFA) ->
    erlang:trace_pattern(MFA, false,
                         [local, meta, call_count, call_time, call_memory]),
    erlang:trace_pattern(MFA, false, []),
    ok.

%% Static local calls on purpose: callee-entry profile hooks for dynamic
%% `?MODULE:Fun(I)` applies are skipped under some JIT compile shapes (a
%% recorded DREAM gap in the parity register); these rows pin the registry
%% semantics through the deterministic static dispatch path.
shared_calls(_, 0) -> ok;
shared_calls(shared_t, N) -> shared_t(N), shared_calls(shared_t, N - 1);
shared_calls(shared_u, N) -> shared_u(N), shared_calls(shared_u, N - 1).

shared_breakpoint_fresh(MFA, Fun) ->
    [begin
         shared_reset(MFA),
         Result = erlang:trace_pattern(MFA, Op, [Class]),
         shared_calls(Fun, 3),
         {Op, Class, Result, shared_state(MFA)}
     end || Op <- [pause, restart], Class <- shared_classes()].

shared_breakpoint_after_class(MFA, Fun) ->
    [begin
         shared_reset(MFA),
         erlang:trace_pattern(MFA, true, [Prior]),
         Result = erlang:trace_pattern(MFA, Op, [Class]),
         shared_calls(Fun, 3),
         {Prior, Op, Class, Result, shared_state(MFA)}
     end || Prior <- shared_classes(),
            Op <- [pause, restart],
            Class <- shared_classes()].

shared_breakpoint_after_flags(MFA, Fun, PriorFlags) ->
    [begin
         shared_reset(MFA),
         erlang:trace_pattern(MFA, true, PriorFlags),
         Result = erlang:trace_pattern(MFA, Op, [Class]),
         shared_calls(Fun, 3),
         {PriorFlags, Op, Class, Result, shared_state(MFA)}
     end || Op <- [pause, restart], Class <- shared_classes()].

shared_breakpoint_same_call(MFA, Fun) ->
    Rows =
        [begin
             shared_reset(MFA),
             Result = erlang:trace_pattern(MFA, Op, Flags),
             shared_calls(Fun, 2),
             {Op, Flags, Result, shared_state(MFA)}
         end || Op <- [pause, restart],
                Flags <- [[local, call_count],
                          [call_count, local],
                          [meta, call_time],
                          [call_count, call_time],
                          [call_count, call_time, call_memory]]],
    shared_reset(MFA),
    erlang:trace_pattern(MFA, true, [call_count]),
    shared_calls(Fun, 2),
    erlang:trace_pattern(MFA, pause, [call_count]),
    shared_calls(Fun, 2),
    Paused = shared_state(MFA),
    erlang:trace_pattern(MFA, restart, [call_time]),
    shared_calls(Fun, 2),
    RestartedOther = shared_state(MFA),
    shared_reset(MFA),
    erlang:trace_pattern(MFA, true, [call_count]),
    erlang:trace_pattern(MFA, false, [call_count]),
    Freed = erlang:trace_pattern(MFA, pause, [call_time]),
    shared_calls(Fun, 2),
    FreedState = shared_state(MFA),
    shared_reset(MFA),
    {Rows, Paused, RestartedOther, Freed, FreedState}.

shared_breakpoint_wildcard() ->
    Wildcard = {?MODULE, '_', '_'},
    T = {?MODULE, shared_t, 1},
    U = {?MODULE, shared_u, 1},
    Reset = fun() -> shared_reset(Wildcard) end,

    Reset(),
    erlang:trace_pattern(Wildcard, true, [call_time]),
    TimeWildPauseCountT = erlang:trace_pattern(T, pause, [call_count]),
    shared_calls(shared_t, 2),
    shared_calls(shared_u, 1),
    Row1 = {TimeWildPauseCountT, shared_state(T), shared_state(U)},

    Reset(),
    erlang:trace_pattern(T, true, [local]),
    LocalTPauseCountWild = erlang:trace_pattern(Wildcard, pause, [call_count]),
    shared_calls(shared_t, 2),
    shared_calls(shared_u, 1),
    Row2 = {LocalTPauseCountWild, shared_state(T), shared_state(U)},

    Reset(),
    erlang:trace_pattern(Wildcard, true, [call_count]),
    erlang:trace_pattern(T, false, [call_count]),
    CountWildClearTPauseTimeWild =
        erlang:trace_pattern(Wildcard, pause, [call_time]),
    shared_calls(shared_t, 2),
    shared_calls(shared_u, 1),
    Row3 = {CountWildClearTPauseTimeWild, shared_state(T), shared_state(U)},

    Reset(),
    erlang:trace_pattern(Wildcard, true, [call_count]),
    shared_calls(shared_t, 2),
    shared_calls(shared_u, 1),
    erlang:trace_pattern(T, pause, [call_count]),
    shared_calls(shared_t, 1),
    shared_calls(shared_u, 1),
    Row4Paused = {shared_state(T), shared_state(U)},
    erlang:trace_pattern(Wildcard, restart, [call_count]),
    shared_calls(shared_t, 1),
    shared_calls(shared_u, 1),
    Row4Restarted = {shared_state(T), shared_state(U)},
    Reset(),
    {Row1, Row2, Row3, Row4Paused, Row4Restarted}.

%% Materialized call_time and call_memory accumulate for a call-traced caller,
%% which proves the OTP quirk: pause on an absent class arms it ACTIVE.
shared_breakpoint_active(MFA, Fun) ->
    shared_reset(MFA),
    1 = erlang:trace(self(), true, [call]),
    erlang:trace_pattern(MFA, true, [call_count]),
    PauseTime = erlang:trace_pattern(MFA, pause, [call_time]),
    PauseMemory = erlang:trace_pattern(MFA, pause, [call_memory]),
    shared_calls(Fun, 3),
    Materialized = shared_state(MFA),
    erlang:trace_pattern(MFA, pause, [call_time]),
    shared_calls(Fun, 3),
    PausedPresent = shared_state(MFA),
    erlang:trace_pattern(MFA, restart, [call_time]),
    shared_calls(Fun, 3),
    Restarted = shared_state(MFA),
    1 = erlang:trace(self(), false, [call]),
    shared_reset(MFA),
    {PauseTime, PauseMemory, Materialized, PausedPresent, Restarted}.

target_a(Value) -> Value.
target_b(Value) -> Value.
target_c(Value) -> Value.
target_d(Value) -> Value.
target_e(Value) -> Value.
target_f(Value) -> Value.
target_g(Value) -> Value.
target_h(Value) -> Value.
shared_t(Value) -> Value.
shared_u(Value) -> Value.

main(_) ->
    MFA = {?MODULE, target_a, 1},
    Source = [{['$1'], [], []}],
    MalformedSubject = {42, bad, 1},
    InvalidSource = [bad],
    DeepSource = [{['$1'], [nested_or(5000)], []}],

    erlang:trace_pattern(MFA, Source, [local]),
    lists:foreach(
      fun(Class) -> erlang:trace_pattern(MFA, true, [Class]) end,
      [call_count, call_time, call_memory]),
    Before = state(MFA),
    InvalidFlags = reason(
                     fun() -> erlang:trace_pattern(
                                MalformedSubject, DeepSource, [bad_flag]) end),
    InvalidFlagsAtomic = state(MFA) =:= Before,
    InvalidSourceResult = reason(
                            fun() -> erlang:trace_pattern(
                                       MalformedSubject,
                                       InvalidSource,
                                       [call_count]) end),
    InvalidSourceAtomic = state(MFA) =:= Before,
    DeepResult = reason(
                   fun() -> erlang:trace_pattern(
                              MalformedSubject,
                              DeepSource,
                              [call_count]) end),
    DeepAtomic = state(MFA) =:= Before,
    ValidProfileOnly = reason_cause(
                         fun() -> erlang:trace_pattern(
                                    MalformedSubject,
                                    Source,
                                    [call_count]) end),
    ValidProfileOnlyAtomic = state(MFA) =:= Before,
    print("precedence",
          {InvalidFlags, InvalidFlagsAtomic,
           InvalidSourceResult, InvalidSourceAtomic,
           DeepResult, DeepAtomic,
           ValidProfileOnly, ValidProfileOnlyAtomic}),

    lists:foreach(
      fun(Class) -> erlang:trace_pattern(MFA, false, [Class]) end,
      [call_count, call_time, call_memory]),
    print("profile_short_forms",
          [profile_short_forms(MFA, Source, Class)
           || Class <- [call_count, call_time, call_memory]]),
    print("dual_surfaces",
          [dual_surface(MFA, Source, Scope, Class)
           || Scope <- [local, meta],
              Class <- [call_count, call_time, call_memory]]),
    {MetaIsolation, MetaCall} = meta_ordinary_isolation(),
    print("meta_ordinary_isolation", MetaIsolation),
    print("meta_execution_observed", MetaCall),

    MFA2 = {?MODULE, target_b, 1},
    MFA3 = {?MODULE, target_c, 1},
    MFA4 = {?MODULE, target_d, 1},
    print("erlang_2", global_funnel_2(MFA2)),
    print("erlang_3",
          combined_funnel(
            MFA3,
            fun(Pattern, Flags) ->
                erlang:trace_pattern(MFA3, Pattern, Flags)
            end)),
    print("erts_internal_3",
          combined_funnel(
            MFA4,
            fun(Pattern, Flags) ->
                erts_internal:trace_pattern(MFA4, Pattern, Flags)
            end)),
    Session = trace:session_create(profile_diff, self(), []),
    print("erts_internal_4", session_funnel(Session, MFA4)),
    trace:session_destroy(Session),

    MFA5 = {?MODULE, target_e, 1},
    print("ordinary_scope_erlang_2",
          ordinary_scope_interactions(
            fun(Pattern) -> erlang:trace_pattern(MFA5, Pattern) end,
            fun(Pattern, Flags) ->
                erlang:trace_pattern(MFA5, Pattern, Flags)
            end,
            fun(Item) -> erlang:trace_info(MFA5, Item) end)),
    MFA6 = {?MODULE, target_f, 1},
    print("ordinary_scope_erlang_3",
          ordinary_scope_interactions(
            fun(Pattern) -> erlang:trace_pattern(MFA6, Pattern, []) end,
            fun(Pattern, Flags) ->
                erlang:trace_pattern(MFA6, Pattern, Flags)
            end,
            fun(Item) -> erlang:trace_info(MFA6, Item) end)),
    MFA7 = {?MODULE, target_g, 1},
    print("ordinary_scope_erts_internal_3",
          ordinary_scope_interactions(
            fun(Pattern) ->
                erts_internal:trace_pattern(MFA7, Pattern, [])
            end,
            fun(Pattern, Flags) ->
                erts_internal:trace_pattern(MFA7, Pattern, Flags)
            end,
            fun(Item) -> erlang:trace_info(MFA7, Item) end)),
    Session2 = trace:session_create(ordinary_scope_diff, self(), []),
    MFA8 = {?MODULE, target_h, 1},
    print("ordinary_scope_erts_internal_4",
          ordinary_scope_interactions(
            fun(Pattern) ->
                erts_internal:trace_pattern(Session2, MFA8, Pattern, [])
            end,
            fun(Pattern, Flags) ->
                erts_internal:trace_pattern(Session2, MFA8, Pattern, Flags)
            end,
            fun(Item) -> trace:info(Session2, MFA8, Item) end)),
    trace:session_destroy(Session2),

    print("subject_suffix_shapes", subject_suffix_shapes(false)),
    print("subject_suffix_precedence",
          {reason(fun() -> erlang:trace_pattern(
                           {'_', target_a, 1}, DeepSource, [bad_flag]) end),
           reason(fun() -> erlang:trace_pattern(
                           {'_', target_a, 1}, InvalidSource, []) end),
           reason(fun() -> erlang:trace_pattern(
                           {'_', target_a, 1}, DeepSource, []) end),
           reason(fun() -> erlang:trace_pattern(
                           {'_', target_a, 1}, Source, []) end)}),
    print("profile_wildcard_exclusions",
          [profile_wildcard_exclusion(Class)
           || Class <- [call_count, call_time, call_memory]]),

    Shared = {?MODULE, shared_t, 1},
    print("shared_breakpoint_fresh", shared_breakpoint_fresh(Shared, shared_t)),
    print("shared_breakpoint_after_class",
          shared_breakpoint_after_class(Shared, shared_t)),
    print("shared_breakpoint_after_local",
          shared_breakpoint_after_flags(Shared, shared_t, [local])),
    print("shared_breakpoint_after_meta",
          shared_breakpoint_after_flags(Shared, shared_t, [meta])),
    print("shared_breakpoint_same_call",
          shared_breakpoint_same_call(Shared, shared_t)),
    print("shared_breakpoint_wildcard", shared_breakpoint_wildcard()),
    print("shared_breakpoint_active",
          shared_breakpoint_active(Shared, shared_t)),
    halt(0).
"#;

fn result_lines(output: &str) -> Vec<&str> {
    output
        .lines()
        .filter(|line| {
            line.split_once('|').is_some_and(|(tag, _)| {
                matches!(
                    tag,
                    "precedence"
                        | "profile_short_forms"
                        | "dual_surfaces"
                        | "meta_ordinary_isolation"
                        | "erlang_2"
                        | "erlang_3"
                        | "erts_internal_3"
                        | "erts_internal_4"
                        | "ordinary_scope_erlang_2"
                        | "ordinary_scope_erlang_3"
                        | "ordinary_scope_erts_internal_3"
                        | "ordinary_scope_erts_internal_4"
                        | "subject_suffix_shapes"
                        | "subject_suffix_precedence"
                        | "profile_wildcard_exclusions"
                        | "shared_breakpoint_fresh"
                        | "shared_breakpoint_after_class"
                        | "shared_breakpoint_after_local"
                        | "shared_breakpoint_after_meta"
                        | "shared_breakpoint_same_call"
                        | "shared_breakpoint_wildcard"
                        | "shared_breakpoint_active"
                )
            })
        })
        .collect()
}

fn tagged_line<'a>(output: &'a str, tag: &str) -> &'a str {
    output
        .lines()
        .find(|line| line.starts_with(tag) && line.as_bytes().get(tag.len()) == Some(&b'|'))
        .unwrap_or_else(|| panic!("missing {tag} result in output:\n{output}"))
}

#[test]
fn trace_profile_validation_and_publication_match_otp() {
    let Some(installation) = canonical_otp() else {
        return;
    };
    let script = support::executable_tempfile("trace-profile-diff", ".escript", PROBE);

    let otp_output = run_otp_escript(installation.root(), &script, &[]);
    let otp = result_lines(&otp_output);
    let dream_output = run_dream_escript(installation.root(), &script, &[]);
    let dream = result_lines(&dream_output);

    assert_eq!(
        dream, otp,
        "trace-profile behavior differs from pinned OTP:\nOTP:\n{otp_output}\nDREAM:\n{dream_output}"
    );
    assert_eq!(
        tagged_line(&otp_output, "meta_execution_observed"),
        "meta_execution_observed|true",
        "pinned OTP must deliver the isolated meta call event:\n{otp_output}"
    );
    assert_eq!(
        tagged_line(&dream_output, "meta_execution_observed"),
        tagged_line(&otp_output, "meta_execution_observed"),
        "isolated meta delivery differs from pinned OTP:\n{dream_output}"
    );
}
