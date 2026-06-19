%% Minimal io_server registered as `user` (and `standard_error`) for DREAM
%% nodes.
%%
%% OTP's full `user_drv` + `group` stack is a TTY controller that manages
%% readline editing, history, job control, and terminal geometry, and a
%% separate `standard_error` server (`lib/kernel/src/standard_error.erl`)
%% drives `prim_tty` with `ofd => stderr`. DREAM is headless and does not
%% load `prim_tty_nif.so`, so neither of those NIF-backed servers comes up:
%% OTP's `standard_error:start/0` raises inside `prim_tty:init/1`, its
%% `restart => temporary` kernel_sup child dies, and `whereis(standard_error)`
%% stays `undefined`. That breaks every compat tool that touches stderr before
%% writing output -- notably `erl_compile:compile_cmdline1/1` (the `erlc`
%% worker), which does `StdError = whereis(standard_error), group_leader(
%% StdError, self())`: with `StdError =:= undefined`, `group_leader/2` raises
%% `badarg` before any `.beam` is written.
%%
%% This module is the faithful headless subset: a single io_server loop that
%% can be registered under either name. What it needs to speak is the io_server
%% protocol -- specifically:
%%
%%   - Output: `{io_request, From, ReplyAs, {put_chars, Encoding, Chars}}`
%%             Write Chars to stdout; reply `{io_reply, ReplyAs, ok}`.
%%   - Output: `{io_request, From, ReplyAs, {requests, Reqs}}`
%%             Walk Reqs in order, applying each, reply ok when done.
%%   - Opts:   `{io_request, From, ReplyAs, {setopts, Opts}}`
%%             Store opts per OTP's proplist shape; reply ok.
%%   - Opts:   `{io_request, From, ReplyAs, getopts}`
%%             Return the stored opts or OTP defaults.
%%   - Input:  `{io_request, From, ReplyAs, {get_line | get_chars | get_until, ...}}`
%%             DREAM is headless: reply `{io_reply, ReplyAs, eof}` for now.
%%             Phase C of the remsh plan wires real get_line via a trap-future.
%%   - Unknown: reply `{io_reply, ReplyAs, {error, request}}`.
%%
%% OTP source authority:
%%   lib/kernel/src/group.erl -- handle_info/3 for the full protocol shape.
%%   lib/stdlib/src/io.erl    -- execute_request/3 for the send/receive cycle.
%%
%% Registration: `register(user, self())` mirrors OTP's user_sup relay/1 and
%% group:start/3 `{name, user}` option; `register(standard_error, self())`
%% mirrors OTP's `standard_error:server/0`. The process must be registered
%% before kernel's user supervisor child is considered started (user_sup:init/1
%% waits up to 10 seconds for `whereis(user)` to be non-undefined), and before
%% any compat tool reads `whereis(standard_error)`.
%%
%% Boot wiring: started by DREAM's daemon boot (`daemon_cmd.rs::
%% register_kernel_io_processes`) for the `-noinput`/`-noshell` compat modes,
%% which spawns `dreamvm_user_io:start_standard_error/0` and (when no `user` is
%% already registered) `dreamvm_user_io:start/0`.
-module(dreamvm_user_io).

-export([start/0, start_link/0,
         start_standard_error/0, start_standard_error_link/0,
         ensure_kernel_io/0,
         loop/2]).

%% Default io_server opts that mirror group.erl::getopts/1 for a fresh noshell
%% server on a non-tty.
%%
%% C BEAM's `group:getopts/1` returns
%%   [{expand_fun,false},{echo,false},{line_history,false},{log,none},
%%    {binary,false},{encoding,latin1},{terminal,false},
%%    {stderr,false},{stdin,false},{stdout,false}]
%% for a `-noshell` server whose driver is not a terminal: `echo` is `not Dumb`
%% (noshell is dumb, so `false`), `line_history` (save_history) is `false`, and
%% `get_terminal_state/1` reports a `#{stdin|stdout|stderr => false}` map that
%% `getopts/1` flattens in (with `{terminal, maps:get(stdout, Terminal)}` ->
%% `{terminal,false}`). DREAM is always headless, so these are the fixed reply.
%% Earlier this list reported `echo => true` and omitted the terminal keys,
%% diverging from C BEAM's `io:getopts()`.
%%
%% Order is irrelevant (callers use `proplists`/`lists:sort`); the key/value set
%% must match.
-define(DEFAULT_OPTS,
        [{binary,       false},
         {encoding,     latin1},
         {echo,         false},
         {line_history, false},
         {expand_fun,   false},
         {log,          none},
         {terminal,     false},
         {stderr,       false},
         {stdin,        false},
         {stdout,       false}]).

%% --- boot entry: register the headless kernel IO tree ----------------------
%%
%% Idempotent bring-up of the two named IO servers a `-noinput`/`-noshell`
%% compat boot needs:
%%
%%   * `standard_error` -- always registered if absent. OTP's real
%%     `standard_error` kernel_sup child (`restart => temporary`) dies on
%%     DREAM because it drives the `prim_tty` NIF stack, leaving the name
%%     unbound. Compat tools (`erlc`, `escript`, Elixir's IO) read
%%     `whereis(standard_error)` and route errors there, so it MUST exist.
%%   * `user` -- registered only if absent, so a later/real `user` (e.g. an
%%     interactive `user_drv`) wins. A bare daemon boot has none, so the
%%     headless server fills the slot.
%%
%% Each `whereis/1` guard makes a double call (e.g. AC re-running kernel boot,
%% or a `.boot` script that did register `user`) a no-op rather than a
%% `register/2` `badarg`.
-spec ensure_kernel_io() -> ok.
ensure_kernel_io() ->
    case whereis(standard_error) of
        undefined -> _ = start_standard_error(), ok;
        _SerrPid -> ok
    end,
    case whereis(user) of
        undefined -> _ = start(), ok;
        _UserPid -> ok
    end,
    ok.

%% --- `user` (stdout) -------------------------------------------------------

-spec start() -> pid().
start() ->
    Pid = spawn(?MODULE, loop, [?DEFAULT_OPTS, standard_io]),
    register(user, Pid),
    Pid.

-spec start_link() -> {ok, pid()}.
start_link() ->
    Pid = spawn_link(?MODULE, loop, [?DEFAULT_OPTS, standard_io]),
    register(user, Pid),
    {ok, Pid}.

%% --- `standard_error` (stderr) ---------------------------------------------
%%
%% OTP's `standard_error` server registers under the `standard_error` name and
%% writes to fd 2. We mirror the name + the fd-2 routing without the prim_tty
%% NIF stack: the loop's `write_chars` routes to `standard_error` (fd 2) via
%% DREAM's `io:put_chars/2` BIF intercept, which classifies the `standard_error`
%% device straight to host stderr (no io_server round-trip, so no self-loop).
%%
%% OTP source: `lib/kernel/src/standard_error.erl` `server/0`
%% (`register(standard_error, self())`).
-spec start_standard_error() -> pid().
start_standard_error() ->
    Pid = spawn(?MODULE, loop, [?DEFAULT_OPTS, standard_error]),
    register(standard_error, Pid),
    Pid.

-spec start_standard_error_link() -> {ok, pid()}.
start_standard_error_link() ->
    Pid = spawn_link(?MODULE, loop, [?DEFAULT_OPTS, standard_error]),
    register(standard_error, Pid),
    {ok, Pid}.

%% Main receive loop. Opts is a proplist of current io_server options; Device
%% is the host sink (`standard_io` -> stdout, `standard_error` -> stderr) every
%% put_chars routes to.
-spec loop([{atom(), term()}], standard_io | standard_error) -> no_return().
loop(Opts, Device) ->
    receive
        %% -- output requests --------------------------------------------------

        {io_request, From, ReplyAs, {put_chars, _Encoding, Chars}} ->
            write_chars(Device, Chars, effective_encoding(Opts)),
            reply(From, ReplyAs, ok),
            loop(Opts, Device);

        {io_request, From, ReplyAs, {put_chars, _Encoding, Mod, Fun, Args}} ->
            try apply(Mod, Fun, Args) of
                Chars when is_list(Chars); is_binary(Chars) ->
                    write_chars(Device, Chars, effective_encoding(Opts)),
                    reply(From, ReplyAs, ok);
                _ ->
                    reply(From, ReplyAs, {error, request})
            catch
                _:_ ->
                    reply(From, ReplyAs, {error, request})
            end,
            loop(Opts, Device);

        %% BC with pre-R13: {put_chars, Chars} (latin1 implied)
        {io_request, From, ReplyAs, {put_chars, Chars}} ->
            write_chars(Device, Chars, effective_encoding(Opts)),
            reply(From, ReplyAs, ok),
            loop(Opts, Device);

        %% Batch requests
        {io_request, From, ReplyAs, {requests, Reqs}} ->
            NewOpts = handle_requests(Reqs, From, ReplyAs, Opts, Device),
            loop(NewOpts, Device);

        %% -- option requests --------------------------------------------------

        {io_request, From, ReplyAs, {setopts, NewOpts}} ->
            Merged = merge_opts(NewOpts, Opts),
            reply(From, ReplyAs, ok),
            loop(Merged, Device);

        {io_request, From, ReplyAs, getopts} ->
            reply(From, ReplyAs, Opts),
            loop(Opts, Device);

        %% -- geometry / terminal state ----------------------------------------

        {io_request, From, ReplyAs, {get_geometry, _What}} ->
            %% DREAM is headless; no terminal dimensions.
            reply(From, ReplyAs, {error, enotsup}),
            loop(Opts, Device);

        %% -- input requests (headless: eof) -----------------------------------
        %%
        %% Phase C of the remsh plan replaces these with trap-future BIFs that
        %% await input from the remote group leader. For now, eof is the
        %% BEAM-standard response from a noshell io_server with no stdin.
        %%
        %% OTP reference: `lib/kernel/src/group.erl` dumb/3 state: when
        %% `shell =:= noshell` the group responds to get_line with eof after the
        %% buffer is exhausted.

        {io_request, From, ReplyAs, {get_line, _Encoding, _Prompt}} ->
            reply(From, ReplyAs, eof),
            loop(Opts, Device);

        {io_request, From, ReplyAs, {get_chars, _Encoding, _Prompt, _N}} ->
            reply(From, ReplyAs, eof),
            loop(Opts, Device);

        {io_request, From, ReplyAs, {get_until, _Encoding, _Prompt, _M, _F, _As}} ->
            reply(From, ReplyAs, eof),
            loop(Opts, Device);

        {io_request, From, ReplyAs, {get_password, _Encoding}} ->
            reply(From, ReplyAs, eof),
            loop(Opts, Device);

        %% -- unknown request --------------------------------------------------

        {io_request, From, ReplyAs, _Unknown} ->
            reply(From, ReplyAs, {error, request}),
            loop(Opts, Device);

        %% -- EXIT from a linked process ---------------------------------------

        {'EXIT', _Pid, normal} ->
            loop(Opts, Device);
        {'EXIT', _Pid, _Reason} ->
            %% On abnormal linked-process exit, stay up. `user` outlives
            %% individual shell processes. OTP's user_drv restarts the group;
            %% our stub just keeps running.
            loop(Opts, Device);

        %% -- anything else: discard ------------------------------------------

        _Other ->
            loop(Opts, Device)
    end.

%% Walk a `{requests, Reqs}` batch. Each sub-request is applied in order.
%% OTP's group.erl::putc_requests/4 sends all but the last with `undefined`
%% as the From so ACKs from those are discarded; the last one carries the
%% real From/ReplyAs. We mirror that by handling each inline and only replying
%% once, at the end. Returns (possibly updated) Opts.
handle_requests([], From, ReplyAs, Opts, _Device) ->
    reply(From, ReplyAs, ok),
    Opts;
handle_requests([{setopts, NewOpts} | Rest], From, ReplyAs, Opts, Device) ->
    Merged = merge_opts(NewOpts, Opts),
    handle_requests(Rest, From, ReplyAs, Merged, Device);
handle_requests([{put_chars, _Encoding, Chars} | Rest], From, ReplyAs, Opts, Device) ->
    write_chars(Device, Chars, effective_encoding(Opts)),
    handle_requests(Rest, From, ReplyAs, Opts, Device);
handle_requests([{put_chars, Chars} | Rest], From, ReplyAs, Opts, Device) ->
    write_chars(Device, Chars, effective_encoding(Opts)),
    handle_requests(Rest, From, ReplyAs, Opts, Device);
handle_requests([_ | Rest], From, ReplyAs, Opts, Device) ->
    %% Unknown sub-request: skip, continue.
    handle_requests(Rest, From, ReplyAs, Opts, Device).

%% Send the io_reply ACK back to the *caller pid* (`From`), tagged with
%% `ReplyAs`. This mirrors OTP's `group:io_reply/3`
%% (`From ! {io_reply, ReplyAs, Reply}`, lib/kernel/src/group.erl:690) and
%% `io:execute_request/3`, which sends `{io_request, self(), Mref, Req}` and
%% then `receive {io_reply, Mref, Reply}`.
%%
%% The reply MUST target `From` (the caller pid), NOT `ReplyAs` (the opaque
%% ref tag). DREAM's `io:format` BIF registers the reply rendezvous keyed by
%% the ref under the *caller's* process entry (`io_reply_waiters`), and
%% `ProcessTable::send_with_token` intercepts an `{io_reply, Ref, _}` addressed
%% to that pid and fills the trap slot. A reply sent to the bare ref instead
%% routes through the alias table (where the ref is not registered) and is
%% silently dropped -- the caller's io trap never resolves and any process tree
%% doing io:format under this server wedges (the B-CT-GL boot symptom).
reply(From, ReplyAs, Reply) ->
    try From ! {io_reply, ReplyAs, Reply} catch _:_ -> ok end,
    ok.

%% Write IoData (binary, charlist, iolist) to the configured host sink.
%%
%% DREAM is headless: there is no real TTY driver. The fastest path to the
%% host's stdout/stderr is `io:put_chars/2` with the `standard_io` /
%% `standard_error` device atom -- DREAM's io_format BIF intercept
%% short-circuits both to `std::io::stdout` / `std::io::stderr` without a
%% further io_server round-trip (`classify_device` in io_format.rs).
%%
%% No self-loop: `io:put_chars(standard_error, _)` is a BIF intercept that
%% writes straight to host fd 2; it does NOT resolve `whereis(standard_error)`
%% and re-enter this server. The `standard_io` device resolves to this
%% process's group leader, which is self (a registered server has no explicit
%% GL), so DREAM takes the fast path straight to host stdout.
write_chars(Device, Chars, Encoding) ->
    Bytes = encode_for_device(Chars, Encoding),
    try io:put_chars(Device, Bytes) catch _:_ -> ok end,
    ok.

%% The effective output encoding of this server, read from its stored opts.
%% Defaults to `latin1` (the OTP `-noshell` standard_io default) when no
%% `{encoding, _}` opt has been set -- matching `?DEFAULT_OPTS`.
effective_encoding(Opts) ->
    proplists:get_value(encoding, Opts, latin1).

%% Down-code output to match C BEAM's `-noshell` standard_io behaviour.
%%
%% A `~ts` request reaches this server in one of two shapes, and BOTH may carry
%% codepoints above 255:
%%
%%   * `{put_chars, unicode, Chars}` -- `Chars` is a unicode binary or charlist
%%     the producer already assembled.
%%   * `{put_chars, unicode, io_lib, format, Args}` -- the function form; we
%%     `apply(io_lib, format, Args)`, which returns a *deep charlist of
%%     codepoints* (e.g. `[[8364]]`), NOT UTF-8 bytes.
%%
%% So the payload is unicode codepoints, not pre-encoded bytes:
%% `iolist_to_binary/1` would raise `badarg` on any codepoint > 255 (which
%% crashed the io_server and wedged the caller's io trap). Down-code each
%% codepoint per OTP's `prim_tty:char_to_latin1/2` (lib/kernel/src/prim_tty.erl)
%% for the non-tty case:
%%
%%   * `CP >= 512` (16#200) -> the literal ASCII escape `\x{HEX}` with uppercase
%%     hex digits, no leading zeros (`integer_to_binary(CP, 16)`).
%%   * otherwise (CP < 512) -> the single byte `<<CP>>`, which truncates a
%%     256..511 codepoint to its low byte (`CP band 255`), as `<<CP>>` does.
%%
%% The octal `\NNN` middle clause of `char_to_latin1/2` is gated on `TTY=true`
%% and so does NOT apply to the non-tty `-noshell` server. Proven against
%% OTP 29: `[233]` -> `e9`; `[256]` -> `00`; `[300]` -> `2c`; `[511]` -> `ff`;
%% `[512]` -> `\x{200}`; `[8364]` -> `\x{20AC}`.
encode_for_device(Chars, latin1) ->
    downcode_latin1(Chars, <<>>);
encode_for_device(Chars, _Encoding) ->
    Chars.

%% Walk an iodata payload of unicode codepoints, appending each codepoint's
%% latin1 down-coded byte(s). An embedded binary is treated as UTF-8 bytes and
%% decoded a codepoint at a time; an embedded integer is a codepoint directly;
%% nested lists recurse. A binary byte that is not a valid UTF-8 sequence start
%% (a raw latin1 byte that never went through ~ts conversion) passes through.
downcode_latin1([], Acc) ->
    Acc;
downcode_latin1([H | T], Acc) when is_integer(H) ->
    downcode_latin1(T, <<Acc/binary, (latin1_bytes(H))/binary>>);
downcode_latin1([H | T], Acc) ->
    downcode_latin1(T, downcode_latin1(H, Acc));
downcode_latin1(<<C/utf8, Rest/binary>>, Acc) ->
    downcode_latin1(Rest, <<Acc/binary, (latin1_bytes(C))/binary>>);
downcode_latin1(<<Byte, Rest/binary>>, Acc) ->
    downcode_latin1(Rest, <<Acc/binary, Byte>>);
downcode_latin1(<<>>, Acc) ->
    Acc.

%% One codepoint to its latin1 down-coded byte(s), per OTP
%% `prim_tty:char_to_latin1/2` for the non-tty case: escape at 16#200+,
%% otherwise the truncated low byte.
latin1_bytes(C) when C >= 512 ->
    <<"\\x{", (integer_to_binary(C, 16))/binary, "}">>;
latin1_bytes(C) ->
    <<C>>.

%% Merge a new proplist of opts into the stored opts. Later entries in
%% NewOpts win over existing entries (matching OTP's do_setopts behaviour
%% which calls lists:keystore on each recognised key).
merge_opts([], Stored) ->
    Stored;
merge_opts([{Key, Val} | Rest], Stored) ->
    Updated = lists:keystore(Key, 1, Stored, {Key, Val}),
    merge_opts(Rest, Updated);
merge_opts([Key | Rest], Stored) when is_atom(Key) ->
    %% Bare atom shortcut (e.g. `binary`, `list`) -- expand per OTP's
    %% proplists:unfold / expand_encoding convention and recurse.
    Expanded = case Key of
        binary  -> [{binary, true}];
        list    -> [{binary, false}];
        latin1  -> [{encoding, latin1}];
        unicode -> [{encoding, unicode}];
        utf8    -> [{encoding, utf8}];
        _       -> []
    end,
    merge_opts(Expanded ++ Rest, Stored);
merge_opts([_ | Rest], Stored) ->
    merge_opts(Rest, Stored).
