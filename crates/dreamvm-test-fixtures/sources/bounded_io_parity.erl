%% Public-MFA differential for bounded OS/file/service-database parity edges.
-module(bounded_io_parity).
-export([run/1]).

run(Sandbox) ->
    OpenPath = <<Sandbox/binary, "/open.txt">>,
    SourcePath = <<Sandbox/binary, "/source.txt">>,
    DestPath = <<Sandbox/binary, "/dest.txt">>,
    OpenModes = capture(fun() -> open_unknown_modes(OpenPath) end),
    ImproperModes = capture(fun() -> prim_file:open(OpenPath, [read | unknown]) end),
    {ok, SourceFd} = prim_file:open(SourcePath, [read, raw, binary]),
    {ok, DestFd} = prim_file:open(DestPath, [write, raw, binary]),
    NegativeCopy = capture(fun() -> prim_file:copy(SourceFd, DestFd, -1) end),
    FloatCopy = capture(fun() -> prim_file:copy(SourceFd, DestFd, 1.0) end),
    AtomCopy = capture(fun() -> prim_file:copy(SourceFd, DestFd, eof_sentinel) end),
    _ = prim_file:close(SourceFd),
    _ = prim_file:close(DestFd),
    {
        capture(fun() -> os_mon:init(not_a_list) end),
        OpenModes,
        ImproperModes,
        NegativeCopy,
        FloatCopy,
        AtomCopy,
        capture(fun() -> prim_net:getservbyport(65616, "tcp") end),
        capture(fun() -> prim_net:getservbyport(-1, "tcp") end),
        capture(fun() -> prim_net:getservbyport(80.0, "tcp") end),
        capture(fun() -> prim_net:getservbyport(80, tcp) end)
    }.

open_unknown_modes(Path) ->
    case prim_file:open(Path, [read, 42, {unknown, option}, unknown]) of
        {ok, OpenFd} ->
            Close = prim_file:close(OpenFd),
            {ok, Close};
        Other ->
            Other
    end.

capture(Fun) ->
    try Fun() of
        Value -> {value, Value}
    catch
        Class:Reason:Stack -> {exception, Class, Reason, top_mfa(Stack)}
    end.

top_mfa([{Module, Function, Args, _Location} | _]) when is_list(Args) ->
    {Module, Function, length(Args)};
top_mfa([{Module, Function, Arity, _Location} | _]) ->
    {Module, Function, Arity};
top_mfa(_) ->
    none.
