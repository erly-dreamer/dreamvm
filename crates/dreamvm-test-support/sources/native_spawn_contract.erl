%% End-to-end fixture for BEAM-started typed Rust services.
%%
%% The host-runtime test binary registers the `typed_planner` native type. This
%% module deliberately reaches it through interpreted bytecode and the public
%% dreamvm_native:spawn_link/2,3 BIFs rather than calling the Rust spawner seam.
-module(native_spawn_contract).
-export([run/0, native_info_contract/1, native_info_undefined/1,
         native_graph_contract/1]).

run() ->
    {ok, DefaultNamed} = dreamvm_native:spawn_link(typed_planner, 7),

    ConstructorName = native_spawn_constructor_failure,
    ConstructorError =
        dreamvm_native:spawn_link(typed_planner, -4, ConstructorName),
    ConstructorCleanup = whereis(ConstructorName),

    DecodeName = native_spawn_decode_failure,
    DecodeError = dreamvm_native:spawn_link(typed_planner, bad, DecodeName),
    DecodeCleanup = whereis(DecodeName),

    {is_pid(DefaultNamed),
     ConstructorError,
     ConstructorCleanup,
     DecodeError,
     DecodeCleanup}.

%% Exercise native diagnostics through interpreted bytecode and actual owner
%% snapshots. The Rust harness supplies a waiting native async process. The
%% zero-argument info call returns the cohort list; a BEAM pid is not a
%% native process, so the per-pid call reports undefined.
native_info_contract(Pid) ->
    #{type := async,
      home := async,
      crate := Crate,
      generation := 1,
      vm_heap_bytes := VmBytes,
      rust_heap_bytes := RustBytes,
      suspend_point := SuspendPoint,
      held_resources := Held} = dreamvm_native:info(Pid),
    true = is_binary(Crate),
    true = is_integer(VmBytes) andalso VmBytes >= 0,
    true = is_integer(RustBytes) andalso RustBytes >= 0,
    true = SuspendPoint =:= none orelse SuspendPoint =:= beam_reentry orelse SuspendPoint =:= await_mailbox,
    true = is_list(Held),
    Cohorts = dreamvm_native:info(),
    true = cohorts_contain_async(Cohorts),
    undefined = dreamvm_native:info(self()),
    true = try dreamvm_native:info(not_a_pid) of
        _ -> false
    catch error:badarg -> true
    end,
    true.

cohorts_contain_async([#{type := async, home := async, count := Count} | _])
  when is_integer(Count), Count >= 1 -> true;
cohorts_contain_async([_ | Rest]) -> cohorts_contain_async(Rest);
cohorts_contain_async([]) -> false.

native_info_undefined(Pid) ->
    dreamvm_native:info(Pid) =:= undefined.

%% The same canonical initialization graph crosses the factory and
%% returns from both a live typed service and its exact initialization failure.
native_graph_contract(Resource) ->
    Caller = self(),
    Callback = fun() -> {Resource, Caller} end,
    Graph = #{resource => Resource, callback => Callback,
              nested => [Resource, {Callback, Resource}], binary => <<0:4096>>},
    Name = native_graph_live,
    {ok, Pid} = dreamvm_native:spawn_link(native_graph_service, Graph, Name),
    Ref = make_ref(),
    Pid ! {'$gen_call', {self(), Ref}, get},
    receive
        {Ref, Returned} ->
            true = Returned =:= Graph,
            #{callback := ReturnedCallback} = Returned,
            {Resource, Caller} = ReturnedCallback()
    %% The reply has no local deadline of its own; 2s stays under the driving
    %% test's 5s evaluation budget and turns a wedged service into a named
    %% error instead of hanging the evaluator.
    after 2000 -> erlang:error({graph_get_no_reply, Ref})
    end,
    FailureName = native_graph_failed,
    {error, {rejected, Rejected}} =
        dreamvm_native:spawn_link(native_graph_rejection, Graph, FailureName),
    true = Rejected =:= Graph,
    undefined = whereis(FailureName),
    {error, {already_started, Pid}} =
        dreamvm_native:spawn_link(native_graph_missing, Graph, Name),
    true = try dreamvm_native:spawn_link(native_graph_missing, Graph, native_graph_unknown) of
        _ -> false
    catch
        error:{unknown_native_type, native_graph_missing, Known}:Trace ->
            [{dreamvm_native, spawn_link,
              [native_graph_missing, Graph, native_graph_unknown], _} | _] = Trace,
            native_graph_known(native_graph_service, Known) andalso
            native_graph_known(native_graph_rejection, Known)
    end,
    true.

native_graph_known(Type, [Type | _]) -> true;
native_graph_known(Type, [_ | Rest]) -> native_graph_known(Type, Rest);
native_graph_known(_, []) -> false.
