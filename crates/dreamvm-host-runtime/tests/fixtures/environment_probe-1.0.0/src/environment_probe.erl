-module(environment_probe).

-export([getenv/1, putenv/2, cmd/1]).

%% The embedding API marshals a Rust `String` argument to a BEAM *binary*, and
%% `os:getenv/1` takes an `os:env_var_name()`, which is a charlist -- a binary
%% is `badarg` on OTP. Convert here rather than in the BIF: DREAM used to
%% accept binaries and that leniency was a real divergence, removed once the
%% error_info enumeration measured it against pinned OTP 29.0.5.
getenv(Key) ->
    os:getenv(charlist(Key)).

putenv(Key, Value) ->
    os:putenv(charlist(Key), charlist(Value)).

charlist(Value) when is_binary(Value) -> binary_to_list(Value);
charlist(Value) -> Value.

%% `os:cmd/1` takes an `os:os_command()`, which is `atom() | io_lib:chars()`.
%% `io_lib:chars()` has no binary alternative, so a binary is `badarg` on OTP;
%% the same conversion the accessors above do applies here.
cmd(Command) ->
    os:cmd(charlist(Command)).
