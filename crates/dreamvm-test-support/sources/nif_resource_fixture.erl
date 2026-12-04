%% Fixture for the NIF-3 resource dogfood (dreamvm-resources / dreamvm-nif).
%%
%% `echo/1` round-trips any term -- used to pass a Rust-built `Resource<T>`
%% term through real bytecode and back, proving a resource handle survives a
%% VM round trip so the typed `Resource<T>` decode of the host's eval result
%% works on a VM-carried term (not just a Rust-local one).
%%
%% `resource_info/0,1` call the first-party `dreamvm_native:resource_info`
%% observability BIFs from inside a loaded module, so the differential-free
%% dogfood exercises the native BIF dispatch route.
-module(nif_resource_fixture).
-export([echo/1, resource_info/0, resource_info/1]).

echo(X) -> X.

resource_info() -> dreamvm_native:resource_info().

resource_info(Name) -> dreamvm_native:resource_info(Name).
