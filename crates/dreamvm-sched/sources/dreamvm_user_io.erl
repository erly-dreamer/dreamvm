%% Minimal io_server registered as `user` for DREAM nodes.
%%
%% OTP's full `user_drv` + `group` stack is a TTY controller that manages
%% readline editing, history, job control, and terminal geometry. DREAM is
%% headless; none of that applies. What it _does_ need is a process registered
%% as `user` that speaks the io_server protocol -- specifically:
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
%% group:start/3 `{name, user}` option. The process must be registered before
%% kernel's user supervisor child is considered started (user_sup:init/1 waits
%% up to 10 seconds for `whereis(user)` to be non-undefined).
%%
%% Boot wiring: this module is not yet auto-started by DREAM. The investigation
%% doc at docs/process/user-drv-remsh-investigation.md (Phase A) describes the
%% small Rust-side change needed to wire it into the kernel boot sequence
%% instead of the current `nouser` suppression.
-module(dreamvm_user_io).

-export([start/0, start_link/0, loop/1]).

%% Default io_server opts that mirror group.erl::getopts/1 for a fresh noshell
%% server. Keys: binary, encoding, echo, line_history, expand_fun, log.
-define(DEFAULT_OPTS,
        [{binary,       false},
         {encoding,     latin1},
         {echo,         true},
         {line_history, false},
         {expand_fun,   false},
         {log,          none}]).

-spec start() -> pid().
start() ->
    Pid = spawn(?MODULE, loop, [?DEFAULT_OPTS]),
    register(user, Pid),
    Pid.

-spec start_link() -> {ok, pid()}.
start_link() ->
    Pid = spawn_link(?MODULE, loop, [?DEFAULT_OPTS]),
    register(user, Pid),
    {ok, Pid}.

%% Main receive loop. Opts is a proplist of current io_server options.
-spec loop([{atom(), term()}]) -> no_return().
loop(Opts) ->
    receive
        %% -- output requests --------------------------------------------------

        {io_request, _From, ReplyAs, {put_chars, _Encoding, Chars}} ->
            write_chars(Chars),
            reply(ReplyAs, ok),
            loop(Opts);

        {io_request, _From, ReplyAs, {put_chars, _Encoding, Mod, Fun, Args}} ->
            try apply(Mod, Fun, Args) of
                Chars when is_list(Chars); is_binary(Chars) ->
                    write_chars(Chars),
                    reply(ReplyAs, ok);
                _ ->
                    reply(ReplyAs, {error, request})
            catch
                _:_ ->
                    reply(ReplyAs, {error, request})
            end,
            loop(Opts);

        %% BC with pre-R13: {put_chars, Chars} (latin1 implied)
        {io_request, _From, ReplyAs, {put_chars, Chars}} ->
            write_chars(Chars),
            reply(ReplyAs, ok),
            loop(Opts);

        %% Batch requests
        {io_request, From, ReplyAs, {requests, Reqs}} ->
            NewOpts = handle_requests(Reqs, From, ReplyAs, Opts),
            loop(NewOpts);

        %% -- option requests --------------------------------------------------

        {io_request, _From, ReplyAs, {setopts, NewOpts}} ->
            Merged = merge_opts(NewOpts, Opts),
            reply(ReplyAs, ok),
            loop(Merged);

        {io_request, _From, ReplyAs, getopts} ->
            reply(ReplyAs, Opts),
            loop(Opts);

        %% -- geometry / terminal state ----------------------------------------

        {io_request, _From, ReplyAs, {get_geometry, _What}} ->
            %% DREAM is headless; no terminal dimensions.
            reply(ReplyAs, {error, enotsup}),
            loop(Opts);

        %% -- input requests (headless: eof) -----------------------------------
        %%
        %% Phase C of the remsh plan replaces these with trap-future BIFs that
        %% await input from the remote group leader. For now, eof is the
        %% BEAM-standard response from a noshell io_server with no stdin.
        %%
        %% OTP reference: `lib/kernel/src/group.erl` dumb/3 state: when
        %% `shell =:= noshell` the group responds to get_line with eof after the
        %% buffer is exhausted.

        {io_request, _From, ReplyAs, {get_line, _Encoding, _Prompt}} ->
            reply(ReplyAs, eof),
            loop(Opts);

        {io_request, _From, ReplyAs, {get_chars, _Encoding, _Prompt, _N}} ->
            reply(ReplyAs, eof),
            loop(Opts);

        {io_request, _From, ReplyAs, {get_until, _Encoding, _Prompt, _M, _F, _As}} ->
            reply(ReplyAs, eof),
            loop(Opts);

        {io_request, _From, ReplyAs, {get_password, _Encoding}} ->
            reply(ReplyAs, eof),
            loop(Opts);

        %% -- unknown request --------------------------------------------------

        {io_request, _From, ReplyAs, _Unknown} ->
            reply(ReplyAs, {error, request}),
            loop(Opts);

        %% -- EXIT from a linked process ---------------------------------------

        {'EXIT', _Pid, normal} ->
            loop(Opts);
        {'EXIT', _Pid, _Reason} ->
            %% On abnormal linked-process exit, stay up. `user` outlives
            %% individual shell processes. OTP's user_drv restarts the group;
            %% our stub just keeps running.
            loop(Opts);

        %% -- anything else: discard ------------------------------------------

        _Other ->
            loop(Opts)
    end.

%% Walk a `{requests, Reqs}` batch. Each sub-request is applied in order.
%% OTP's group.erl::putc_requests/4 sends all but the last with `undefined`
%% as the From so ACKs from those are discarded; the last one carries the
%% real From/ReplyAs. We mirror that by handling each inline and only replying
%% once, at the end. Returns (possibly updated) Opts.
handle_requests([], _From, ReplyAs, Opts) ->
    reply(ReplyAs, ok),
    Opts;
handle_requests([{setopts, NewOpts} | Rest], From, ReplyAs, Opts) ->
    Merged = merge_opts(NewOpts, Opts),
    handle_requests(Rest, From, ReplyAs, Merged);
handle_requests([{put_chars, _Encoding, Chars} | Rest], From, ReplyAs, Opts) ->
    write_chars(Chars),
    handle_requests(Rest, From, ReplyAs, Opts);
handle_requests([{put_chars, Chars} | Rest], From, ReplyAs, Opts) ->
    write_chars(Chars),
    handle_requests(Rest, From, ReplyAs, Opts);
handle_requests([_ | Rest], From, ReplyAs, Opts) ->
    %% Unknown sub-request: skip, continue.
    handle_requests(Rest, From, ReplyAs, Opts).

%% Send the io_reply ACK back to the caller.
%% OTP's io.erl::execute_request/3 sends `{io_request, self(), Mref, ...}`
%% and receives `{io_reply, Mref, Reply}`. ReplyAs here is that Mref.
reply(ReplyAs, Reply) ->
    try ReplyAs ! {io_reply, ReplyAs, Reply} catch _:_ -> ok end,
    ok.

%% Write IoData (binary, charlist, iolist) to stdout.
%%
%% DREAM is headless: there is no real TTY driver. The fastest path to
%% the host's stdout is `io:put_chars/2` with `standard_io` -- DREAM's
%% io_format BIF intercept short-circuits that to `std::io::stdout`
%% without a further io_server round-trip (the fast path in io_format.rs
%% applies when GL == self, which is the case for this process).
%%
%% We do NOT call ourselves recursively (which would loop): `standard_io`
%% resolves to `group_leader()`, and for this process its GL is self
%% (registered user process has no explicit GL set), so DREAM's BIF takes
%% the fast path straight to host stdout.
write_chars(Chars) ->
    try io:put_chars(standard_io, Chars) catch _:_ -> ok end,
    ok.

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
