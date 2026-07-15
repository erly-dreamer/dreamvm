%% End-to-end fixture for BEAM-started typed Rust services.
%%
%% The host-runtime test binary registers the `typed_planner` native type. This
%% module deliberately reaches it through interpreted bytecode and the public
%% dreamvm:spawn_native/2,3 BIFs rather than calling the Rust spawner seam.
-module(native_spawn_contract).
-export([run/0]).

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
