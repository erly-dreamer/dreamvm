-module(headless_io_tests).
-export([registration/0, preloaded/0, eof/0, split_utf8/0, batch/0, encoding/0, setopts_validation/0, more/2]).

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
    Stderr = spawn(dreamvm_user_io, loop, [[], dreamvm_host_stderr]),
    Stdout = spawn(dreamvm_user_io, loop, [[], dreamvm_host_stdout]),
    try
        Stderr ! {io_request, self(), batch_err,
                  {requests, [{put_chars, unicode, erlang, send, [self(), []]}]}},
        receive [] -> ok after 500 -> error(formatter_not_called) end,
        %% Pinned OTP runs the formatter, but has no DREAM host-write BIF;
        %% `standard_error` answers `{error, put_chars}`.
        {error, put_chars} = reply(batch_err),
        Stdout ! {io_request, self(), batch_out,
                  {requests, [{put_chars, unicode, erlang, send, [self(), []]}]}},
        receive [] -> ok after 500 -> error(formatter_not_called) end,
        %% `group` answers `{error, Fun}` for MFA failures.
        {error, send} = reply(batch_out),
        Stderr ! {io_request, self(), unknown,
                  {requests, [unknown, {put_chars, unicode, erlang, send, [self(), skipped]}]}},
        {error, request} = reply(unknown),
        receive skipped -> error(continued_after_error) after 0 -> ok end,
        Stderr ! {io_request, self(), improper, {requests, [{setopts, []} | invalid_tail]}},
        {error, request} = reply(improper),
        ok
    after
        exit(Stderr, kill),
        exit(Stdout, kill)
    end.

reply(Tag) ->
    receive {io_reply, Tag, Reply} -> Reply after 500 -> error({no_reply, Tag}) end.

%% `encode_for_device/3` honors both `RequestEncoding` and `DeviceEncoding`:
%%   * `(unicode, latin1)` validates Unicode chardata in a single walk and
%%     matches the two-pass reference byte-for-byte.
%%   * `(unicode, unicode)` encodes valid Unicode chardata as UTF-8.
%%   * `(latin1, latin1)` runs `iolist_to_binary/1` (keeps raw Latin-1 bytes,
%%     rejects codepoints > 255).
%%   * `(latin1, unicode)` promotes Latin-1 bytes/lists to UTF-8 via
%%     `unicode:characters_to_binary(Chars, latin1, utf8)`.
encoding() ->
    UnicodeCases = [
        {[104, 101, 105], latin1},
        {[233], latin1},
        {[256], latin1},
        {[300], latin1},
        {[511], latin1},
        {[512], latin1},
        {[8364], latin1},
        {[16#10FFFF], latin1},
        {[65536], latin1},
        {[104, 8364, 101], latin1},
        {<<"hello"/utf8>>, latin1},
        {<<16#C3, 16#A9>>, latin1},
        {[104, <<"lo"/utf8>>], latin1},
        {[[104, [105]], 106], latin1},
        {<<>>, latin1},
        {[], latin1},
        {[[[]]], latin1},
        {[[]], latin1},
        {[16#110000], latin1},
        {[-1], latin1},
        {[16#D800], latin1},
        {foo, latin1},
        {{a, b}, latin1},
        {[104 | foo], latin1},
        {<<1:3>>, latin1},
        {<<16#FF>>, latin1},
        {[ok, 104], latin1},
        {[104, <<16#FF>>], latin1},
        {[233], utf8},
        {[8364], utf8},
        {<<"héllo"/utf8>>, utf8},
        {foo, utf8}
    ],
    ok = compare_all(UnicodeCases),
    %% Valid UTF-8 sequences split across adjacent binary elements convert cleanly.
    {ok, <<233>>} = dreamvm_user_io:encode_for_device([<<195>>, <<169>>], unicode, latin1),
    {ok, <<"\\x{20AC}">>} =
        dreamvm_user_io:encode_for_device([<<16#E2>>, <<16#82>>, <<16#AC>>], unicode, latin1),
    %% `(latin1, latin1)` and `(latin1, unicode)` request encodings.
    {ok, <<233>>} = dreamvm_user_io:encode_for_device(<<233>>, latin1, latin1),
    {ok, <<233>>} = dreamvm_user_io:encode_for_device([233], latin1, latin1),
    error = dreamvm_user_io:encode_for_device([256], latin1, latin1),
    error = dreamvm_user_io:encode_for_device(foo, latin1, latin1),
    {ok, <<16#C3, 16#A9>>} = dreamvm_user_io:encode_for_device(<<233>>, latin1, unicode),
    {ok, <<16#C3, 16#A9>>} = dreamvm_user_io:encode_for_device([233], latin1, unicode),
    error = dreamvm_user_io:encode_for_device([256], latin1, unicode),
    error = dreamvm_user_io:encode_for_device(<<1:3>>, latin1, unicode),
    %% `dreamvm_host_stderr` escapes codepoints > 255 as `\x{HEX}` under `latin1`
    %% encoding (including `256..511` such as `U+010A`), and translates only
    %% actual `U+000A` newlines under `{onlcr, true}`.
    {ok, <<"\\x{10A}\r\n\\x{20AC}">>} =
        dreamvm_user_io:encode_for_device(
            dreamvm_host_stderr,
            [16#010A, $\n, 16#20AC],
            unicode,
            [{encoding, latin1}, {onlcr, true}]
        ),
    {ok, <<255, "\\x{100}\\x{10A}\\x{1FF}\\x{200}\n">>} =
        dreamvm_user_io:encode_for_device(
            dreamvm_host_stderr,
            [255, 256, 16#010A, 511, 512, $\n],
            unicode,
            [{encoding, latin1}, {onlcr, false}]
        ),
    {ok, <<"a\r\nb">>} =
        dreamvm_user_io:encode_for_device(
            dreamvm_host_stderr,
            <<"a\nb">>,
            unicode,
            [{encoding, unicode}, {onlcr, true}]
        ),
    ok.

compare_all([{Chars, Enc} | Rest]) ->
    New = dreamvm_user_io:encode_for_device(Chars, unicode, Enc),
    Old = old_encode(Chars, Enc),
    case New =:= Old of
        true -> compare_all(Rest);
        false -> erlang:error({encode_mismatch, {Chars, Enc}, New, Old})
    end;
compare_all([]) ->
    ok.

%% The previous semantics, verbatim: one `characters_to_binary` validation
%% pass, then a separate down-code pass over the original chardata.
old_encode(Chars, latin1) ->
    case chardata_ref(Chars) of
        {ok, _Utf8} -> {ok, ref_downcode(Chars, <<>>)};
        error -> error
    end;
old_encode(Chars, _Encoding) ->
    chardata_ref(Chars).

chardata_ref(Chars) ->
    try unicode:characters_to_binary(Chars, unicode, utf8) of
        Bin when is_binary(Bin) -> {ok, Bin};
        _Error -> error
    catch
        _:_ -> error
    end.

ref_downcode([], Acc) ->
    Acc;
ref_downcode([H | T], Acc) when is_integer(H), H < 512 ->
    ref_downcode(T, <<Acc/binary, H>>);
ref_downcode([H | T], Acc) when is_integer(H) ->
    ref_downcode(T, <<Acc/binary, (ref_escape(H))/binary>>);
ref_downcode([H | T], Acc) ->
    ref_downcode(T, ref_downcode(H, Acc));
ref_downcode(<<C/utf8, Rest/binary>>, Acc) when C < 512 ->
    ref_downcode(Rest, <<Acc/binary, C>>);
ref_downcode(<<C/utf8, Rest/binary>>, Acc) ->
    ref_downcode(Rest, <<Acc/binary, (ref_escape(C))/binary>>);
ref_downcode(<<Byte, Rest/binary>>, Acc) ->
    ref_downcode(Rest, <<Acc/binary, Byte>>);
ref_downcode(<<>>, Acc) ->
    Acc.

ref_escape(C) ->
    <<"\\x{", (integer_to_binary(C, 16))/binary, "}">>.


%% `setopts` validates the whole request per device against OTP 29.1.2's
%% `group.erl` (`dreamvm_host_stdout`) and `standard_error.erl`
%% (`dreamvm_host_stderr`) keys, shorthand expansions, and value domains
%% before applying anything.
setopts_validation() ->
    Stdout = spawn(dreamvm_user_io, loop, [[{encoding, unicode}], dreamvm_host_stdout]),
    Stderr = spawn(dreamvm_user_io, loop, [[{encoding, unicode}], dreamvm_host_stderr]),
    try
        %% -- dreamvm_host_stdout (`group.erl`) --------------------------------
        Stdout ! {io_request, self(), u1, {setopts, [binary, echo, latin1]}},
        ok = reply(u1),
        Stdout ! {io_request, self(), ug1, getopts},
        UOpts1 = reply(ug1),
        true = proplists:get_value(binary, UOpts1),
        true = proplists:get_value(echo, UOpts1),
        latin1 = proplists:get_value(encoding, UOpts1),

        Stdout ! {io_request, self(), u2, {setopts, [{list, true}, unicode]}},
        ok = reply(u2),
        Stdout ! {io_request, self(), ug2, getopts},
        UOpts2 = reply(ug2),
        false = proplists:get_value(binary, UOpts2),
        unicode = proplists:get_value(encoding, UOpts2),

        Stdout ! {io_request, self(), u3, {setopts, [{list, false}, {echo, false}, {encoding, utf8}]}},
        ok = reply(u3),
        Stdout ! {io_request, self(), ug3, getopts},
        UOpts3 = reply(ug3),
        true = proplists:get_value(binary, UOpts3),
        false = proplists:get_value(echo, UOpts3),
        unicode = proplists:get_value(encoding, UOpts3),

        lists:foreach(
            fun(LogMode) ->
                Tag = {u_log, LogMode},
                Stdout ! {io_request, self(), Tag, {setopts, [{log, LogMode}]}},
                ok = reply(Tag)
            end,
            [none, output, input, all]
        ),

        StdoutRejects = [
            [{bogus, 1}],
            [bogus_atom],
            [utf8],
            [{onlcr, true}],
            [{list, maybe_val}],
            [{encoding, {unicode, latin1}}],
            [{encoding, nonsense}],
            [{log, self()}],
            [{echo, maybe_val}],
            [{terminal, true}],
            [{stdout, true}],
            [{stderr, true}],
            [{stdin, true}],
            [{line_history, true}],
            [{expand_fun, 5}],
            [{binary}, {bogus, 1}],
            [{encoding, latin1}, {eul3, x}],
            not_a_list,
            [binary | bad_tail]
        ],
        reject_all(Stdout, StdoutRejects),

        %% Duplicate option precedence on `dreamvm_host_stdout` matches OTP `group.erl`
        %% (first option wins).
        Stdout ! {io_request, self(), u_dup1, {setopts, [{binary, false}, {binary, true}]}},
        ok = reply(u_dup1),
        Stdout ! {io_request, self(), ug_dup1, getopts},
        false = proplists:get_value(binary, reply(ug_dup1)),
        Stdout ! {io_request, self(), u_dup2, {setopts, [{binary, true}, {binary, false}]}},
        ok = reply(u_dup2),
        Stdout ! {io_request, self(), ug_dup2, getopts},
        true = proplists:get_value(binary, reply(ug_dup2)),

        %% Raising MFA `put_chars` on `dreamvm_host_stdout` returns `{error, Fun}`.
        Stdout ! {io_request, self(), u_mfa_err, {put_chars, unicode, erlang, hd, [[]]}},
        {error, hd} = reply(u_mfa_err),

        %% Rejected requests leave stored options unchanged.
        Stdout ! {io_request, self(), ug4, getopts},
        UOpts4 = reply(ug4),
        unicode = proplists:get_value(encoding, UOpts4),
        true = proplists:get_value(binary, UOpts4),
        false = proplists:get_value(echo, UOpts4),
        all = proplists:get_value(log, UOpts4),

        %% -- dreamvm_host_stderr (`standard_error.erl`) -----------------------
        Stderr ! {io_request, self(), e1, {setopts, [latin1, {onlcr, true}, {log, output}]}},
        ok = reply(e1),
        Stderr ! {io_request, self(), eg1, getopts},
        EOpts1 = reply(eg1),
        latin1 = proplists:get_value(encoding, EOpts1),
        true = proplists:get_value(onlcr, EOpts1),
        output = proplists:get_value(log, EOpts1),

        Stderr ! {io_request, self(), e2, {setopts, [unicode, {onlcr, false}, {log, all}]}},
        ok = reply(e2),
        Stderr ! {io_request, self(), e3, {setopts, [utf8, {log, input}]}},
        ok = reply(e3),
        Stderr ! {io_request, self(), e4, {setopts, [{encoding, utf8}, {log, none}]}},
        ok = reply(e4),
        Stderr ! {io_request, self(), eg2, getopts},
        EOpts2 = reply(eg2),
        unicode = proplists:get_value(encoding, EOpts2),
        false = proplists:get_value(onlcr, EOpts2),
        none = proplists:get_value(log, EOpts2),

        %% Duplicate option precedence on `dreamvm_host_stderr` matches OTP
        %% `standard_error.erl` (last option wins).
        Stderr ! {io_request, self(), e_dup, {setopts, [{encoding, unicode}, {encoding, latin1}]}},
        ok = reply(e_dup),
        Stderr ! {io_request, self(), eg_dup, getopts},
        latin1 = proplists:get_value(encoding, reply(eg_dup)),

        %% Raising MFA `put_chars` on `dreamvm_host_stderr` returns `{error, put_chars}`.
        Stderr ! {io_request, self(), e_mfa_err, {put_chars, unicode, erlang, hd, [[]]}},
        {error, put_chars} = reply(e_mfa_err),

        %% Non-list on stderr answers `{error, {request, {setopts, NewOpts}}}`.
        Stderr ! {io_request, self(), e_nonlist, {setopts, bad_opts}},
        {error, {request, {setopts, bad_opts}}} = reply(e_nonlist),

        StderrRejects = [
            [binary],
            [list],
            [{binary, true}],
            [{list, true}],
            [echo],
            [{echo, false}],
            [{onlcr, maybe_val}],
            [{log, self()}],
            [{encoding, bogus}],
            [latin1 | bad_tail]
        ],
        reject_all(Stderr, StderrRejects),
        ok
    after
        exit(Stdout, kill),
        exit(Stderr, kill)
    end.

reject_all(_Device, []) ->
    ok;
reject_all(Device, [Opts | Rest]) ->
    Tag = {reject, Opts},
    Device ! {io_request, self(), Tag, {setopts, Opts}},
    {error, enotsup} = reply(Tag),
    reject_all(Device, Rest).
