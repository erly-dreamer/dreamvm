%% I/O server for VMs that boot without OTP's terminal stack.
%%
%% The `dreamvm` CLI (`erl`, `iex`, `run`, `escript`, including `-noshell` and
%% `-noinput`) uses OTP's `user_drv` + `group` stack over DREAM's native
%% `prim_tty` implementation, and OTP's own `standard_error` server. This
%% server is registered as `user` (and `standard_error`) only by VMs started
%% without a terminal through the embedding SDK, and by the minimal kernel I/O
%% bootstrap (`ensure_kernel_io/0`) behind `dreamvm-build` snapshots and the
%% core runner. It speaks the ordinary io_server protocol without requiring a
%% controlling terminal.
%%
%% The supported requests are:
%%
%%   - Output: `{io_request, From, ReplyAs, {put_chars, Encoding, Chars}}`
%%             Write Chars to stdout; reply `{io_reply, ReplyAs, ok}`, or
%%             `{io_reply, ReplyAs, {error, Reason}}` when Chars is not
%%             character data (see `put_chars_reply/4`).
%%   - Output: `{io_request, From, ReplyAs, {requests, Reqs}}`
%%             Apply output and option requests in order, stopping at the first error.
%%   - Opts:   `{io_request, From, ReplyAs, {setopts, Opts}}`
%%             Store opts per OTP's proplist shape; reply ok.
%%   - Opts:   `{io_request, From, ReplyAs, getopts}`
%%             Return the stored opts or OTP defaults.
%%   - Input:  `{io_request, From, ReplyAs, {get_line | get_chars | get_until, ...}}`
%%             Read from the VM process's standard-input pipe and preserve
%%             unread input for the next request. Invalid UTF-8 switches the
%%             reader to Latin-1. Closed input returns EOF after complete characters.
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
%% Alongside the io_server this module also installs a minimal `user_drv`
%% responder (`start_user_drv/0`): a process registered as `user_drv` that
%% answers `shell:start_interactive/1`'s raw-mode probe with OTP's exact value
%% (`{error, enotsup}` for `{noshell, raw}` on a non-tty, `ok` for cooked)
%% instead of the `noproc` crash a missing `user_drv` would cause. It does NOT
%% implement the full tty / line-editor shell stack -- see `start_user_drv/0`.
%%
%% Boot wiring: OTP user_sup selects start/0 for headless startup after the
%% kernel starts standard_error. The daemon's postboot ensure_kernel_io/0
%% guard supplies missing minimal servers through private constructors and
%% installs the user_drv responder when that name is absent.
-module(dreamvm_user_io).

-export([start/0, start_link/0,
         start_standard_error/0, start_standard_error_link/0,
         ensure_kernel_io/0,
         start_user_drv/0,
         ensure_preloaded_processes/0,
         start_erts_code_purger/0,
         standard_error_sup_loop/0, standard_error_writer_loop/0,
         loop/2, user_drv_loop/1, init_sink_loop/0,
         host_write/2]).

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
%% `{terminal,false}`). This server is only installed for that non-interactive
%% path, so these are its fixed defaults.
%%
%% Order is irrelevant (callers use `proplists`/`lists:sort`); the key/value set
%% must match.
%% The `{encoding, _}` entry is the conservative POSIX/no-locale default; the
%% live value comes from `default_opts/0`, which overrides it with the
%% boot-resolved host-locale codeset (see `default_opts/0`).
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

%% The default io_server opts with the `{encoding, _}` entry resolved from the
%% host locale codeset.
%%
%% OTP 29 defaults standard_io / standard_error / user to `unicode` when the
%% host's *installed* LC_CTYPE locale has a UTF-8 codeset, else `latin1`
%% (`prim_tty:unicode/1` -> libc setlocale + nl_langinfo). The daemon performs
%% that probe once at boot and seeds the result into
%% `persistent_term:put({dreamvm_user_io, encoding}, latin1 | unicode)`
%% (see `dreamvm-cli`'s `seed_stdio_default_encoding`). Reading it here keeps the
%% non-interactive io_server's default encoding in lockstep with the Rust
%% BIF-intercept
%% fast path. An unset key (older boot path / a test harness that did not seed
%% it) falls back to `latin1` -- the OTP value for the POSIX / no-locale case.
default_opts() ->
    Enc = persistent_term:get({?MODULE, encoding}, latin1),
    lists:keystore(encoding, 1, ?DEFAULT_OPTS, {encoding, Enc}).

%% --- boot entry: register the non-interactive kernel I/O tree ---------------
%%
%% Idempotent bring-up of the two named IO servers a `-noinput`/`-noshell`
%% compat boot needs:
%%
%%   * `standard_error` -- always registered if absent. Compat tools (`erlc`,
%%     `escript`, Elixir's IO) resolve this name even without a terminal.
%%   * `user` -- registered only if absent, so a later/real `user` (e.g. an
%%     interactive `user_drv`) wins. A non-interactive boot uses this server.
%%
%% Each `whereis/1` guard makes a double call (e.g. AC re-running kernel boot,
%% or a `.boot` script that did register `user`) a no-op rather than a
%% `register/2` `badarg`.
-spec ensure_kernel_io() -> ok.
ensure_kernel_io() ->
    ensure_standard_error_tree(),
    case whereis(user) of
        undefined -> _ = start_standard_io(default_opts()), ok;
        _UserPid -> ok
    end,
    case whereis(user_drv) of
        undefined -> _ = start_user_drv(), ok;
        _DrvPid -> ok
    end,
    case whereis(init) of
        undefined -> _ = start_init_sink(), ok;
        _InitPid -> ok
    end,
    ensure_preloaded_processes().

-spec ensure_standard_error_tree() -> ok.
ensure_standard_error_tree() ->
    case whereis(standard_error) of
        undefined -> _ = start_standard_error(), ok;
        _SerrPid -> ok
    end,
    case whereis(standard_error_sup) of
        undefined ->
            Sup = spawn(?MODULE, standard_error_sup_loop, []),
            register_spawned(standard_error_sup, Sup),
            ok;
        _ -> ok
    end,
    case whereis(standard_error_writer) of
        undefined ->
            Writer = spawn(?MODULE, standard_error_writer_loop, []),
            register_spawned(standard_error_writer, Writer),
            ok;
        _ -> ok
    end,
    ok.

%% Discard-only stand-ins for OTP's `standard_error_sup` and the
%% `standard_error` writer: they hold the registered names so `whereis/1`
%% resolves and the boot proceeds, and drop every message they receive.
-spec standard_error_sup_loop() -> no_return().
standard_error_sup_loop() ->
    receive _ -> standard_error_sup_loop() end.

-spec standard_error_writer_loop() -> no_return().
standard_error_writer_loop() ->
    receive _ -> standard_error_writer_loop() end.

%% --- `user` (stdout) -------------------------------------------------------

-spec start() -> pid().
start() ->
    %% The selected OTP user module replaces user_drv's initialization.
    %% Its standard_error sibling already belongs to the kernel supervisor.
    %% Preserve the actual encoding request made by user_drv, rather than
    %% bypassing the io wrapper when installing the headless user process.
    Opts = default_opts(),
    {encoding, DefaultEncoding} = lists:keyfind(encoding, 1, Opts),
    Encoding = case application:get_env(kernel, standard_io_encoding, default) of
        latin1 -> latin1;
        unicode -> unicode;
        _ -> DefaultEncoding
    end,
    ok = io:setopts(standard_error, [{encoding, Encoding}]),
    start_standard_io(lists:keystore(encoding, 1, Opts, {encoding, Encoding})).

%% Bare kernel-I/O bootstrap has no OTP user_sup or io module requirement.
start_standard_io(Opts) ->
    Pid = spawn(?MODULE, loop, [Opts, dreamvm_host_stdout]),
    register_spawned(user, Pid).

%% Linked variants for hosts that manage this server's lifetime through a
%% link. They do not enable `trap_exit`, so an abnormal linked exit kills the
%% server rather than delivering an `EXIT` tuple to the loop.
-spec start_link() -> {ok, pid()}.
start_link() ->
    Pid = spawn_link(?MODULE, loop, [default_opts(), dreamvm_host_stdout]),
    {ok, register_spawned(user, Pid)}.

%% --- `standard_error` (stderr) ---------------------------------------------
%%
%% OTP's `standard_error` server registers under the `standard_error` name and
%% writes to fd 2. We mirror the name + the fd-2 routing without the prim_tty
%% NIF stack: the loop's `write_chars` calls the private `host_write/2` BIF
%% after encoding, which writes to host stderr without an io_server round-trip.
%%
%% OTP source: `lib/kernel/src/standard_error.erl` `server/0`
%% (`register(standard_error, self())`).
-spec start_standard_error() -> pid().
start_standard_error() ->
    Pid = spawn(?MODULE, loop, [default_opts(), dreamvm_host_stderr]),
    register_spawned(standard_error, Pid).

%% See `start_link/0` for the linked-lifetime caveat.
-spec start_standard_error_link() -> {ok, pid()}.
start_standard_error_link() ->
    Pid = spawn_link(?MODULE, loop, [default_opts(), dreamvm_host_stderr]),
    {ok, register_spawned(standard_error, Pid)}.

%% --- `user_drv` (raw-mode probe responder) ---------------------------------
%%
%% OTP's `shell:start_interactive/1` (lib/stdlib/src/shell.erl) is a thin
%% wrapper over `user_drv:start_shell/1`, which is just
%% `gen_statem:call(user_drv, {start_shell, Args})`. On a real OTP node the
%% `user_drv` gen_statem is always running (started by `user_sup`), so the
%% call resolves and the `server({call,_}, {start_shell, Args}, ...)` clause
%% (lib/kernel/src/user_drv.erl) computes the answer:
%%
%%   * `{noshell, raw}`  on a NON-tty -> `{error, enotsup}`
%%   * `{noshell, cooked}` (and bare `noshell`) -> `ok`
%%   * a real interactive shell request on a non-tty -> falls back to the
%%     `old` shell and answers `ok` (it would actually start a tty shell).
%%
%% In a no-TTY launch this module replaces the full stack, so it also installs
%% a small `user_drv` responder. Without one, `gen_statem:call(user_drv, ...)`
%% exits `noproc`; `etop:start/1`, for example, expects its
%% `{noshell, raw}` probe to return `{error, _}` and then selects text output.
%%
%% This responder is the tractable, BEAM-faithful subset: a process registered
%% as `user_drv` that speaks the `gen:call/3` wire protocol for the
%% `{start_shell, Args}` request and replies with OTP's exact value for the
%% non-TTY case, computed with the same `prim_tty:isatty/1` primitive OTP's
%% own `server` clause uses. It does NOT bring up a tty / line editor / job
%% control. Interactive launch modes use the full stack instead.
%%
%% Wire protocol (`lib/stdlib/src/gen.erl::do_call/4`, the `infinity` path that
%% `gen_statem:call/2` uses by default): the caller monitors this process and
%% sends `{'$gen_call', {From, Mref}, Request}`; we reply by sending
%% `From ! {Mref, Reply}`. The monitor means the responder MUST stay alive
%% (a transient process would surface as a `{'DOWN', _, _, _, Reason}` exit on
%% the caller side instead of a reply).
-spec start_user_drv() -> pid().
start_user_drv() ->
    Pid = spawn(?MODULE, user_drv_loop, [false]),
    register_spawned(user_drv, Pid).

%% --- `init` (message sink) -------------------------------------------------
%%
%% `ensure_kernel_io/0` serves VMs that run one function without booting OTP's
%% `init` (`dreamvm run`). Library code still sends `init` its request protocol
%% (`init ! {From, Req}`, replies `{init, Reply}`, `erts/preloaded/src/init.erl`),
%% so this sink answers it for a VM with no arguments and no boot script, which
%% therefore counts as started. Application masters relay io_requests through
%% `init` as their group leader; forward them to the current `user`, as init.erl
%% does. `init:stop/0,1` and `reboot/0` halt: there are no kernel processes to
%% shut down.

-spec ensure_preloaded_processes() -> ok.
ensure_preloaded_processes() ->
    case whereis(erl_prim_loader) of
        undefined -> _ = start_erl_prim_loader(), ok;
        _ -> ok
    end,
    case whereis(erts_code_purger) of
        undefined -> _ = start_erts_code_purger(), ok;
        _ -> ok
    end,
    ensure_literal_area_collector().

%% OTP's literal-area collector, which ERTS starts as a system process before init
%% (`erl_init.c`). It is identified by its system-process entry point.
-spec ensure_literal_area_collector() -> ok.
ensure_literal_area_collector() ->
    IsCollector = fun(Pid) ->
        erts_internal:is_system_process(Pid) andalso
            process_info(Pid, initial_call) =:=
                {initial_call, {erts_literal_area_collector, start, 0}}
    end,
    case lists:any(IsCollector, processes()) of
        false ->
            _ = erts_internal:spawn_system_process(erts_literal_area_collector, start, []),
            ok;
        true ->
            ok
    end.

%% OTP's own loader, which `init:boot/1` starts in its boot process and adopts.
%% `erl_prim_loader` exits with its parent, so a parked process parents it here.
%% Its startup reads `init:get_argument(loader)`, so `init` must already answer.
-spec start_erl_prim_loader() -> pid().
start_erl_prim_loader() ->
    Self = self(),
    {Parent, Mon} = spawn_monitor(fun() ->
        process_flag(trap_exit, true),
        case erl_prim_loader:start() of
            {ok, Pid} ->
                Self ! {self(), {ok, Pid}},
                receive {'EXIT', Pid, Reason} -> exit(Reason) end;
            {error, Reason} -> exit(Reason)
        end
    end),
    receive
        {Parent, {ok, Pid}} ->
            demonitor(Mon, [flush]),
            Pid;
        {'DOWN', Mon, process, Parent, Reason} ->
            error({erl_prim_loader, Reason})
    end.

%% OTP's own code purger, which ERTS starts before init. It registers itself, so
%% wait until it has: code_server sends purge requests to the name.
-spec start_erts_code_purger() -> pid().
start_erts_code_purger() ->
    {Pid, Mon} = spawn_monitor(erts_code_purger, start, []),
    await_registered(erts_code_purger, Pid, Mon).

await_registered(Name, Pid, Mon) ->
    case whereis(Name) of
        Owner when is_pid(Owner) ->
            demonitor(Mon, [flush]),
            Owner;
        undefined ->
            receive
                {'DOWN', Mon, process, Pid, Reason} ->
                    error({Name, Reason})
            after 1 -> await_registered(Name, Pid, Mon)
            end
    end.

-spec start_init_sink() -> pid().
start_init_sink() ->
    Pid = spawn(?MODULE, init_sink_loop, []),
    register_spawned(init, Pid).

register_spawned(Name, Pid) ->
    try register(Name, Pid) of
        true -> Pid
    catch
        error:badarg:Stack ->
            unlink(Pid),
            exit(Pid, kill),
            erlang:raise(error, badarg, Stack)
    end.

-spec init_sink_loop() -> no_return().
init_sink_loop() ->
    receive
        {From, get_arguments} when is_pid(From) ->
            From ! {init, []};
        {From, {get_argument, _Flag}} when is_pid(From) ->
            From ! {init, error};
        {From, get_plain_arguments} when is_pid(From) ->
            From ! {init, []};
        {From, get_status} when is_pid(From) ->
            From ! {init, {started, started}};
        {From, {notify_when_started, _Pid}} when is_pid(From) ->
            From ! {init, started};
        {io_request, _From, _ReplyAs, _Req} = IoReq ->
            %% No `user` server (yet): drop the request instead of crashing.
            case whereis(user) of
                undefined -> ok;
                User -> User ! IoReq
            end;
        {stop, {stop, Status}} ->
            erlang:halt(Status);
        {stop, _} ->
            erlang:halt(0);
        _Any ->
            ok
    end,
    init_sink_loop().

%% `ShellStarted` mirrors OTP's `#state.shell_started` field: `false` while no
%% real shell has been started (the non-interactive steady state -- repeated
%% `{noshell, _}` probes keep re-evaluating), or `true` once a real interactive
%% shell was requested (subsequent calls answer `{error, already_started}`,
%% matching OTP's second `server({call,_}, {start_shell,_}, _State)` clause).
-spec user_drv_loop(boolean()) -> no_return().
user_drv_loop(ShellStarted) ->
    receive
        {'$gen_call', {From, Tag}, {start_shell, Args}} ->
            {Reply, NewShellStarted} = handle_start_shell(Args, ShellStarted),
            From ! {Tag, Reply},
            user_drv_loop(NewShellStarted);
        %% Any other local `gen_statem:call` that reaches this registered
        %% name is not modelled by this responder; answer the BEAM-shaped
        %% "unsupported here" rather than letting the caller block forever
        %% on a reply that never comes. The reply covers the local
        %% infinite-call wire form only: `{'$gen_call', {Pid, Mref}, Req}`
        %% with the bare monitor reference as the tag, which is what a
        %% same-node `gen_statem:call/2` sends.
        {'$gen_call', {From, Tag}, _Other} ->
            From ! {Tag, {error, enotsup}},
            user_drv_loop(ShellStarted);
        _Ignore ->
            user_drv_loop(ShellStarted)
    end.

%% Compute OTP's `{start_shell, Args}` reply for a no-TTY launch.
%%
%% Faithful to `user_drv:server({call,_}, {start_shell, Args}, ...)`:
%%   - A real shell already started -> `{error, already_started}`.
%%   - `initial_shell => noshell`: `ok` iff the requested `input` mode is the
%%     mode the (non-tty) terminal actually ends up in. On a non-tty `raw`
%%     downgrades to `cooked`, so `raw` mismatches -> `{error, enotsup}` and
%%     `cooked` matches -> `ok`. On a real tty `raw` is honoured -> `ok`.
%%   - A non-`noshell` initial shell (a genuine interactive REPL) on a non-tty:
%%     DREAM cannot bring up the tty stack, so we answer `{error, enotsup}`
%%     (the deep `user_drv`/`prim_tty` shell is out of scope here). On a tty we
%%     conservatively also answer `{error, enotsup}` rather than half-starting
%%     a shell this responder does not implement.
handle_start_shell(_Args, true) ->
    {{error, already_started}, true};
handle_start_shell(Args, false) ->
    IsTTY = prim_tty:isatty(stdin) =:= true
        andalso prim_tty:isatty(stdout) =:= true,
    case maps:get(initial_shell, Args, undefined) of
        noshell ->
            Input = maps:get(input, Args, cooked),
            EffectiveMode = effective_terminal_mode(Input, IsTTY),
            Reply = case Input =:= EffectiveMode of
                        true -> ok;
                        false -> {error, enotsup}
                    end,
            {Reply, false};
        undefined ->
            %% No `initial_shell` key: the `shell:start_interactive/0` /
            %% `user_drv:start_shell(#{})` path that `rebar3 shell` uses
            %% (via `apply(shell, start_interactive, [])`).
            %%
            %% OTP's real `user_drv:server/3` (lib/kernel/src/user_drv.erl)
            %% handles this at the `shell_started = false` clause: on a non-tty
            %% `not IsTTY andalso StartShell` raises `enotsup`, the catch arm
            %% sets `shell_started = old`, and then the `undefined` case in the
            %% `{Result, Reply}` match calls `init_local_shell` and replies `ok`.
            %% Subsequent calls hit the `shell_started /= false` guard
            %% and reply `{error, already_started}`.
            %%
             %% OTP authority: lib/kernel/src/user_drv.erl lines 387-467 (OTP 29.1.2).
             %%
             %% Mirror the observable reply contract only: answer `ok` and flip
             %% `ShellStarted` to `true` so the next call returns
             %% `already_started`. No shell process is actually started.
             {ok, true};
        _Other ->
            %% A named or `{remote, Node}` shell was requested. This minimal
            %% responder does not implement the tty shell stack; answer enotsup.
            {{error, enotsup}, false}
    end.

%% The terminal mode a requested input mode actually resolves to. `raw` is only
%% honoured on a real tty; on a non-tty it downgrades to `cooked` (OTP's
%% `not IsTTY andalso Input =:= raw -> error(enotsup)` catch arm leaves the
%% terminal in `cooked`). Any other mode is taken as-is.
effective_terminal_mode(raw, false) -> cooked;
effective_terminal_mode(Mode, _IsTTY) -> Mode.

%% Main receive loop. Opts is a proplist of current io_server options; Device
%% is the host sink (`standard_io` -> stdout, `standard_error` -> stderr) every
%% put_chars routes to. The stdout server opens `{fd, 0, 1}` lazily on its
%% first input request. DREAM's fd-port implementation delivers the host stdin
%% stream as `{Port, {data, Binary}}` followed by `{Port, eof}`. Deferring the
%% open matters for one-shot commands: Tokio's stdin adapter uses a blocking
%% reader that would otherwise keep a VM which never read stdin alive during
%% runtime shutdown. The stderr server has no input side.
-spec loop([{atom(), term()}], dreamvm_host_stdout | dreamvm_host_stderr) -> no_return().
loop(Opts, Device) ->
    {Input, Eof} = initial_input(Device),
    FromEnc = case effective_encoding(Opts) of
        latin1 -> latin1;
        _ -> utf8
    end,
    loop(Opts, Device, Input, {FromEnc, <<>>}, <<>>, Eof, []).

loop(Opts, Device, Input, Decoder, Buffer, Eof, Pending) ->
    receive
        %% -- output requests --------------------------------------------------

        {io_request, From, ReplyAs, {put_chars, _, _} = Request} ->
            reply(From, ReplyAs, output_request(Request, Opts, Device)),
            loop(Opts, Device, Input, Decoder, Buffer, Eof, Pending);

        {io_request, From, ReplyAs, {put_chars, _, _, _, _} = Request} ->
            reply(From, ReplyAs, output_request(Request, Opts, Device)),
            loop(Opts, Device, Input, Decoder, Buffer, Eof, Pending);

        %% Requests without an explicit encoding use latin1.
        {io_request, From, ReplyAs, {put_chars, _} = Request} ->
            reply(From, ReplyAs, output_request(Request, Opts, Device)),
            loop(Opts, Device, Input, Decoder, Buffer, Eof, Pending);

        {io_request, From, ReplyAs, {put_chars, _, _, _} = Request} ->
            reply(From, ReplyAs, output_request(Request, Opts, Device)),
            loop(Opts, Device, Input, Decoder, Buffer, Eof, Pending);

        %% Batch requests
        {io_request, From, ReplyAs, {requests, Reqs}} ->
            NewOpts = handle_requests(Reqs, From, ReplyAs, Opts, Device),
            loop(NewOpts, Device, Input, Decoder, Buffer, Eof, Pending);

        %% -- option requests --------------------------------------------------

        {io_request, From, ReplyAs, {setopts, NewOpts}} ->
            {Reply, Merged} = apply_opts(NewOpts, Opts, Device),
            reply(From, ReplyAs, Reply),
            loop(Merged, Device, Input, Decoder, Buffer, Eof, Pending);

        {io_request, From, ReplyAs, getopts} ->
            reply(From, ReplyAs, Opts),
            loop(Opts, Device, Input, Decoder, Buffer, Eof, Pending);

        %% -- geometry / terminal state ----------------------------------------

        {io_request, From, ReplyAs, {get_geometry, _What}} ->
            %% This server has no terminal dimensions.
            reply(From, ReplyAs, {error, enotsup}),
            loop(Opts, Device, Input, Decoder, Buffer, Eof, Pending);

        %% -- input requests ---------------------------------------------------
        %%
        %% `io_lib` owns the same collection continuations OTP's `group` server
        %% uses. A request remains queued until its collector returns `{stop,
        %% Result, Rest}`; `Rest` becomes the next request's input buffer.

        {io_request, From, ReplyAs, {get_line, Encoding, Prompt}} ->
            write_chars(Device, Prompt, unicode, Opts),
            {ReadyInput, ReadyEof} = ensure_input(Device, Input, Eof),
            Request = {From, ReplyAs, get_line, Encoding, start,
                       proplists:get_value(binary, Opts, false)},
            {NewBuffer, NewPending} =
                drive_input(Buffer, ReadyEof, Pending ++ [Request]),
            loop(Opts, Device, ReadyInput, Decoder, NewBuffer, ReadyEof, NewPending);

        {io_request, From, ReplyAs, {get_chars, Encoding, Prompt, N}} ->
            write_chars(Device, Prompt, unicode, Opts),
            {ReadyInput, ReadyEof} = ensure_input(Device, Input, Eof),
            Request = {From, ReplyAs, {get_chars, N}, Encoding, start,
                       proplists:get_value(binary, Opts, false)},
            {NewBuffer, NewPending} =
                drive_input(Buffer, ReadyEof, Pending ++ [Request]),
            loop(Opts, Device, ReadyInput, Decoder, NewBuffer, ReadyEof, NewPending);

        {io_request, From, ReplyAs, {get_until, Encoding, Prompt, M, F, As}} ->
            write_chars(Device, Prompt, unicode, Opts),
            {ReadyInput, ReadyEof} = ensure_input(Device, Input, Eof),
            Request = {From, ReplyAs, {get_until, M, F, As}, Encoding, start,
                       proplists:get_value(binary, Opts, false)},
            {NewBuffer, NewPending} =
                drive_input(Buffer, ReadyEof, Pending ++ [Request]),
            loop(Opts, Device, ReadyInput, Decoder, NewBuffer, ReadyEof, NewPending);

        {io_request, From, ReplyAs, {get_password, _Encoding}} ->
            %% OTP's noshell group cannot disable echo for a password read.
            reply(From, ReplyAs, {error, enotsup}),
            loop(Opts, Device, Input, Decoder, Buffer, Eof, Pending);

        %% -- host stdin port --------------------------------------------------

        {Input, {data, Bytes}} when is_port(Input), is_binary(Bytes) ->
            {FromEnc, Suffix} = Decoder,
            {Decoded, NextDecoder} = decode_input(<<Suffix/binary, Bytes/binary>>, FromEnc),
            Appended = append_input(Buffer, Decoded),
            {NewBuffer, NewPending} = drive_input(Appended, Eof, Pending),
            loop(Opts, Device, Input, NextDecoder, NewBuffer, Eof, NewPending);

        {Input, eof} when is_port(Input) ->
            %% An unfinished UTF-8 sequence belongs to the reader. Deliver EOF
            %% to the collectors after the complete characters in Buffer.
            {FromEnc, _Suffix} = Decoder,
            {NewBuffer, NewPending} = drive_input(Buffer, true, Pending),
            loop(Opts, Device, Input, {FromEnc, <<>>}, NewBuffer, true, NewPending);

        %% -- unknown request --------------------------------------------------

        {io_request, From, ReplyAs, _Unknown} ->
            reply(From, ReplyAs, {error, request}),
            loop(Opts, Device, Input, Decoder, Buffer, Eof, Pending);

        %% -- EXIT messages -----------------------------------------------------

        {'EXIT', _Pid, normal} ->
            loop(Opts, Device, Input, Decoder, Buffer, Eof, Pending);
        {'EXIT', _Pid, _Reason} ->
            %% Only explicitly sent `EXIT` tuples reach these clauses. This
            %% server does not enable `trap_exit`, so a real linked abnormal
            %% exit is handled by the runtime and terminates the process
            %% instead of delivering a tuple. OTP's `group`/`user_drv` trap
            %% exits and restart their group; this stub neither traps nor
            %% restarts.
            loop(Opts, Device, Input, Decoder, Buffer, Eof, Pending);

        %% -- anything else: discard ------------------------------------------

        _Other ->
            loop(Opts, Device, Input, Decoder, Buffer, Eof, Pending)
    end.

initial_input(dreamvm_host_stdout) -> {none, false};
initial_input(dreamvm_host_stderr) -> {none, true}.

%% Open the process's stdin/stdout fd pair on demand from inside the `user`
%% server so it owns the port and receives its data messages. `eof` keeps the
%% port alive long enough to deliver an explicit EOF event instead of taking
%% the io_server down. If no fd port can be opened, preserve the ordinary
%% closed-input contract.
ensure_input(dreamvm_host_stdout, none, false) ->
    try {open_port({fd, 0, 1}, [binary, eof]), false}
    catch _:_ -> {none, true}
    end;
ensure_input(_Device, Input, Eof) ->
    {Input, Eof}.

%% Keep complete characters in UTF-8 for the collectors. Like OTP's
%% prim_tty reader, switch to Latin-1 at the first invalid UTF-8 byte.
decode_input(Bytes, FromEnc) ->
    case unicode:characters_to_binary(Bytes, FromEnc, utf8) of
        {error, Good, Bad} ->
            Latin1 = unicode:characters_to_binary(Bad, latin1, utf8),
            {<<Good/binary, Latin1/binary>>, {latin1, <<>>}};
        {incomplete, Good, Suffix} ->
            {Good, {FromEnc, Suffix}};
        Decoded when is_binary(Decoded) ->
            {Decoded, {FromEnc, <<>>}}
    end.

append_input(<<>>, Bytes) ->
    Bytes;
append_input(Buffer, Bytes) when is_binary(Buffer) ->
    <<Buffer/binary, Bytes/binary>>;
append_input(eof, _Bytes) ->
    eof.

%% Run queued input requests against the bytes currently available. A
%% collector continuation stays at the head of the queue until more port data
%% arrives. When the port has closed, feed it `eof` once so a partial final line
%% is returned before later reads observe EOF.
drive_input(Buffer, _Eof, []) ->
    {Buffer, []};
drive_input(Buffer, Eof,
            [{From, ReplyAs, Kind, Encoding, Cont, BinaryMode} = Request | Rest]) ->
    case input_chunk(Buffer, Eof, BinaryMode, Encoding) of
        wait ->
            {Buffer, [Request | Rest]};
        {error, Reason} ->
            reply(From, ReplyAs, {error, Reason}),
            drive_input(<<>>, Eof, Rest);
        Data ->
            case collect_input(Kind, Cont, Data, Encoding) of
                {stop, Result, Remaining} ->
                    reply(From, ReplyAs, Result),
                    drive_input(keep_input_rest(Remaining, BinaryMode, Encoding), Eof, Rest);
                _ when Data =:= eof ->
                    reply(From, ReplyAs, {error, collector_name(Kind)}),
                    drive_input(<<>>, Eof, Rest);
                NewCont ->
                    Updated = {From, ReplyAs, Kind, Encoding, NewCont, BinaryMode},
                    case Eof of
                        true -> drive_input(<<>>, true, [Updated | Rest]);
                        false -> {<<>>, [Updated | Rest]}
                    end
            end
    end.

input_chunk(<<>>, false, _BinaryMode, _Encoding) ->
    wait;
input_chunk(Buffer, _Eof, _BinaryMode, _Encoding)
  when Buffer =:= <<>>; Buffer =:= eof ->
    eof;
input_chunk(Buffer, _Eof, true, latin1) ->
    case unicode:characters_to_binary(Buffer, utf8, latin1) of
        Chars when is_binary(Chars) -> Chars;
        _ -> {error, {no_translation, unicode, latin1}}
    end;
input_chunk(Buffer, _Eof, true, _Encoding) ->
    Buffer;
input_chunk(Buffer, _Eof, false, _Encoding) ->
    unicode:characters_to_list(Buffer, utf8).

collector_name({get_until, _, Fun, _}) -> Fun;
collector_name({get_chars, _}) -> get_chars;
collector_name(get_line) -> get_line.

collect_input(get_line, Cont, Data, Encoding) ->
    io_lib:collect_line(Cont, Data, Encoding, []);
collect_input({get_chars, N}, Cont, Data, Encoding) ->
    io_lib:collect_chars(Cont, Data, Encoding, N);
collect_input({get_until, M, F, As}, Cont, Data, Encoding) ->
    io_lib:get_until(Cont, Data, Encoding, {M, F, As}).

keep_input_rest(Rest, true, latin1) when is_binary(Rest) ->
    unicode:characters_to_binary(Rest, latin1, utf8);
keep_input_rest(Rest, _BinaryMode, _Encoding) when is_list(Rest) ->
    unicode:characters_to_binary(Rest, unicode, utf8);
keep_input_rest(Rest, _BinaryMode, _Encoding) -> Rest.

%% Walk a `{requests, Reqs}` batch. Each sub-request is applied in order.
%% OTP's group.erl::putc_requests/4 sends all but the last with `undefined`
%% as the From so ACKs from those are discarded; the last one carries the
%% real From/ReplyAs. We mirror that by handling each inline and only replying
%% once, at the end. Returns (possibly updated) Opts.
%% A sub-request that cannot be written stops the batch and its error becomes
%% the batch's single reply, mirroring `group:putc_requests/4`'s
%% `putc_requests([_|_], Error, _Drv, _From) -> Error` clause: once one write
%% has failed the rest are abandoned rather than emitted past the gap.
handle_requests([], From, ReplyAs, Opts, _Device) ->
    reply(From, ReplyAs, ok),
    Opts;
handle_requests([{setopts, NewOpts} | Rest], From, ReplyAs, Opts, Device) ->
    {Reply, Merged} = apply_opts(NewOpts, Opts, Device),
    case Reply of
        ok -> handle_requests(Rest, From, ReplyAs, Merged, Device);
        Error -> reply(From, ReplyAs, Error), Opts
    end;
handle_requests([Request | Rest], From, ReplyAs, Opts, Device) ->
    case output_request(Request, Opts, Device) of
        ok -> handle_requests(Rest, From, ReplyAs, Opts, Device);
        Error -> reply(From, ReplyAs, Error), Opts
    end;
handle_requests(_ImproperTail, From, ReplyAs, Opts, _Device) ->
    reply(From, ReplyAs, {error, request}),
    Opts.

output_request({put_chars, Encoding, Chars}, Opts, Device)
  when Encoding =:= latin1; Encoding =:= unicode; Encoding =:= utf8 ->
    put_chars_reply(Device, Chars, Encoding, Opts);
output_request({put_chars, Encoding, Mod, Fun, Args}, Opts, Device)
  when Encoding =:= latin1; Encoding =:= unicode; Encoding =:= utf8 ->
    try
        case write_chars(Device, apply(Mod, Fun, Args), Encoding, Opts) of
            ok -> ok;
            {error, Reason} -> {error, Reason};
            error when Device =:= dreamvm_host_stderr -> {error, put_chars};
            error -> {error, Fun}
        end
    catch
        _:_ when Device =:= dreamvm_host_stderr -> {error, put_chars};
        _:_ -> {error, Fun}
    end;
output_request({put_chars, Chars}, Opts, Device) ->
    output_request({put_chars, latin1, Chars}, Opts, Device);
output_request({put_chars, Mod, Fun, Args}, Opts, Device) ->
    output_request({put_chars, latin1, Mod, Fun, Args}, Opts, Device);
output_request(_, _Opts, _Device) ->
    {error, request}.

%% Send the io_reply ACK back to the *caller pid* (`From`), tagged with
%% `ReplyAs`. This mirrors OTP's `group:io_reply/3`
%% (`From ! {io_reply, ReplyAs, Reply}`, lib/kernel/src/group.erl:690) and
%% `io:execute_request/3`, which sends `{io_request, self(), Mref, Req}` and
%% then `receive {io_reply, Mref, Reply}`.
%%
%% The reply MUST target `From` (the caller pid), NOT `ReplyAs` (the opaque
%% ref tag). OTP `io:execute_request/3` waits in that caller for an
%% `{io_reply, ReplyAs, Reply}` message. A reply sent to the bare ref routes
%% through the alias table and never satisfies that receive.
reply(From, ReplyAs, Reply) ->
    try From ! {io_reply, ReplyAs, Reply} catch _:_ -> ok end,
    ok.

%% The io_reply for a put_chars request: `ok`, or the `{error, Reason}` this
%% device's OTP counterpart answers when the payload is not character data.
%%
%% An io_server MUST answer such a payload, not die on it. `io:put_chars(user,
%% a)` is an ordinary user mistake; OTP turns it into `badarg` in the CALLER
%% (`io.erl::o_request/2` maps the device's `{error, Reason}` through
%% `conv_reason/1`) and leaves the device running. Raising inside the loop
%% instead took the server down, and with it `user_sup` and kernel's `user`
%% child -- after which every later `io:*` call had no device to reply and
%% blocked forever. That is the resilience contract as much as the parity one:
%% one bad write must not wedge the VM's output.
%%
%% `Reason` mirrors each device's OTP source exactly, because it reaches the
%% caller's EEP-54 `cause => {device, Reason}`:
%%   * stdout is `user`, served by `group.erl`, whose `putc_request({put_chars,
%%     unicode, Chars}, ...)` answers `{error, {put_chars, unicode, Chars}}`.
%%   * stderr is served by `standard_error.erl`, whose `io_request({put_chars,
%%     unicode, Chars}, ...)` answers the bare `{error, put_chars}`.
put_chars_reply(Device, Chars, RequestEncoding, Opts) ->
    case write_chars(Device, Chars, RequestEncoding, Opts) of
        ok -> ok;
        {error, Reason} -> {error, Reason};
        error when Device =:= dreamvm_host_stderr -> {error, put_chars};
        error -> {error, {put_chars, RequestEncoding, Chars}}
    end.

%% Write IoData (binary, charlist, iolist) to the configured host sink.
%% Returns `ok`, `{error, Reason}` when the host sink reports an I/O failure,
%% or `error` when `Chars` is not valid character data for `RequestEncoding`.
%%
%% Both direct and function-form `put_chars` requests route here so the whole
%% payload validates and encodes before any host write occurs.
%%
%% This no-TTY server writes through one of the DREAM-private sentinels
%% `dreamvm_host_stdout` / `dreamvm_host_stderr`, which `host_write/2` maps to
%% host stdout / stderr.
%%
%% No self-loop: `io:put_chars/2` on a *named device* (`standard_io`,
%% `standard_error`, `user`) now resolves through the io_protocol -- `standard_io`
%% aliases `group_leader()` and the others resolve via `whereis/1` -- so writing
%% this server's host output via those names would route the request back into
%% an io_server (this one, or its GL) and dead-lock. The private sentinels are
%% NOT registered names and are NOT the `standard_io` alias. The private BIF
%% accepts only these two atoms. The `Bytes` have already been transcoded from
%% `RequestEncoding` to `DeviceEncoding` by `encode_for_device/4`, applying
%% OTP `standard_error` `\x{HEX}` escaping (> 255) and `onlcr` newline
%% expansion on `dreamvm_host_stderr` unicode writes.
write_chars(Device, Chars, RequestEncoding, Opts) ->
    case encode_for_device(Device, Chars, RequestEncoding, Opts) of
        {ok, Bytes} ->
            host_write_ok(Device, Bytes);
        error ->
            error
    end.

expand_nl_to_crlf(<<$\n, Rest/binary>>, Acc) ->
    expand_nl_to_crlf(Rest, <<Acc/binary, $\r, $\n>>);
expand_nl_to_crlf(<<Byte, Rest/binary>>, Acc) ->
    expand_nl_to_crlf(Rest, <<Acc/binary, Byte>>);
expand_nl_to_crlf(<<>>, Acc) ->
    Acc.

%% The one host write both request shapes perform. A `{error, Reason}` return
%% from `host_write/2` (e.g. `epipe`, `eio`) propagates to the caller, and a
%% raised writer call folds to `error` -- never a silent `ok`.
host_write_ok(Device, Bytes) ->
    try ?MODULE:host_write(Device, Bytes) of
        ok -> ok;
        {error, Reason} -> {error, Reason};
        _ -> ok
    catch
        _:_ -> error
    end.

%% The selected VM installs this private BIF for the two host sinks. A remote
%% self-call uses the export table so the BIF owns the terminal; an absent BIF
%% fails loudly instead of routing a private sentinel through normal io.erl.
host_write(_Device, _Bytes) ->
    erlang:nif_error(undefined).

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
%%
%% Returns `{ok, Bytes}`, or `error` when `Chars` is not character data at all.
%% The validation is `unicode:characters_to_binary(Chars, unicode, utf8)`
%% returning a binary -- the same predicate OTP's own io_servers apply
%% (`group:putc_request/3` and `standard_error:io_request/2` both gate on
%% `unicode:characters_to_binary(Chars, utf8)`), so an atom, a tuple, an
%% improper list, a codepoint outside the Unicode range, and a bit string that
%% is not a whole number of bytes all reach the caller as `badarg` on both
%% engines.
%%
%% It is deliberately applied for a latin1 device too. Only valid character
%% data can be down-coded: `downcode_latin1/2` walks codepoints and UTF-8
%% binaries, and handing it an atom raised `function_clause` inside the loop.
%%
%% There is no "write it anyway" fallback for input that fails the predicate.
%% A raw high byte (`io:put_chars(user, <<233>>)`) is NOT valid UTF-8 chardata
%% and OTP rejects it on both a unicode and a latin1 device; emitting the byte
%% raw was a silent divergence -- the caller believed a transcoded character
%% had been written and the terminal received mojibake instead.
%% Device-aware transcoding. `dreamvm_host_stderr` mirrors OTP
%% `standard_error:wrap_characters_to_binary/3` for non-latin1 requests:
%% codepoints > 255 escape as `\x{HEX}` under `latin1` encoding (never
%% truncated to low bytes), and actual `$\n` (`U+000A`) codepoints expand to
%% `\r\n` when `{onlcr, true}` is enabled.
encode_for_device(dreamvm_host_stderr, Chars, RequestEncoding, Opts)
  when RequestEncoding =/= latin1 ->
    Onlcr = proplists:get_value(onlcr, Opts, false) =:= true,
    encode_stderr_unicode(Chars, effective_encoding(Opts), Onlcr);
encode_for_device(_Device, Chars, RequestEncoding, Opts) ->
    encode_for_device(Chars, RequestEncoding, effective_encoding(Opts)).

encode_stderr_unicode(Chars, latin1, Onlcr) ->
    case chardata_utf8(Chars) of
        {ok, Utf8Bin} -> {ok, downcode_stderr_latin1(Utf8Bin, Onlcr, <<>>)};
        error -> error
    end;
encode_stderr_unicode(Chars, _DeviceEncoding, true) ->
    case chardata_utf8(Chars) of
        {ok, Utf8Bin} -> {ok, expand_nl_to_crlf(Utf8Bin, <<>>)};
        error -> error
    end;
encode_stderr_unicode(Chars, _DeviceEncoding, false) ->
    chardata_utf8(Chars).

downcode_stderr_latin1(<<$\n, Rest/binary>>, true, Acc) ->
    downcode_stderr_latin1(Rest, true, <<Acc/binary, $\r, $\n>>);
downcode_stderr_latin1(<<C/utf8, Rest/binary>>, Onlcr, Acc) when C =< 255 ->
    downcode_stderr_latin1(Rest, Onlcr, <<Acc/binary, C>>);
downcode_stderr_latin1(<<C/utf8, Rest/binary>>, Onlcr, Acc) ->
    downcode_stderr_latin1(Rest, Onlcr, <<Acc/binary, (latin1_escape(C))/binary>>);
downcode_stderr_latin1(<<>>, _Onlcr, Acc) ->
    Acc.

%% Transcode a `put_chars` payload from `RequestEncoding` to `DeviceEncoding`.
%%
%%   * `(latin1, latin1)` -> `iolist_to_binary/1` (raw Latin-1 bytes; rejects
%%     codepoints > 255 or non-iodata).
%%   * `(latin1, unicode)` -> `unicode:characters_to_binary(Chars, latin1, utf8)`
%%     (promotes Latin-1 bytes such as `<<233>>` to UTF-8).
%%   * `(unicode, latin1)` -> validate and assemble UTF-8 across the whole
%%     iolist with `unicode:characters_to_binary/3` (so valid UTF-8 sequences
%%     split across adjacent binary chunks decode cleanly), then down-code each
%%     codepoint per OTP's non-tty `prim_tty:char_to_latin1/2` (`< 512` to low
%%     byte, `>= 512` to `\x{HEX}`).
%%   * `(unicode, unicode)` -> `unicode:characters_to_binary(Chars, unicode, utf8)`.
encode_for_device(Chars, latin1, latin1) ->
    try iolist_to_binary(Chars) of
        Bin -> {ok, Bin}
    catch
        _:_ -> error
    end;
encode_for_device(Chars, latin1, _DeviceEncoding) ->
    try unicode:characters_to_binary(Chars, latin1, utf8) of
        Bin when is_binary(Bin) -> {ok, Bin};
        _Error -> error
    catch
        _:_ -> error
    end;
encode_for_device(Chars, _RequestEncoding, latin1) ->
    case chardata_utf8(Chars) of
        {ok, Utf8Bin} -> {ok, downcode_utf8_to_latin1(Utf8Bin, <<>>)};
        error -> error
    end;
encode_for_device(Chars, _RequestEncoding, _DeviceEncoding) ->
    chardata_utf8(Chars).

%% `Chars` as a UTF-8 binary, or `error` when it is not character data.
%% `unicode:characters_to_binary/3` raises rather than returning an error tuple
%% for an input that is not even iodata-shaped (an atom, a tuple), so both
%% outcomes have to be folded into the same answer.
chardata_utf8(Chars) ->
    try unicode:characters_to_binary(Chars, unicode, utf8) of
        Bin when is_binary(Bin) -> {ok, Bin};
        _Error -> error
    catch
        _:_ -> error
    end.

%% Down-code a validated UTF-8 binary per OTP's non-tty
%% `prim_tty:char_to_latin1/2` (`< 512` -> low byte, `>= 512` -> `\x{HEX}`).
downcode_utf8_to_latin1(<<C/utf8, Rest/binary>>, Acc) when C < 512 ->
    downcode_utf8_to_latin1(Rest, <<Acc/binary, C>>);
downcode_utf8_to_latin1(<<C/utf8, Rest/binary>>, Acc) ->
    downcode_utf8_to_latin1(Rest, <<Acc/binary, (latin1_escape(C))/binary>>);
downcode_utf8_to_latin1(<<>>, Acc) ->
    Acc.

%% Escape codepoints at 16#200+ per OTP
%% `prim_tty:char_to_latin1/2` for the non-tty case.
latin1_escape(C) ->
    <<"\\x{", (integer_to_binary(C, 16))/binary, "}">>.

%% Applies a `setopts` request to the stored options under each device's
%% applicable keys, shorthand expansions, and value domains, matching OTP
%% 29.1.2 `group.erl` (`dreamvm_host_stdout`) and `standard_error.erl`
%% (`dreamvm_host_stderr`). The whole request validates before anything
%% applies: any unsupported option answers `{error, enotsup}` with stored
%% options unchanged, and an all-valid request applies in order and answers
%% `ok`.
%%
%%   * `dreamvm_host_stdout` (`group.erl`, `shell =:= noshell`):
%%     expands `latin1`, `unicode`, `list`, `{list, Bool}`, `binary`, `echo`;
%%     accepts `{binary, Bool}`, `{encoding, latin1 | unicode | utf8}`,
%%     `{echo, Bool}`, `{log, none | output | input | all}`.
%%     Malformed non-list or improper-list requests answer `{error, enotsup}`
%%     and keep serving instead of crashing the server.
%%   * `dreamvm_host_stderr` (`standard_error.erl`):
%%     answers `{error, {request, {setopts, NewOpts}}}` when `not is_list(NewOpts)`;
%%     expands `latin1`, `unicode`, `utf8`;
%%     accepts `{encoding, latin1 | unicode | utf8}`, `{onlcr, Bool}`,
%%     `{log, none | output | input | all}`.
%%     Improper lists answer `{error, enotsup}` and keep serving.
%%
%% See docs/reference/otp-implementation-differences.md.
apply_opts(NewOpts, Opts, dreamvm_host_stderr) when not is_list(NewOpts) ->
    {{error, {request, {setopts, NewOpts}}}, Opts};
apply_opts(NewOpts, Opts, dreamvm_host_stderr) ->
    case expand_and_validate_stderr_opts(NewOpts, []) of
        {ok, Normalized} -> {ok, merge_opts(Normalized, Opts)};
        Error -> {Error, Opts}
    end;
apply_opts(NewOpts, Opts, dreamvm_host_stdout) when is_list(NewOpts) ->
    case expand_and_validate_stdout_opts(NewOpts, []) of
        {ok, Normalized} -> {ok, merge_opts(Normalized, Opts)};
        Error -> {Error, Opts}
    end;
apply_opts(_NotAList, Opts, dreamvm_host_stdout) ->
    {{error, enotsup}, Opts}.

%% Duplicate options follow each OTP server's precedence: `dreamvm_host_stdout`
%% uses `proplists:get_value` first-wins (`group:do_setopts/2`), while
%% `dreamvm_host_stderr` applies left-to-right last-wins
%% (`standard_error:setopts/1`).
expand_and_validate_stdout_opts([], Acc) ->
    %% Keep reversed so `merge_opts/2` writes earlier options last (first wins).
    {ok, Acc};
expand_and_validate_stdout_opts([latin1 | Rest], Acc) ->
    expand_and_validate_stdout_opts(Rest, [{encoding, latin1} | Acc]);
expand_and_validate_stdout_opts([unicode | Rest], Acc) ->
    expand_and_validate_stdout_opts(Rest, [{encoding, unicode} | Acc]);
expand_and_validate_stdout_opts([binary | Rest], Acc) ->
    expand_and_validate_stdout_opts(Rest, [{binary, true} | Acc]);
expand_and_validate_stdout_opts([list | Rest], Acc) ->
    expand_and_validate_stdout_opts(Rest, [{binary, false} | Acc]);
expand_and_validate_stdout_opts([{list, V} | Rest], Acc) when is_boolean(V) ->
    expand_and_validate_stdout_opts(Rest, [{binary, not V} | Acc]);
expand_and_validate_stdout_opts([echo | Rest], Acc) ->
    expand_and_validate_stdout_opts(Rest, [{echo, true} | Acc]);
expand_and_validate_stdout_opts([{binary, V} | Rest], Acc) when is_boolean(V) ->
    expand_and_validate_stdout_opts(Rest, [{binary, V} | Acc]);
expand_and_validate_stdout_opts([{encoding, E} | Rest], Acc)
    when E =:= unicode; E =:= utf8 ->
    expand_and_validate_stdout_opts(Rest, [{encoding, unicode} | Acc]);
expand_and_validate_stdout_opts([{encoding, latin1} | Rest], Acc) ->
    expand_and_validate_stdout_opts(Rest, [{encoding, latin1} | Acc]);
expand_and_validate_stdout_opts([{echo, V} | Rest], Acc) when is_boolean(V) ->
    expand_and_validate_stdout_opts(Rest, [{echo, V} | Acc]);
expand_and_validate_stdout_opts([{log, L} | Rest], Acc)
    when L =:= none; L =:= output; L =:= input; L =:= all ->
    expand_and_validate_stdout_opts(Rest, [{log, L} | Acc]);
expand_and_validate_stdout_opts(_NotApplicable, _Acc) ->
    {error, enotsup}.

expand_and_validate_stderr_opts([], Acc) ->
    {ok, lists:reverse(Acc)};
expand_and_validate_stderr_opts([latin1 | Rest], Acc) ->
    expand_and_validate_stderr_opts(Rest, [{encoding, latin1} | Acc]);
expand_and_validate_stderr_opts([unicode | Rest], Acc) ->
    expand_and_validate_stderr_opts(Rest, [{encoding, unicode} | Acc]);
expand_and_validate_stderr_opts([utf8 | Rest], Acc) ->
    expand_and_validate_stderr_opts(Rest, [{encoding, unicode} | Acc]);
expand_and_validate_stderr_opts([{encoding, E} | Rest], Acc)
    when E =:= unicode; E =:= utf8 ->
    expand_and_validate_stderr_opts(Rest, [{encoding, unicode} | Acc]);
expand_and_validate_stderr_opts([{encoding, latin1} | Rest], Acc) ->
    expand_and_validate_stderr_opts(Rest, [{encoding, latin1} | Acc]);
expand_and_validate_stderr_opts([{onlcr, V} | Rest], Acc) when is_boolean(V) ->
    expand_and_validate_stderr_opts(Rest, [{onlcr, V} | Acc]);
expand_and_validate_stderr_opts([{log, L} | Rest], Acc)
    when L =:= none; L =:= output; L =:= input; L =:= all ->
    expand_and_validate_stderr_opts(Rest, [{log, L} | Acc]);
expand_and_validate_stderr_opts(_NotApplicable, _Acc) ->
    {error, enotsup}.

%% Merge validated `{Key, Val}` options into the stored proplist. Later entries
%% win over existing entries via `lists:keystore/4`.
merge_opts([], Stored) ->
    Stored;
merge_opts([{Key, Val} | Rest], Stored) ->
    Updated = lists:keystore(Key, 1, Stored, {Key, Val}),
    merge_opts(Rest, Updated).
