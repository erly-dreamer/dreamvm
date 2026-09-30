%% End-to-end fixture for BEAM-started typed Rust services.
%%
%% The host-runtime test binary registers the `typed_planner` native type. This
%% module deliberately reaches it through interpreted bytecode and the public
%% dreamvm:spawn_native/2,3 BIFs rather than calling the Rust spawner seam.
-module(native_spawn_contract).
-export([run/0, native_info_contract/1, native_info_undefined/1]).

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
    true = is_atom(Pending),
    true = is_list(Imports),
    true = is_list(Interceptions),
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

native_info_undefined(Pid) ->
    dreamvm:native_info(Pid) =:= undefined.
