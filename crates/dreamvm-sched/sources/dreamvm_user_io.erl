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
%% Alongside the io_server this module also installs a minimal `user_drv`
%% responder (`start_user_drv/0`): a process registered as `user_drv` that
%% answers `shell:start_interactive/1`'s raw-mode probe with OTP's exact value
%% (`{error, enotsup}` for `{noshell, raw}` on a non-tty, `ok` for cooked)
%% instead of the `noproc` crash a missing `user_drv` would cause. It does NOT
%% implement the full tty / line-editor shell stack -- see `start_user_drv/0`.
%%
%% Boot wiring: started by DREAM's daemon boot (`daemon_cmd.rs::
%% register_kernel_io_processes`) for the `-noinput`/`-noshell` compat modes,
%% which spawns `dreamvm_user_io:start_standard_error/0` and (when no `user` is
%% already registered) `dreamvm_user_io:start/0`. `ensure_kernel_io/0`
%% additionally installs the `user_drv` responder when no `user_drv` is yet
%% registered.
-module(dreamvm_user_io).

-export([start/0, start_link/0,
         start_standard_error/0, start_standard_error_link/0,
         ensure_kernel_io/0, ensure_kernel_io_no_user/0,
         start_user_process/1,
         start_user_drv/0,
         start_init_sink/0,
         loop/2, user_drv_loop/1, init_sink_loop/0]).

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
%% headless io_server's default encoding in lockstep with the Rust BIF-intercept
%% fast path. An unset key (older boot path / a test harness that did not seed
%% it) falls back to `latin1` -- the OTP value for the POSIX / no-locale case.
default_opts() ->
    Enc = persistent_term:get({?MODULE, encoding}, latin1),
    lists:keystore(encoding, 1, ?DEFAULT_OPTS, {encoding, Enc}).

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
    case whereis(user_drv) of
        undefined -> _ = start_user_drv(), ok;
        _DrvPid -> ok
    end,
    case whereis(init) of
        undefined -> _ = start_init_sink(), ok;
        _InitPid -> ok
    end,
    ok.

%% --- boot entry: honour OTP's `-user <Mod>` -------------------------------
%%
%% Like `ensure_kernel_io/0`, but does NOT register a `user` process: it brings
%% up `standard_error`, `user_drv` and `init` only, leaving the `user` slot
%% free for a caller-supplied user-process module (OTP's `-user <Mod>` boot
%% flag, e.g. `-user peer`). DREAM's daemon boot starts that module's `start/0`
%% separately, AFTER the early kernel-io bring-up -- the custom user process
%% (peer's stdio control io_server) opens a `{fd, 0, 1}` port and its handshake
%% write must run in the post-boot scheduler-drive context where port output is
%% flushed to fd1, not inside the early kernel-io boot script. See
%% `daemon_cmd.rs::start_custom_user_process`.
%%
%% OTP authority: `lib/kernel/src/user_sup.erl` check_flags/3 (line 124:
%% `{user, [User]} -> {list_to_atom(User), start, []}`) and start_user/3.
%% peer.erl's `start/0` is named `start` for exactly this reason
%% (lib/stdlib/src/peer.erl:109).
-spec ensure_kernel_io_no_user() -> ok.
ensure_kernel_io_no_user() ->
    case whereis(standard_error) of
        undefined -> _ = start_standard_error(), ok;
        _SerrPid -> ok
    end,
    case whereis(user_drv) of
        undefined -> _ = start_user_drv(), ok;
        _DrvPid -> ok
    end,
    case whereis(init) of
        undefined -> _ = start_init_sink(), ok;
        _InitPid -> ok
    end,
    ok.

%% Boot-driver entry for a custom `-user <Mod>` user process: apply
%% `Mod:start()` (OTP's `user_sup:start_user/3` -> `apply(Mod, start, [])`,
%% lib/kernel/src/user_sup.erl:105) then wait (bounded) for the spawned user
%% process to register `user` before the daemon boot continues.
%%
%% Why the settle loop: `Mod:start()` (e.g. `peer:start/0`) spawns a *separate*
%% io_server process that registers `user` asynchronously, so the apply returning
%% does not by itself mean `whereis(user)` is set. Parking this driver on short
%% timer ticks lets the BootExecutor keep driving the scheduler (running the
%% io_server through `register(user, ...)` and its `{started, node()}` handshake
%% write) before boot proceeds to steps that expect `user`. Mirrors `user_sup`'s
%% `wait_for_user_p/1` poll (lib/kernel/src/user_sup.erl:112-119). The handshake
%% itself is flushed to fd1 by the port write (`Port::write` flushes the
%% `{fd, 0, 1}` stdout handle), not by this loop.
-spec start_user_process(module()) -> ok.
start_user_process(Mod) ->
    _ = apply(Mod, start, []),
    settle_user_process(80).

%% Poll `whereis(user)` until the custom user process has registered the name,
%% then run ONE more drive tick so the just-registered io_server (whose
%% `register(user, ...)` is immediately followed by its `{started, node()}`
%% handshake port write) gets a slot to issue that write while this boot driver
%% is still alive driving the scheduler. Bounded at 80 * 25ms = 2s (boot then
%% continues regardless -- the origin's `peer:start/1` `wait_boot` is the real
%% deadline). Each 25ms tick is a drive cycle that lets the io_server progress.
settle_user_process(0) ->
    ok;
settle_user_process(N) ->
    Registered = is_pid(whereis(user)),
    receive after 25 -> ok end,
    case Registered of
        true -> ok;
        false -> settle_user_process(N - 1)
    end.

%% --- `user` (stdout) -------------------------------------------------------

-spec start() -> pid().
start() ->
    Pid = spawn(?MODULE, loop, [default_opts(), dreamvm_host_stdout]),
    register(user, Pid),
    Pid.

-spec start_link() -> {ok, pid()}.
start_link() ->
    Pid = spawn_link(?MODULE, loop, [default_opts(), dreamvm_host_stdout]),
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
    Pid = spawn(?MODULE, loop, [default_opts(), dreamvm_host_stderr]),
    register(standard_error, Pid),
    Pid.

-spec start_standard_error_link() -> {ok, pid()}.
start_standard_error_link() ->
    Pid = spawn_link(?MODULE, loop, [default_opts(), dreamvm_host_stderr]),
    register(standard_error, Pid),
    {ok, Pid}.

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
%% DREAM is headless and installs `dreamvm_user_io` as `user` instead of the
%% full `user_drv`/`group`/`prim_tty` tty stack, so `whereis(user_drv)` is
%% `undefined` and `gen_statem:call(user_drv, ...)` exits `noproc`. That
%% crashes every caller of `shell:start_interactive/1` -- notably
%% `etop:start/1`, which does `shell:start_interactive({noshell, raw})` and
%% expects `{error, _}` (not a crash) to fall back to its non-raw text report
%% (lib/observer/src/etop.erl:237).
%%
%% This responder is the tractable, BEAM-faithful subset: a process registered
%% as `user_drv` that speaks the `gen:call/3` wire protocol for the
%% `{start_shell, Args}` request and replies with OTP's exact value for the
%% headless case, computed with the same `prim_tty:isatty/1` primitive OTP's
%% own `server` clause uses. It does NOT bring up a tty / line editor / job
%% control -- that full `user_drv` gen_statem + `prim_tty` interactive stack is
%% a separate, deep effort. Here we only answer the raw-mode probe so the
%% common `{noshell, raw|cooked}` callers (etop and friends) stop crashing.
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
    register(user_drv, Pid),
    Pid.

%% --- `init` (message sink) -------------------------------------------------
%%
%% OTP's `init` process (PID `<0.0.0>`) is the very first process. It is
%% started by the runtime, registered under the `init` atom, and handles
%% requests via `init ! {self(), Req}` / `receive {init, Rep}` (see
%% `erts/preloaded/src/init.erl`). DREAM has no real `init` process: the
%% Rust scheduler drives boot directly and all `init:*` function calls are
%% intercepted at the dispatch level (`dispatch_init` in dreamvm-interp).
%%
%% The gap surfaces as `badarg` in `erlang:send/2` whenever Erlang code sends
%% to the `init` atom directly -- the most common case being `rebar3 shell`'s
%% boot hack at `rebar_prv_shell.erl:151`:
%%
%%   init ! {'EXIT', self(), normal}
%%
%% (A fire-and-forget signal intended to unblock `init:get_status/0` from
%% returning `{starting, started}`; DREAM already returns `{started, started}`
%% unconditionally from its `init:get_status/0` intercept, so the message is
%% informationally redundant -- but the send must not crash.)
%%
%% This stub registers a minimal message-sink process under `init` so that
%% `init ! Msg` succeeds (returns `Msg`) without crashing. It discards every
%% message without replying. Send-then-receive callers (e.g. a stray
%% `init ! {self(), get_argument}` followed by `receive {init, _}`) will hang
%% -- but those paths are intercepted at the dispatch level before they reach
%% the process-message layer, so the sink does not introduce a new hang risk.
%%
%% OTP authority: `erts/preloaded/src/init.erl` (PID assignment, registration,
%% message shapes). OTP 29.0.1.
-spec start_init_sink() -> pid().
start_init_sink() ->
    Pid = spawn(?MODULE, init_sink_loop, []),
    register(init, Pid),
    Pid.

%% Discard every message; never exit. The `init` name stays live so that
%% fire-and-forget sends (`init ! Msg`) succeed. A `{'EXIT', _, _}` from a
%% linked process must also be silently discarded (no `trap_exit`, so the
%% default BEAM behaviour is to ignore normal exits and die on abnormal ones;
%% we never link from this process so no EXIT will arrive).
-spec init_sink_loop() -> no_return().
init_sink_loop() ->
    receive
        _Any -> ok
    end,
    init_sink_loop().

%% `ShellStarted` mirrors OTP's `#state.shell_started` field: `false` while no
%% real shell has been started (the headless steady state -- repeated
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
        %% Any other gen_statem:call is not modelled by the headless responder;
        %% answer the BEAM-shaped "unsupported here" rather than letting the
        %% caller block forever on a reply that never comes.
        {'$gen_call', {From, Tag}, _Other} ->
            From ! {Tag, {error, enotsup}},
            user_drv_loop(ShellStarted);
        _Ignore ->
            user_drv_loop(ShellStarted)
    end.

%% Compute OTP's `{start_shell, Args}` reply for DREAM's headless context.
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
            %% Subsequent calls hit the `shell_started /= false` guard (line 465)
            %% and reply `{error, already_started}`.
            %%
            %% OTP authority: lib/kernel/src/user_drv.erl lines 387-464 (OTP 29.0.1).
            %%
            %% Mirror that contract: reply `ok`, flip `ShellStarted` to `true` so
            %% the next call returns `already_started`.
            {ok, true};
        _Other ->
            %% A named or `{remote, Node}` shell was requested. The headless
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
%% put_chars routes to.
-spec loop([{atom(), term()}], dreamvm_host_stdout | dreamvm_host_stderr) -> no_return().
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
%% DREAM is headless: there is no real TTY driver. `Device` is one of the
%% DREAM-private sentinels `dreamvm_host_stdout` / `dreamvm_host_stderr`, which
%% `classify_device` (io_format.rs) maps straight to `std::io::stdout` /
%% `std::io::stderr`.
%%
%% No self-loop: `io:put_chars/2` on a *named device* (`standard_io`,
%% `standard_error`, `user`) now resolves through the io_protocol -- `standard_io`
%% aliases `group_leader()` and the others resolve via `whereis/1` -- so writing
%% this server's host output via those names would route the request back into
%% an io_server (this one, or its GL) and dead-lock. The private sentinels are
%% NOT registered names and are NOT the `standard_io` alias, so they bypass the
%% resolution and reach the raw host fd directly. The `Bytes` have already been
%% down-coded to the device encoding by `encode_for_device`, so the raw write is
%% byte-correct.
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
    %% Unicode device (a valid installed UTF-8 locale): the payload is unicode
    %% codepoints (a charlist / deep iolist of code points, or an already-UTF-8
    %% binary), exactly as for the latin1 branch. UTF-8-encode it to bytes so the
    %% raw host-fd write in `write_chars/3` emits real UTF-8 (e.g. `[16#E9]` ->
    %% `<<16#C3,16#A9>>`), matching C BEAM's unicode standard_io. Passing the raw
    %% codepoint list through would make `io:put_chars` badarg on any code point
    %% > 255 (the `catch` then silently drops the write). On malformed input
    %% `characters_to_binary` returns an error tuple; fall back to the latin1
    %% down-code so output is never lost.
    case unicode:characters_to_binary(Chars, unicode, utf8) of
        Bin when is_binary(Bin) -> Bin;
        _ -> downcode_latin1(Chars, <<>>)
    end.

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
