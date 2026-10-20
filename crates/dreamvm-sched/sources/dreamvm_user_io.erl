%% I/O server used by DREAM's non-interactive launch modes.
%%
%% Interactive `dreamvm erl` and `dreamvm iex` use OTP's `user_drv` + `group`
%% stack over DREAM's native `prim_tty` implementation. `-noshell`, `-noinput`,
%% and other no-TTY modes instead register this server as `user` and
%% `standard_error`. Compat tools can then use the ordinary io_server protocol
%% without requiring a controlling terminal.
%%
%% The supported requests are:
%%
%%   - Output: `{io_request, From, ReplyAs, {put_chars, Encoding, Chars}}`
%%             Write Chars to stdout; reply `{io_reply, ReplyAs, ok}`, or
%%             `{io_reply, ReplyAs, {error, Reason}}` when Chars is not
%%             character data (see `put_chars_reply/4`).
%%   - Output: `{io_request, From, ReplyAs, {requests, Reqs}}`
%%             Walk Reqs in order, applying each, reply ok when done.
%%   - Opts:   `{io_request, From, ReplyAs, {setopts, Opts}}`
%%             Store opts per OTP's proplist shape; reply ok.
%%   - Opts:   `{io_request, From, ReplyAs, getopts}`
%%             Return the stored opts or OTP defaults.
%%   - Input:  `{io_request, From, ReplyAs, {get_line | get_chars | get_until, ...}}`
%%             Read from the VM process's standard-input pipe and preserve
%%             unread bytes for the next request. Reply `eof` only after the
%%             host pipe actually closes.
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
         ensure_kernel_io/0, ensure_kernel_io_no_user/0,
         start_user_process/1,
         start_iex_shell/0,
         start_user_drv/0,
         ensure_init_relay/0,
         start_init_sink/0,
         ensure_preloaded_processes/0,
         start_erl_prim_loader_sink/0, erl_prim_loader_loop/0,
         start_erts_code_purger_sink/0, erts_code_purger_loop/0,
         start_inet_gethost_native_sink/0, inet_gethost_native_loop/0,
         start_inet_gethost_native_sup_sink/0, inet_gethost_native_sup_loop/0,
         standard_error_sup_loop/0, standard_error_writer_loop/0,
         loop/2, user_drv_loop/1, init_sink_loop/0, request_stop/2, request_reboot/0,
         host_write/2, project_init_argument/1, project_init_arguments/0,
         project_plain_init_arguments/0]).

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
    ensure_standard_error_tree(),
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
            register(standard_error_sup, Sup),
            ok;
        _ -> ok
    end,
    case whereis(standard_error_writer) of
        undefined ->
            Writer = spawn(?MODULE, standard_error_writer_loop, []),
            register(standard_error_writer, Writer),
            ok;
        _ -> ok
    end,
    ok.

-spec standard_error_sup_loop() -> no_return().
standard_error_sup_loop() ->
    receive _ -> standard_error_sup_loop() end.

-spec standard_error_writer_loop() -> no_return().
standard_error_writer_loop() ->
    receive _ -> standard_error_writer_loop() end.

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

%% Start IEx after DREAM's native distribution loop is available.
%%
%% Elixir's `elixir:start/0` normally calls `user_drv:start/1` with the result
%% of `iex:shell/0`. During a DREAM distributed boot the real `user_drv` is
%% already alive in temporary no-shell mode, so use its supported live handoff
%% instead. Calling `iex:shell/0` here preserves Elixir's local CLI processing
%% and its remote `sync_remote/2` handshake; constructing a simpler remote MFA
%% would incorrectly run options such as `-e` on the target node.
-spec start_iex_shell() -> ok | {error, term()}.
start_iex_shell() ->
    user_drv:start_shell(#{initial_shell => iex:shell()}).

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
%% NIF stack: the loop's `write_chars` calls the private `host_write/2` BIF
%% after encoding, which writes to host stderr without an io_server round-trip.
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
    register(user_drv, Pid),
    Pid.

%% --- `init` (message sink) -------------------------------------------------
%%
%% OTP's registered init process owns argument queries, startup status and
%% shutdown requests. DREAM's Rust boot driver uses this BEAM relay for that
%% mailbox boundary. The loaded public init wrappers send their original
%% requests here; private projections read the canonical launch arguments only
%% from this original boot process, including after name removal. Suspension
%% therefore delays queries normally.
%%
%% Application masters also relay io_requests through init as their group
%% leader. Forward those requests to the current user device, as init.erl does,
%% rather than leaving the original caller waiting for an io_reply.
%%
%% OTP authority: `erts/preloaded/src/init.erl` (PID assignment, registration,
%% message shapes, and the io_request relay). OTP 29.0.5.

%% Bring the `init` relay up if it is not already registered.
%%
%% Called before the `.boot` script and before `run_start_apps`, because
%% `application_master:init/3` resolves `group_leader() == whereis(init)` ONCE,
%% at its own start, and relays every later io_request to whatever that
%% resolution recorded (`lib/kernel/src/application_master.erl`). A master that
%% starts while `init` is unregistered records a raw pid instead of the atom,
%% and never re-reads `whereis(user)` again.
%%
%% `ensure_kernel_io/0` and `ensure_kernel_io_no_user/0` guard the same name the
%% same way; this entry point exists because those run after the boot script and
%% additionally claim `user`, `standard_error`, and `user_drv`, which OTP's boot
%% script owns.
-spec ensure_init_relay() -> ok.
ensure_init_relay() ->
    case whereis(init) of
        undefined -> _ = start_init_sink(), ok;
        _InitPid -> ok
    end,
    ensure_preloaded_processes().

-spec ensure_preloaded_processes() -> ok.
ensure_preloaded_processes() ->
    case whereis(erl_prim_loader) of
        undefined -> _ = start_erl_prim_loader_sink(), ok;
        _ -> ok
    end,
    case whereis(erts_code_purger) of
        undefined -> _ = start_erts_code_purger_sink(), ok;
        _ -> ok
    end,
    case whereis(inet_gethost_native) of
        undefined -> _ = start_inet_gethost_native_sink(), ok;
        _ -> ok
    end,
    case whereis(inet_gethost_native_sup) of
        undefined -> _ = start_inet_gethost_native_sup_sink(), ok;
        _ -> ok
    end,
    ok.

-spec start_erl_prim_loader_sink() -> pid().
start_erl_prim_loader_sink() ->
    Pid = spawn(?MODULE, erl_prim_loader_loop, []),
    register(erl_prim_loader, Pid),
    Pid.

-spec erl_prim_loader_loop() -> no_return().
erl_prim_loader_loop() ->
    receive
        {From, {set_path, Paths}} when is_pid(From) ->
            Res = try erl_prim_loader:set_path(Paths) catch _:_ -> ok end,
            From ! {self(), Res},
            erl_prim_loader_loop();
        {From, get_path} when is_pid(From) ->
            Res = try erl_prim_loader:get_path() catch _:_ -> {ok, []} end,
            From ! {self(), Res},
            erl_prim_loader_loop();
        {From, {get_path, _}} when is_pid(From) ->
            Res = try erl_prim_loader:get_path() catch _:_ -> {ok, []} end,
            From ! {self(), Res},
            erl_prim_loader_loop();
        {From, {get_file, F}} when is_pid(From) ->
            Res = try erl_prim_loader:get_file(F) catch _:_ -> error end,
            From ! {self(), Res},
            erl_prim_loader_loop();
        {From, {read_file, F}} when is_pid(From) ->
            Res = try prim_file:read_file(F) catch _:_ -> {error, enoent} end,
            From ! {self(), Res},
            erl_prim_loader_loop();
        {From, {list_dir, D}} when is_pid(From) ->
            Res = try erl_prim_loader:list_dir(D) catch _:_ -> error end,
            From ! {self(), Res},
            erl_prim_loader_loop();
        {From, {read_file_info, F}} when is_pid(From) ->
            Res = try prim_file:read_file_info(F) catch _:_ -> error end,
            From ! {self(), Res},
            erl_prim_loader_loop();
        {From, {read_link_info, F}} when is_pid(From) ->
            Res = try prim_file:read_link_info(F) catch _:_ -> error end,
            From ! {self(), Res},
            erl_prim_loader_loop();
        {From, {read_file_info, F, true}} when is_pid(From) ->
            Res = try prim_file:read_file_info(F) catch _:_ -> error end,
            From ! {self(), Res},
            erl_prim_loader_loop();
        {From, {read_file_info, F, false}} when is_pid(From) ->
            Res = try prim_file:read_link_info(F) catch _:_ -> error end,
            From ! {self(), Res},
            erl_prim_loader_loop();
        {From, {get_cwd, []}} when is_pid(From) ->
            Res = try file:get_cwd() catch _:_ -> {error, einval} end,
            From ! {self(), Res},
            erl_prim_loader_loop();
        {From, {get_cwd, [D]}} when is_pid(From) ->
            Res = try file:get_cwd(D) catch _:_ -> {error, einval} end,
            From ! {self(), Res},
            erl_prim_loader_loop();
        {From, purge_archive_cache} when is_pid(From) ->
            From ! {self(), ok},
            erl_prim_loader_loop();
        {From, release_archives} when is_pid(From) ->
            From ! {self(), ok},
            erl_prim_loader_loop();
        _ ->
            erl_prim_loader_loop()
    end.

-spec start_erts_code_purger_sink() -> pid().
start_erts_code_purger_sink() ->
    Pid = spawn(?MODULE, erts_code_purger_loop, []),
    register(erts_code_purger, Pid),
    Pid.

-spec erts_code_purger_loop() -> no_return().
erts_code_purger_loop() ->
    receive
        {purge, Mod, From, Ref} when is_pid(From) ->
            Res = erts_code_purger:purge(Mod),
            From ! {reply, purge, Res, Ref},
            erts_code_purger_loop();
        {soft_purge, Mod, From, Ref} when is_pid(From) ->
            Res = erts_code_purger:soft_purge(Mod),
            From ! {reply, soft_purge, Res, Ref},
            erts_code_purger_loop();
        {finish_after_on_load, {Mod, Keep}, From, Ref} when is_pid(From) ->
            _ = try erlang:finish_after_on_load(Mod, Keep) catch _:_ -> ok end,
            From ! {reply, finish_after_on_load, ok, Ref},
            erts_code_purger_loop();
        {change_code, From, Ref} when is_pid(From) ->
            From ! {change_code, erts_code_purger, ok, Ref},
            erts_code_purger_loop();
        _ ->
            erts_code_purger_loop()
    end.

-spec start_inet_gethost_native_sink() -> pid().
start_inet_gethost_native_sink() ->
    Pid = spawn(?MODULE, inet_gethost_native_loop, []),
    register(inet_gethost_native, Pid),
    Pid.

-spec inet_gethost_native_loop() -> no_return().
inet_gethost_native_loop() ->
    receive _ -> inet_gethost_native_loop() end.

-spec start_inet_gethost_native_sup_sink() -> pid().
start_inet_gethost_native_sup_sink() ->
    Pid = spawn(?MODULE, inet_gethost_native_sup_loop, []),
    register(inet_gethost_native_sup, Pid),
    Pid.

-spec inet_gethost_native_sup_loop() -> no_return().
inet_gethost_native_sup_loop() ->
    receive _ -> inet_gethost_native_sup_loop() end.

-spec start_init_sink() -> pid().
start_init_sink() ->
    Pid = spawn(?MODULE, init_sink_loop, []),
    register(init, Pid),
    Pid.

%% Relay io_requests to `user` and deliver admitted startup notifications.
%% Ordinary sends validate each startup target in this init owner, including
%% normal terminal errors for invalid destinations. Serve argument queries
%% from the canonical launch input and discard unrelated messages. OTP's init
%% answers every query, so a sink that cannot project (it is not the admitted
%% boot init identity) exits the caller instead of leaving it waiting forever.
%% A `{'EXIT', _, _}` from a linked process is discarded with the rest (no
%% `trap_exit`, and we never link from this process, so none will arrive).
-spec init_sink_loop() -> no_return().
init_sink_loop() ->
    init_sink_loop(undefined).

init_sink_loop(Heart) ->
    init_sink_loop(Heart, {starting, starting}, undefined, []).

init_sink_loop(Heart, {Internal, Provided} = Status, Boot, Subscribed) ->
    receive
        {From, {get_argument, Flag}} when is_pid(From) ->
            try From ! {init, ?MODULE:project_init_argument(Flag)}
            catch _:_ -> exit(From, {init_identity_not_admitted, get_argument}) end,
            init_sink_loop(Heart, Status, Boot, Subscribed);
        {From, get_arguments} when is_pid(From) ->
            try From ! {init, ?MODULE:project_init_arguments()}
            catch _:_ -> exit(From, {init_identity_not_admitted, get_arguments}) end,
            init_sink_loop(Heart, Status, Boot, Subscribed);
        {From, get_plain_arguments} when is_pid(From) ->
            try From ! {init, ?MODULE:project_plain_init_arguments()}
            catch _:_ -> exit(From, {init_identity_not_admitted, get_plain_arguments}) end,
            init_sink_loop(Heart, Status, Boot, Subscribed);
        {From, {notify_when_started, Target}} when is_pid(From) ->
            case Internal =:= started orelse Provided =:= started of
                true ->
                    From ! {init, started},
                    init_sink_loop(Heart, Status, Boot, Subscribed);
                false ->
                    From ! {init, ok},
                    init_sink_loop(Heart, Status, Boot, [Target | Subscribed])
            end;
        {From, get_status} when is_pid(From) ->
            From ! {init, Status},
            init_sink_loop(Heart, Status, Boot, Subscribed);
        {dreamvm_boot_status, Driver, Ref, begin_boot}
          when is_pid(Driver), is_reference(Ref), Boot =:= undefined ->
            Monitor = monitor(process, Driver),
            Driver ! {dreamvm_boot_status, Ref, ok},
            init_sink_loop(Heart, Status, {Driver, Monitor}, Subscribed);
        {dreamvm_boot_status, Driver, Ref, begin_boot_deferred}
          when is_pid(Driver), is_reference(Ref), Boot =:= undefined ->
            %% The system boot script is not the whole of startup: `-eval`,
            %% `-s`, `-run` and an escript run in the boot process before init
            %% reports `started`. This boot's exit leaves the status alone.
            Monitor = monitor(process, Driver),
            Driver ! {dreamvm_boot_status, Ref, ok},
            init_sink_loop(Heart, Status, {Driver, Monitor, deferred}, Subscribed);
        {dreamvm_boot_status, Driver, Ref, {progress, Info}}
          when is_pid(Driver), is_reference(Ref),
               is_tuple(Boot), element(1, Boot) =:= Driver ->
            Driver ! {dreamvm_boot_status, Ref, ok},
            case Info of
                started ->
                    notify_started_targets(Subscribed),
                    init_sink_loop(Heart, {Internal, Info}, Boot, []);
                _ ->
                    init_sink_loop(Heart, {Internal, Info}, Boot, Subscribed)
            end;
        {dreamvm_boot_status, Driver, Ref, _Update}
          when is_pid(Driver), is_reference(Ref) ->
            Driver ! {dreamvm_boot_status, Ref, {error, stale_boot}},
            init_sink_loop(Heart, Status, Boot, Subscribed);
        {'DOWN', Monitor, process, Driver, normal}
          when Boot =:= {Driver, Monitor} ->
            notify_started_targets(Subscribed),
            init_sink_loop(Heart, {started, Provided}, undefined, []);
        {'DOWN', Monitor, process, Driver, _Reason}
          when Boot =:= {Driver, Monitor, deferred} ->
            init_sink_loop(Heart, Status, undefined, Subscribed);
        {'DOWN', Monitor, process, Driver, _Reason}
          when Boot =:= {Driver, Monitor} ->
            init_sink_loop(Heart, Status, undefined, Subscribed);
        {io_request, _From, _ReplyAs, _Req} = IoReq ->
            %% Resolve the current user for each request. The original init
            %% owner can outlive user startup and replacement.
            case whereis(user) of
                undefined -> ok;
                User -> User ! IoReq
            end,
            init_sink_loop(Heart, Status, Boot, Subscribed);
        {dreamvm_init_started, Targets} ->
            notify_started_targets(Targets),
            init_sink_loop(Heart, Status, Boot, Subscribed);
        {dreamvm_kernel_heart, Driver, Pid} when is_pid(Driver), is_pid(Pid) ->
            Driver ! {dreamvm_kernel_heart_recorded, self()},
            init_sink_loop(Pid, Status, Boot, Subscribed);
        {stop, reboot} ->
            reboot_sink(Provided, Boot, Subscribed);
        {stop, stop} ->
            stop_sink(0, Heart, Provided, Boot, Subscribed);
        {stop, {stop, ExitStatus}} ->
            stop_sink(ExitStatus, Heart, Provided, Boot, Subscribed);
        _Any ->
            init_sink_loop(Heart, Status, Boot, Subscribed)
    end.

%% Only the actual registered init PID may project its canonical VM inputs.
%% Ordinary public queries reach this owner through the loaded init wrapper.
project_init_argument(_Flag) -> erlang:nif_error(undef).
project_init_arguments() -> erlang:nif_error(undef).
project_plain_init_arguments() -> erlang:nif_error(undef).

%% The selected receiver publishes one retained action. The runtime owns
%% application cleanup, then heart notification and the final halt transition.
request_stop(_Status, _Heart) ->
    erlang:nif_error(undef).

stop_sink(Status, Heart, Provided, Boot, Subscribed) ->
    ok = ?MODULE:request_stop(Status, Heart),
    shutdown_sink_loop(Provided, Boot, Subscribed).

%% OTP do_stop(reboot, _) skips stop_heart, leaving the watchdog to restart.
request_reboot() ->
    erlang:nif_error(undef).

reboot_sink(Provided, Boot, Subscribed) ->
    ok = ?MODULE:request_reboot(),
    shutdown_sink_loop(Provided, Boot, Subscribed).

%% Keep original I/O and status requests live during accepted shutdown. The
%% last arbitrary provided progress remains rooted in this same init process.
shutdown_sink_loop(Provided, Boot, Subscribed) ->
    receive
        {From, {get_argument, Flag}} when is_pid(From) ->
            try From ! {init, ?MODULE:project_init_argument(Flag)}
            catch _:_ -> exit(From, {init_identity_not_admitted, get_argument}) end,
            shutdown_sink_loop(Provided, Boot, Subscribed);
        {From, get_arguments} when is_pid(From) ->
            try From ! {init, ?MODULE:project_init_arguments()}
            catch _:_ -> exit(From, {init_identity_not_admitted, get_arguments}) end,
            shutdown_sink_loop(Provided, Boot, Subscribed);
        {From, get_plain_arguments} when is_pid(From) ->
            try From ! {init, ?MODULE:project_plain_init_arguments()}
            catch _:_ -> exit(From, {init_identity_not_admitted, get_plain_arguments}) end,
            shutdown_sink_loop(Provided, Boot, Subscribed);
        {From, {notify_when_started, Target}} when is_pid(From) ->
            case Provided =:= started of
                true ->
                    From ! {init, started},
                    shutdown_sink_loop(Provided, Boot, Subscribed);
                false ->
                    From ! {init, ok},
                    shutdown_sink_loop(Provided, Boot, [Target | Subscribed])
            end;
        {From, get_status} when is_pid(From) ->
            From ! {init, {stopping, Provided}},
            shutdown_sink_loop(Provided, Boot, Subscribed);
        {'DOWN', Monitor, process, Driver, _Reason}
          when Boot =:= {Driver, Monitor}; Boot =:= {Driver, Monitor, deferred} ->
            shutdown_sink_loop(Provided, undefined, Subscribed);
        {dreamvm_boot_status, Driver, Ref, _Update}
          when is_pid(Driver), is_reference(Ref) ->
            Driver ! {dreamvm_boot_status, Ref, {error, stopping}},
            shutdown_sink_loop(Provided, Boot, Subscribed);
        {io_request, _From, _ReplyAs, _Req} = IoReq ->
            case whereis(user) of
                undefined -> ok;
                User -> User ! IoReq
            end,
            shutdown_sink_loop(Provided, Boot, Subscribed);
        _Any ->
            shutdown_sink_loop(Provided, Boot, Subscribed)
    end.

%% The scheduler supplies subscription order reversed, as OTP init does.
%% Keep ordinary send validation, name lookup and tracing in this init owner.
notify_started_targets([]) -> ok;
notify_started_targets([Target | Targets]) ->
    Target ! {init, started},
    notify_started_targets(Targets).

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
        %% Any other gen_statem:call is not modelled by this responder;
        %% answer the BEAM-shaped "unsupported here" rather than letting the
        %% caller block forever on a reply that never comes.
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
            %% OTP authority: lib/kernel/src/user_drv.erl lines 387-464 (OTP 29.0.1).
            %%
            %% Mirror that contract: reply `ok`, flip `ShellStarted` to `true` so
            %% the next call returns `already_started`.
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
    loop(Opts, Device, Input, <<>>, Eof, []).

loop(Opts, Device, Input, Buffer, Eof, Pending) ->
    receive
        %% -- output requests --------------------------------------------------

        {io_request, From, ReplyAs, {put_chars, Encoding, Chars}} ->
            reply(From, ReplyAs,
                  put_chars_reply(Device, Chars, effective_encoding(Opts),
                                  Encoding)),
            loop(Opts, Device, Input, Buffer, Eof, Pending);

        {io_request, From, ReplyAs, {put_chars, _Encoding, Mod, Fun, Args}} ->
            try apply(Mod, Fun, Args) of
                Chars when is_list(Chars); is_binary(Chars) ->
                    case write_formatted_chars(Device, Chars, effective_encoding(Opts)) of
                        ok -> reply(From, ReplyAs, ok);
                        error -> reply(From, ReplyAs, {error, Fun})
                    end;
                _ ->
                    reply(From, ReplyAs, {error, Fun})
            catch
                _:_ ->
                    reply(From, ReplyAs, {error, Fun})
            end,
            loop(Opts, Device, Input, Buffer, Eof, Pending);

        %% BC with pre-R13: {put_chars, Chars} (latin1 implied)
        {io_request, From, ReplyAs, {put_chars, Chars}} ->
            reply(From, ReplyAs,
                  put_chars_reply(Device, Chars, effective_encoding(Opts),
                                  latin1)),
            loop(Opts, Device, Input, Buffer, Eof, Pending);

        %% Batch requests
        {io_request, From, ReplyAs, {requests, Reqs}} ->
            NewOpts = handle_requests(Reqs, From, ReplyAs, Opts, Device),
            loop(NewOpts, Device, Input, Buffer, Eof, Pending);

        %% -- option requests --------------------------------------------------

        {io_request, From, ReplyAs, {setopts, NewOpts}} ->
            Merged = merge_opts(NewOpts, Opts),
            reply(From, ReplyAs, ok),
            loop(Merged, Device, Input, Buffer, Eof, Pending);

        {io_request, From, ReplyAs, getopts} ->
            reply(From, ReplyAs, Opts),
            loop(Opts, Device, Input, Buffer, Eof, Pending);

        %% -- geometry / terminal state ----------------------------------------

        {io_request, From, ReplyAs, {get_geometry, _What}} ->
            %% This server has no terminal dimensions.
            reply(From, ReplyAs, {error, enotsup}),
            loop(Opts, Device, Input, Buffer, Eof, Pending);

        %% -- input requests ---------------------------------------------------
        %%
        %% `io_lib` owns the same collection continuations OTP's `group` server
        %% uses. A request remains queued until its collector returns `{stop,
        %% Result, Rest}`; `Rest` becomes the next request's input buffer.

        {io_request, From, ReplyAs, {get_line, Encoding, Prompt}} ->
            write_chars(Device, Prompt, effective_encoding(Opts)),
            {ReadyInput, ReadyEof} = ensure_input(Device, Input, Eof),
            Request = {From, ReplyAs, get_line, Encoding, start,
                       proplists:get_value(binary, Opts, false)},
            {NewBuffer, NewPending} =
                drive_input(Buffer, ReadyEof, Pending ++ [Request]),
            loop(Opts, Device, ReadyInput, NewBuffer, ReadyEof, NewPending);

        {io_request, From, ReplyAs, {get_chars, Encoding, Prompt, N}} ->
            write_chars(Device, Prompt, effective_encoding(Opts)),
            {ReadyInput, ReadyEof} = ensure_input(Device, Input, Eof),
            Request = {From, ReplyAs, {get_chars, N}, Encoding, start,
                       proplists:get_value(binary, Opts, false)},
            {NewBuffer, NewPending} =
                drive_input(Buffer, ReadyEof, Pending ++ [Request]),
            loop(Opts, Device, ReadyInput, NewBuffer, ReadyEof, NewPending);

        {io_request, From, ReplyAs, {get_until, Encoding, Prompt, M, F, As}} ->
            write_chars(Device, Prompt, effective_encoding(Opts)),
            {ReadyInput, ReadyEof} = ensure_input(Device, Input, Eof),
            Request = {From, ReplyAs, {get_until, M, F, As}, Encoding, start,
                       proplists:get_value(binary, Opts, false)},
            {NewBuffer, NewPending} =
                drive_input(Buffer, ReadyEof, Pending ++ [Request]),
            loop(Opts, Device, ReadyInput, NewBuffer, ReadyEof, NewPending);

        {io_request, From, ReplyAs, {get_password, _Encoding}} ->
            %% OTP's noshell group cannot disable echo for a password read.
            reply(From, ReplyAs, {error, enotsup}),
            loop(Opts, Device, Input, Buffer, Eof, Pending);

        %% -- host stdin port --------------------------------------------------

        {Input, {data, Bytes}} when is_port(Input), is_binary(Bytes) ->
            Appended = append_input(Buffer, Bytes),
            {NewBuffer, NewPending} = drive_input(Appended, Eof, Pending),
            loop(Opts, Device, Input, NewBuffer, Eof, NewPending);

        {Input, eof} when is_port(Input) ->
            {NewBuffer, NewPending} = drive_input(Buffer, true, Pending),
            loop(Opts, Device, Input, NewBuffer, true, NewPending);

        %% -- unknown request --------------------------------------------------

        {io_request, From, ReplyAs, _Unknown} ->
            reply(From, ReplyAs, {error, request}),
            loop(Opts, Device, Input, Buffer, Eof, Pending);

        %% -- EXIT from a linked process ---------------------------------------

        {'EXIT', _Pid, normal} ->
            loop(Opts, Device, Input, Buffer, Eof, Pending);
        {'EXIT', _Pid, _Reason} ->
            %% On abnormal linked-process exit, stay up. `user` outlives
            %% individual shell processes. OTP's user_drv restarts the group;
            %% our stub just keeps running.
            loop(Opts, Device, Input, Buffer, Eof, Pending);

        %% -- anything else: discard ------------------------------------------

        _Other ->
            loop(Opts, Device, Input, Buffer, Eof, Pending)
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

append_input(<<>>, Bytes) ->
    Bytes;
append_input(Buffer, Bytes) when is_binary(Buffer) ->
    <<Buffer/binary, Bytes/binary>>;
append_input(Buffer, Bytes) when is_list(Buffer) ->
    Buffer ++ unicode:characters_to_list(Bytes, utf8);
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
    case input_chunk(Buffer, Eof, BinaryMode) of
        wait ->
            {Buffer, [Request | Rest]};
        {Data, Empty} ->
            case collect_input(Kind, Cont, Data, Encoding) of
                {stop, Result, Remaining} ->
                    reply(From, ReplyAs, Result),
                    drive_input(normalize_rest(Remaining, Empty), Eof, Rest);
                NewCont ->
                    Updated = {From, ReplyAs, Kind, Encoding, NewCont, BinaryMode},
                    %% At true EOF, immediately give the continuation the EOF
                    %% marker. Otherwise wait for the next fd-port data event.
                    case Eof of
                        true -> drive_input(Empty, true, [Updated | Rest]);
                        false -> {Empty, [Updated | Rest]}
                    end
            end
    end.

input_chunk(<<>>, false, _BinaryMode) ->
    wait;
input_chunk([], false, _BinaryMode) ->
    wait;
input_chunk(<<>>, true, _BinaryMode) ->
    {eof, <<>>};
input_chunk([], true, _BinaryMode) ->
    {eof, []};
input_chunk(eof, _Eof, _BinaryMode) ->
    {eof, eof};
input_chunk(Buffer, _Eof, true) ->
    {to_binary(Buffer), <<>>};
input_chunk(Buffer, _Eof, false) ->
    {to_list(Buffer), []}.

collect_input(get_line, Cont, Data, Encoding) ->
    io_lib:collect_line(Cont, Data, Encoding, []);
collect_input({get_chars, N}, Cont, Data, Encoding) ->
    io_lib:collect_chars(Cont, Data, Encoding, N);
collect_input({get_until, M, F, As}, Cont, Data, Encoding) ->
    io_lib:get_until(Cont, Data, Encoding, {M, F, As}).

normalize_rest(eof, _Empty) -> eof;
normalize_rest(<<>>, Empty) -> Empty;
normalize_rest([], Empty) -> Empty;
normalize_rest(Rest, _Empty) -> Rest.

to_binary(Bin) when is_binary(Bin) -> Bin;
to_binary(List) when is_list(List) -> unicode:characters_to_binary(List, unicode, utf8);
to_binary(eof) -> eof.

to_list(List) when is_list(List) -> List;
to_list(Bin) when is_binary(Bin) -> unicode:characters_to_list(Bin, utf8);
to_list(eof) -> eof.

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
    Merged = merge_opts(NewOpts, Opts),
    handle_requests(Rest, From, ReplyAs, Merged, Device);
handle_requests([{put_chars, Encoding, Chars} | Rest], From, ReplyAs, Opts, Device) ->
    case put_chars_reply(Device, Chars, effective_encoding(Opts), Encoding) of
        ok -> handle_requests(Rest, From, ReplyAs, Opts, Device);
        Error -> reply(From, ReplyAs, Error), Opts
    end;
handle_requests([{put_chars, Chars} | Rest], From, ReplyAs, Opts, Device) ->
    case put_chars_reply(Device, Chars, effective_encoding(Opts), latin1) of
        ok -> handle_requests(Rest, From, ReplyAs, Opts, Device);
        Error -> reply(From, ReplyAs, Error), Opts
    end;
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
put_chars_reply(Device, Chars, DeviceEncoding, RequestEncoding) ->
    case write_chars(Device, Chars, DeviceEncoding) of
        ok -> ok;
        error when Device =:= dreamvm_host_stderr -> {error, put_chars};
        error -> {error, {put_chars, RequestEncoding, Chars}}
    end.

%% Write IoData (binary, charlist, iolist) to the configured host sink.
%% Returns `ok`, or `error` when `Chars` is not valid character data.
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
%% accepts only these two atoms. The `Bytes` have already been down-coded to
%% the device encoding by `encode_for_device`, so the host write is byte-correct.
write_chars(Device, Chars, Encoding) ->
    case encode_for_device(Chars, Encoding) of
        {ok, Bytes} ->
            try ?MODULE:host_write(Device, Bytes) catch _:_ -> ok end,
            ok;
        error ->
            error
    end.

%% Function-form put_chars requests carry the raw result of `io_lib:format/2`.
%% That formatter can return a deep list containing an invalid Unicode scalar;
%% an io_server must reject such a result as `{error, format}` / `{error,
%% fwrite}`. Validate the complete result before writing so a valid prefix is
%% never emitted before a later invalid codepoint is discovered.
write_formatted_chars(Device, Chars, Encoding) ->
    case unicode:characters_to_binary(Chars, unicode, utf8) of
        Utf8 when is_binary(Utf8) ->
            Bytes = case Encoding of
                latin1 -> downcode_latin1(Chars, <<>>);
                _ -> Utf8
            end,
            try ?MODULE:host_write(Device, Bytes) of
                _ -> ok
            catch
                _:_ -> error
            end;
        _ ->
            error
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
encode_for_device(Chars, latin1) ->
    case chardata_utf8(Chars) of
        {ok, _Utf8} -> {ok, downcode_latin1(Chars, <<>>)};
        error -> error
    end;
encode_for_device(Chars, _Encoding) ->
    %% Unicode device (a valid installed UTF-8 locale): the payload is unicode
    %% codepoints (a charlist / deep iolist of code points, or an already-UTF-8
    %% binary), exactly as for the latin1 branch. UTF-8-encode it to bytes so the
    %% raw host-fd write in `write_chars/3` emits real UTF-8 (e.g. `[16#E9]` ->
    %% `<<16#C3,16#A9>>`), matching C BEAM's unicode standard_io. Passing the raw
    %% codepoint list through would make `io:put_chars` badarg on any code point
    %% > 255 (the `catch` then silently drops the write).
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

%% Walk an iodata payload of unicode codepoints, appending each codepoint's
%% latin1 down-coded byte(s). An embedded binary is treated as UTF-8 bytes and
%% decoded a codepoint at a time; an embedded integer is a codepoint directly;
%% nested lists recurse. A binary byte that is not a valid UTF-8 sequence start
%% (a raw latin1 byte that never went through ~ts conversion) passes through.
downcode_latin1([], Acc) ->
    Acc;
downcode_latin1([H | T], Acc) when is_integer(H), H < 512 ->
    downcode_latin1(T, <<Acc/binary, H>>);
downcode_latin1([H | T], Acc) when is_integer(H) ->
    downcode_latin1(T, <<Acc/binary, (latin1_escape(H))/binary>>);
downcode_latin1([H | T], Acc) ->
    downcode_latin1(T, downcode_latin1(H, Acc));
downcode_latin1(<<C/utf8, Rest/binary>>, Acc) when C < 512 ->
    downcode_latin1(Rest, <<Acc/binary, C>>);
downcode_latin1(<<C/utf8, Rest/binary>>, Acc) ->
    downcode_latin1(Rest, <<Acc/binary, (latin1_escape(C))/binary>>);
downcode_latin1(<<Byte, Rest/binary>>, Acc) ->
    downcode_latin1(Rest, <<Acc/binary, Byte>>);
downcode_latin1(<<>>, Acc) ->
    Acc.

%% Escape codepoints at 16#200+ per OTP
%% `prim_tty:char_to_latin1/2` for the non-tty case.
latin1_escape(C) ->
    <<"\\x{", (integer_to_binary(C, 16))/binary, "}">>.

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
