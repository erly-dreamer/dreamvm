%% Pinned-OTP reference for the "Applying identity" semantics under the
%% same-pid process contract in docs/reference/rust-sdk/process-homes.md (ADR 0045).
%%
%% ADR 0045 selects "ordinary same-pid MFA and fun invocation from a live
%% native process". This fixture is the pure-BEAM statement of what "same pid"
%% means, expressed only as RELATIONS so the term is identical on every VM and
%% every run: a raw pid is not comparable across a DREAM/OTP differential, but
%% `Applied =:= Self` is.
%%
%% It is deliberately NOT itself a native-process test: it is the pure-BEAM
%% statement of the same-pid contract. That contract's native consumer exists
%% today -- a Rust process applying `target_self/0` through the SDK gets its
%% own pid back (`ctx.apply`), as the `native_population` example asserts
%% when it loads this artifact -- and the pure-BEAM relations below remain
%% the pinned-OTP reference both sides must satisfy.
%%
%% Pinned OTP 29.1.2 authority:
%%   erts/emulator/beam/erl_bif_op.c        -- apply/2, apply/3 entry
%%   erts/emulator/beam/beam_common.c       apply/fixed_apply: an apply is a
%%     CALL in the current process; it never mints a process.
%%   erts/preloaded/src/erlang.erl          -- fun_info/1 local vs external
-module(convergence_apply_identity).
-export([run/0, same_pid_through_apply/0, target_self/0, target_self/1, target_make_ref/0, target_gl/0,
    echo_self/1, captured_fun/1, external_fun/0, bif_fun/0, error_fun/0, unloaded_external_fun/0,
    receiving_fun/0, mixed_fun/0, binary_from_mail/0, load_fun_generation/1,
    soft_purge_fun_generation/0, purge_fun_generation/0, delete_fun_generation/0,
    nested_load_binary/1, nested_check_process_code/0, nested_soft_purge/0,
    nested_purge/0]).

%% Native callers retain these actual closures outside an interpreter bank,
%% then import and invoke them as the original process after collection.
captured_fun(Captured) ->
    fun(Argument) -> {self(), Captured, Argument, get(retained_key)} end.

error_fun() ->
    fun erlang:error/1.

bif_fun() ->
    fun erlang:self/0.

external_fun() ->
    fun ?MODULE:target_self/0.

unloaded_external_fun() ->
    fun convergence_fun_identity:run/0.

receiving_fun() ->
    fun() ->
        self() ! fun_started,
        receive fun_release -> self() end
    end.

binary_from_mail() ->
    receive Bin when is_binary(Bin) -> Bin end.

%% These real call sites exercise the ordinary loader and purge owners while
%% Rust retains dormant funs, rather than modifying module tables in a test.
load_fun_generation(Bin) ->
    code:load_binary(convergence_fun_gen, "convergence_fun_gen.beam", Bin).

soft_purge_fun_generation() -> code:soft_purge(convergence_fun_gen).
purge_fun_generation() -> code:purge(convergence_fun_gen).
delete_fun_generation() -> code:delete(convergence_fun_gen).

mixed_fun() ->
    fun() -> convergence_mixed_target:mixed_linked() end.

run() ->
    Self = self(),
    Mod = ?MODULE,
    {
        %% A static remote call stays in the calling process.
        {static_call, target_self() =:= Self},

        %% apply/3 with run-time atoms is the dynamic-MFA shape a native
        %% import lowers to. It is still a call, not a spawn.
        {apply_3, apply(Mod, target_self, []) =:= Self},
        {erlang_apply_3, erlang:apply(Mod, target_self, []) =:= Self},
        {apply_3_with_args, apply(Mod, target_self, [ignored]) =:= Self},

        %% A local fun (closure) runs as the invoking process, not as the
        %% process that created it.
        {local_fun, (fun() -> self() end)() =:= Self},
        {local_fun_apply_2, apply(fun() -> self() end, []) =:= Self},

        %% An external fun resolves the latest export and still runs here.
        {external_fun, (fun Mod:target_self/0)() =:= Self},
        {external_fun_apply_2, apply(fun Mod:target_self/0, []) =:= Self},

        %% Nesting through a higher-order BIF does not change identity.
        {nested_hof, lists:map(fun(_) -> self() end, [a, b]) =:= [Self, Self]},

        %% A fun CREATED in another process and received here runs as the
        %% receiver. This is the "higher-order provenance" rule: a captured
        %% creator pid is ordinary data, never execution identity.
        {received_fun_runs_as_receiver, received_fun_self() =:= Self},

        %% The control in the other direction: a genuinely separate process
        %% has a different identity. An implementation that satisfies every
        %% row above by making everything one process would still fail here.
        {separate_process_differs, spawned_self() =/= Self},

        %% The same-pid observation packaged as a single boolean, for callers
        %% that cannot reach `lists` (a native process applying into a bare
        %% VM). This is the "pure-BEAM local call" control of the plan's R1
        %% item 5, and keeping it here means the control and the pinned-OTP
        %% contract are the same committed bytes.
        {same_pid_through_apply, same_pid_through_apply()},

        %% Process-shaped context the applied code observes is the caller's.
        {group_leader_stable, apply(Mod, target_gl, []) =:= group_leader()},
        {is_self_alive_inside_apply, apply(erlang, is_process_alive, [Self])}
    }.

%% True when a dynamic apply, a local fun and an external fun all run as the
%% calling process. Deliberately depends on nothing but `erlang`.
same_pid_through_apply() ->
    Self = self(),
    apply(?MODULE, target_self, []) =:= Self andalso
        (fun() -> self() end)() =:= Self andalso
        (fun ?MODULE:target_self/0)() =:= Self.

target_self() ->
    self().

%% An allocating ProcessBIF result exercises build publication separately from self/0.
target_make_ref() ->
    make_ref().

target_self(_Ignored) ->
    self().

target_gl() ->
    group_leader().

echo_self(To) ->
    To ! {echo_self, self()}.

%% A fun created by a DIFFERENT process, sent here, and invoked here.
received_fun_self() ->
    Parent = self(),
    _ = spawn(fun() -> Parent ! {fun_from_child, fun() -> self() end} end),
    receive
        {fun_from_child, F} -> F()
    after 5000 ->
        timeout
    end.

spawned_self() ->
    Parent = self(),
    _ = spawn(?MODULE, echo_self, [Parent]),
    receive
        {echo_self, Pid} -> Pid
    after 5000 ->
        timeout
    end.

%% Observe a parked mixed-language caller through ordinary code authority.
nested_load_binary(Bin) ->
    code:load_binary(convergence_mixed_target, "convergence_mixed_target.beam", Bin).
nested_check_process_code() ->
    receive Pid when is_pid(Pid) ->
        erlang:check_process_code(Pid, convergence_mixed_target)
    end.
nested_soft_purge() -> code:soft_purge(convergence_mixed_target).

nested_purge() -> code:purge(convergence_mixed_target).
