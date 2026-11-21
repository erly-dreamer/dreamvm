%% Contract probes for the `dreamvm:*` observability functions that read
%% process-wide registries (`build_info/0`, `resource_info/0,1`) and the VM's
%% thread pool (`blocking_pool_info/0`).
%%
%% Each probe returns <<"ok">>, or prints the term it found and returns a
%% mismatch marker. The host-runtime test stamps
%% the build provenance and registers the resource types these probes expect.
-module(dreamvm_info_contract).
-export([build_info/0, build_info_dynamic/0, resource_info/0,
         resource_info_one/0, resource_info_badarg/0, blocking_pool_info/0,
         native_info_fiber/1, native_info_thread/1, native_info_paging/1,
         native_info_beam/0, native_info_idle/0, native_info_badarg/0,
         native_info_diagnostics/1, native_info_crypto_interception/1]).

build_info() ->
    check_build_info(dreamvm:build_info()).

%% The same function reached through `apply/3` and an external fun.
build_info_dynamic() ->
    F = fun dreamvm:build_info/0,
    case {apply(dreamvm, build_info, []), F()} of
        {Same, Same} -> check_build_info(Same);
        Other -> render(Other)
    end.

check_build_info(#{generated := true,
                   runtime_profile := <<"otp">>,
                   otp_archive_sha256 := <<"otp-sha">>,
                   elixir_archive_sha256 := undefined,
                   rust_target := <<"x86_64-unknown-linux-gnu">>,
                   manifest_sha256 := <<"manifest-sha">>,
                   lockfile_sha256 := <<"lock-sha">>,
                   application_bundle_sha256 := <<"bundle-sha">>,
                   applications := [#{name := <<"probe">>,
                                      version := <<"1.0.0">>,
                                      sha256 := <<"app-sha">>} = App],
                   natives := [#{name := <<"ex_native">>,
                                 source := <<"1.3.0">>,
                                 rustler_shim := true} = Native]} = Info)
  when map_size(Info) =:= 10, map_size(App) =:= 3, map_size(Native) =:= 3 ->
    <<"ok">>;
check_build_info(Other) ->
    render(Other).

%% The Rust test registers `info_probe` twice (3 + 4 live) and `info_idle` once
%% (0 live), then calls these.
resource_info() ->
    case dreamvm:resource_info() of
        #{info_probe := 7, info_idle := 0} -> <<"ok">>;
        Other -> render(Other)
    end.

resource_info_one() ->
    case {dreamvm:resource_info(info_probe),
          dreamvm:resource_info(info_idle),
          dreamvm:resource_info(unregistered)} of
        {7, 0, undefined} -> <<"ok">>;
        Other -> render(Other)
    end.

%% `{InFlight, PoolSize}` of the VM's Thread-home pool.
blocking_pool_info() ->
    case dreamvm:blocking_pool_info() of
        #{in_flight := InFlight, pool_size := PoolSize} = Info when map_size(Info) =:= 2 ->
            {InFlight, PoolSize};
        Other -> render(Other)
    end.

%% `Pid` is a fiber: described in full and listed by the walk.
native_info_fiber(Pid) -> native_info_of(Pid, fiber, scheduler).

%% `Pid` is a thread-home process.
native_info_thread(Pid) -> native_info_of(Pid, thread, host_runtime).

native_info_of(Pid, Type, Home) ->
    case {native_info_pid(Pid, Type, Home), listed(Pid, Type)} of
        {ok, ok} -> <<"ok">>;
        Other -> render(Other)
    end.

%% The native-only view of `Pid`, a process of `Type` whose home is `Home`.
native_info_pid(Pid, Type, Home) ->
    case dreamvm:native_info(Pid) of
        #{type := Type, home := Home,
          crate := #{name := Name, version := Version},
          rust_memory := unknown, resources := unknown,
          dangling_imports := Imports, nif_interceptions := Interceptions,
          pending := Pending} = Info
          when is_binary(Name), is_binary(Version), map_size(Info) =:= 8,
               is_list(Imports), is_list(Interceptions),
               Pending =:= none orelse Pending =:= trap orelse Pending =:= await ->
            ok;
        Other -> render(Other)
    end.

%% The VM-wide code diagnostics `Pid` reports: the declared import this module
%% does not export is dangling, and every interception is a package name.
native_info_diagnostics(Pid) ->
    #{dangling_imports := Imports, nif_interceptions := Interceptions} =
        dreamvm:native_info(Pid),
    Missing = #{module => <<"dreamvm_info_contract">>,
                function => <<"not_exported">>, arity => 1},
    case {lists_member(Missing, Imports), sorted_binaries(Interceptions)} of
        {true, true} -> <<"ok">>;
        _ -> render({Imports, Interceptions})
    end.

%% crypto's `on_load` loads its NIF library, which DREAM serves with native
%% kernels, so every native process then reports the crypto package.
native_info_crypto_interception(Pid) ->
    {module, crypto} = code:ensure_loaded(crypto),
    #{nif_interceptions := Interceptions} = dreamvm:native_info(Pid),
    case lists_member(<<"crypto">>, Interceptions) of
        true -> <<"ok">>;
        false -> render(Interceptions)
    end.

%% Strictly ascending binaries, as a sorted set of package names is.
sorted_binaries([A, B | Rest]) when is_binary(A), A < B -> sorted_binaries([B | Rest]);
sorted_binaries([A]) -> is_binary(A);
sorted_binaries([]) -> true;
sorted_binaries(_) -> false.

%% The walk over `native_info/0` and its continuations lists `Pid` as `Type`.
listed(Pid, Type) ->
    case lists_member({Pid, Type}, walk(dreamvm:native_info(), [])) of
        true -> ok;
        false -> render(walk(dreamvm:native_info(), []))
    end.

%% At least `Expected` natives, in pages of at most 256, none listed twice.
native_info_paging(Expected) ->
    Pages = pages(dreamvm:native_info(), []),
    Rows = walk(dreamvm:native_info(), []),
    Distinct = maps_size(distinct(Rows, #{})),
    case {all_at_most(Pages, 256), Distinct =:= count(Rows, 0), Distinct >= Expected,
          count(Pages, 0) >= 2} of
        {true, true, true, true} -> <<"ok">>;
        Other -> render({Other, Distinct, count(Rows, 0), count(Pages, 0)})
    end.

%% A BEAM process, the caller and a dead pid have no native view.
native_info_beam() ->
    Beam = spawn(fun() -> receive stop -> ok after 2000 -> ok end end),
    Dead = spawn(fun() -> ok end),
    Monitor = erlang:monitor(process, Dead),
    receive {'DOWN', Monitor, process, Dead, _} -> ok end,
    case {dreamvm:native_info(self()), dreamvm:native_info(Beam), dreamvm:native_info(Dead)} of
        {undefined, undefined, undefined} -> <<"ok">>;
        Other -> render(Other)
    end.

%% No native process is left (the walk is empty).
native_info_idle() ->
    case dreamvm:native_info() of
        {[], '$end_of_natives'} -> <<"ok">>;
        _ -> <<"busy">>
    end.

native_info_badarg() ->
    Bad = [not_a_pid, 1, {pid}, {'$dreamvm_native_info_cont', invalid, 0},
           {'$dreamvm_native_info_cont', not_a_pid}, {wrong_tag, self()}, []],
    Rejected = [try dreamvm:native_info(Arg) of R -> {Arg, R} catch error:badarg -> badarg end
                || Arg <- Bad],
    case all_badarg(Rejected) of
        true -> <<"ok">>;
        false -> render(Rejected)
    end.

walk({Page, '$end_of_natives'}, Acc) -> append(Acc, Page);
walk({Page, Cont}, Acc) -> walk(dreamvm:native_info(Cont), append(Acc, Page)).

pages({Page, '$end_of_natives'}, Acc) -> [length(Page) | Acc];
pages({Page, Cont}, Acc) -> pages(dreamvm:native_info(Cont), [length(Page) | Acc]).

%% The SDK host VM runs without the OTP libraries, so these are written out.
%% Rows come back in reverse order; callers only look at the set.
append(Acc, []) -> Acc;
append(Acc, [Row | Rest]) -> append([Row | Acc], Rest).

lists_member(_, []) -> false;
lists_member(X, [X | _]) -> true;
lists_member(X, [_ | Rest]) -> lists_member(X, Rest).

count([], N) -> N;
count([_ | Rest], N) -> count(Rest, N + 1).

all_at_most([], _) -> true;
all_at_most([N | Rest], Max) when N =< Max -> all_at_most(Rest, Max);
all_at_most(_, _) -> false.

all_badarg([]) -> true;
all_badarg([badarg | Rest]) -> all_badarg(Rest);
all_badarg(_) -> false.

distinct([], Map) -> Map;
distinct([{Pid, _} | Rest], Map) -> distinct(Rest, Map#{Pid => true}).

maps_size(Map) -> map_size(Map).

%% A non-atom is `badarg`, whatever its type.
resource_info_badarg() ->
    Rejected = [begin
                    try dreamvm:resource_info(Arg) of
                        Result -> {Arg, Result}
                    catch
                        error:badarg -> badarg
                    end
                end || Arg <- ["info_probe", <<"info_probe">>, 7, {info_probe}, []]],
    case Rejected of
        [badarg, badarg, badarg, badarg, badarg] -> <<"ok">>;
        Other -> render(Other)
    end.

%% The SDK host VM runs without the OTP libraries, so the mismatch is printed
%% with the `erlang:display/1` BIF instead of `io_lib`.
render(Term) ->
    erlang:display(Term),
    <<"mismatch: see stdout">>.
