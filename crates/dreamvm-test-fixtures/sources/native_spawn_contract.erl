%% End-to-end fixture for BEAM-started typed Rust services.
%%
%% The host-runtime test binary registers the `typed_planner` native type. This
%% module deliberately reaches it through interpreted bytecode and the public
%% dreamvm:spawn_native/2,3 BIFs rather than calling the Rust spawner seam.
-module(native_spawn_contract).
-export([run/0, native_info_contract/1, native_info_undefined/1,
         native_graph_contract/1]).

run() ->
    {ok, DefaultNamed} = dreamvm:spawn_native(typed_planner, 7),

    ConstructorName = native_spawn_constructor_failure,
    ConstructorError =
        dreamvm:spawn_native(typed_planner, -4, ConstructorName),
    ConstructorCleanup = whereis(ConstructorName),

    DecodeName = native_spawn_decode_failure,
    DecodeError = dreamvm:spawn_native(typed_planner, bad, DecodeName),
    DecodeCleanup = whereis(DecodeName),

    {is_pid(DefaultNamed),
     ConstructorError,
     ConstructorCleanup,
     DecodeError,
     DecodeCleanup}.

%% Exercise native diagnostics through interpreted bytecode and actual owner
%% snapshots. The Rust harness supplies a waiting native async process.
native_info_contract(Pid) ->
    #{type := async,
      home := host_runtime,
      crate := #{name := <<"dreamvm-host-runtime">>, version := Version},
      rust_memory := unknown,
      pending := Pending,
      resources := unknown,
      dangling_imports := Imports,
      nif_interceptions := Interceptions} = dreamvm:native_info(Pid),
    true = is_binary(Version),
    true = Pending =:= none orelse Pending =:= trap orelse Pending =:= await,
    true = imports_shape(Imports),
    true = sorted_binaries(Interceptions),
    {Page, _Continuation} = dreamvm:native_info(),
    true = native_page_contains(Pid, Page),
    undefined = dreamvm:native_info(self()),
    true = try dreamvm:native_info({'$dreamvm_native_info_cont', invalid, 0}) of
        _ -> false
    catch error:badarg -> true
    end,
    true.

native_page_contains(Pid, [{Pid, async} | _]) -> true;
native_page_contains(Pid, [_ | Rest]) -> native_page_contains(Pid, Rest);
native_page_contains(_, []) -> false.

%% Each dangling import names its target with binaries and an integer arity.
imports_shape([#{module := M, function := F, arity := A} | Rest])
  when is_binary(M), is_binary(F), is_integer(A) -> imports_shape(Rest);
imports_shape([]) -> true;
imports_shape(_) -> false.

%% Strictly ascending binaries, as a sorted set of package names is.
sorted_binaries([A, B | Rest]) when is_binary(A), A < B -> sorted_binaries([B | Rest]);
sorted_binaries([A]) -> is_binary(A);
sorted_binaries([]) -> true;
sorted_binaries(_) -> false.

native_info_undefined(Pid) ->
    dreamvm:native_info(Pid) =:= undefined.


%% The same canonical initialization graph crosses the selected factory and
%% returns from both a live typed service and its exact initialization failure.
native_graph_contract(Resource) ->
    Caller = self(),
    Callback = fun() -> {Resource, Caller} end,
    Graph = #{resource => Resource, callback => Callback,
              nested => [Resource, {Callback, Resource}], binary => <<0:4096>>},
    Name = native_graph_live,
    {ok, Pid} = dreamvm:spawn_native(native_graph_service, Graph, Name),
    Ref = make_ref(),
    Pid ! {'$gen_call', {self(), Ref}, get},
    receive
        {Ref, Returned} ->
            true = Returned =:= Graph,
            #{callback := ReturnedCallback} = Returned,
            {Resource, Caller} = ReturnedCallback()
    end,
    FailureName = native_graph_failed,
    {error, {rejected, Rejected}} =
        dreamvm:spawn_native(native_graph_rejection, Graph, FailureName),
    true = Rejected =:= Graph,
    undefined = whereis(FailureName),
    {error, {already_started, Pid}} =
        dreamvm:spawn_native(native_graph_missing, Graph, Name),
    true = try dreamvm:spawn_native(native_graph_missing, Graph, native_graph_unknown) of
        _ -> false
    catch
        error:{unknown_native_type, native_graph_missing, Known}:Trace ->
            [{dreamvm, spawn_native,
              [native_graph_missing, Graph, native_graph_unknown], _} | _] = Trace,
            native_graph_known(native_graph_service, Known) andalso
            native_graph_known(native_graph_rejection, Known)
    end,
    true.

native_graph_known(Type, [Type | _]) -> true;
native_graph_known(Type, [_ | Rest]) -> native_graph_known(Type, Rest);
native_graph_known(_, []) -> false.
