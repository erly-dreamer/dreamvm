-module(headless_io_tests).
-export([registration/0, preloaded/0, eof/0, split_utf8/0, batch/0, more/2]).

%% Run against dreamvm_user_io compiled with +export_all in a scratch directory.
registration() ->
    Owner = whereis(standard_error),
    true = is_pid(Owner),
    Before = processes(),
    badarg = try dreamvm_user_io:start_standard_error() catch error:Reason -> Reason end,
    Owner = whereis(standard_error),
    %% A refused child may still be settling its exit signal.
    receive after 50 -> ok end,
    [] = [P || P <- processes() -- Before,
               process_info(P, initial_call) =:=
                   {initial_call, {dreamvm_user_io, loop, 2}}],
    ok.

preloaded() ->
    Purger = whereis(erts_code_purger),
    Parent = self(),
    {Worker, Mon} = spawn_monitor(fun() ->
        Purger = dreamvm_user_io:start_erts_code_purger(),
        LoaderResult = try dreamvm_user_io:start_erl_prim_loader()
                       catch error:Reason -> Reason end,
        {erl_prim_loader, {badarg, _}} = LoaderResult,
        Parent ! preloaded_ok
    end),
    try
        receive
            preloaded_ok -> ok;
            {'DOWN', Mon, process, Worker, Reason} -> error(Reason)
        after 500 -> error(startup_waited_for_success)
        end
    after
        exit(Worker, kill),
        demonitor(Mon, [flush])
    end.

eof() ->
    Self = self(),
    Worker = spawn(fun() ->
        dreamvm_user_io:drive_input(<<>>, true,
            [{Self, until, {get_until, ?MODULE, more, []}, unicode, start, false},
             {Self, line, get_line, unicode, start, false}])
    end),
    try
        {error, more} = reply(until),
        eof = reply(line),
        ok
    after
        exit(Worker, kill)
    end.

more(Cont, _Data) -> {more, Cont}.

split_utf8() ->
    Request = fun(Tag) -> {self(), Tag, get_line, unicode, start, false} end,
    {Prefix, {utf8, Suffix}} = dreamvm_user_io:decode_input(<<$A, 16#E2, 16#82>>, utf8),
    {<<>>, Pending} = dreamvm_user_io:drive_input(Prefix, false, [Request(line)]),
    {Final, {utf8, <<>>}} = dreamvm_user_io:decode_input(<<Suffix/binary, 16#AC, $\n>>, utf8),
    {_, []} = dreamvm_user_io:drive_input(Final, false, Pending),
    [$A, 16#20AC, $\n] = reply(line),

    {Fallback, {latin1, <<>>}} = dreamvm_user_io:decode_input(<<$A, 255, $B, $\n>>, utf8),
    {_, []} = dreamvm_user_io:drive_input(Fallback, false, [Request(invalid)]),
    [65, 255, 66, 10] = reply(invalid),
    {Later, {latin1, <<>>}} = dreamvm_user_io:decode_input(<<195, 169, $\n>>, latin1),
    {_, []} = dreamvm_user_io:drive_input(Later, false, [Request(later)]),
    [195, 169, 10] = reply(later),

    %% The remainder from a Latin-1 binary read feeds a Unicode list read.
    BinaryRequest = {self(), binary_line, get_line, latin1, start, true},
    Both = <<Fallback/binary, Later/binary>>,
    {_, []} = dreamvm_user_io:drive_input(Both, false, [BinaryRequest, Request(rest)]),
    <<65, 255, 66, 10>> = reply(binary_line),
    [195, 169, 10] = reply(rest),

    {Complete, {utf8, <<16#E2>>}} = dreamvm_user_io:decode_input(<<$A, 16#E2>>, utf8),
    {_, []} = dreamvm_user_io:drive_input(Complete, true, [Request(partial), Request(closed)]),
    "A" = reply(partial),
    eof = reply(closed),
    ok.

batch() ->
    Device = spawn(dreamvm_user_io, loop, [[], dreamvm_host_stderr]),
    try
        Device ! {io_request, self(), batch,
                  {requests, [{put_chars, unicode, erlang, send, [self(), []]}]}},
        receive [] -> ok after 500 -> error(formatter_not_called) end,
        %% Pinned OTP runs the formatter, but has no DREAM host-write BIF.
        {error, send} = reply(batch),
        Device ! {io_request, self(), unknown,
                  {requests, [unknown, {put_chars, unicode, erlang, send, [self(), skipped]}]}},
        {error, request} = reply(unknown),
        receive skipped -> error(continued_after_error) after 0 -> ok end,
        Device ! {io_request, self(), improper, {requests, [{setopts, []} | invalid_tail]}},
        {error, request} = reply(improper),
        ok
    after
        exit(Device, kill)
    end.

reply(Tag) ->
    receive {io_reply, Tag, Reply} -> Reply after 500 -> error({no_reply, Tag}) end.
