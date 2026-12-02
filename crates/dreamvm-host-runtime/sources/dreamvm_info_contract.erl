%% Contract probes for the `dreamvm:*` and `dreamvm_native:*` observability
%% functions (`build_info/0`, `blocking_pool_info/0`, `dreamvm_native:info/0,1`,
%% `dreamvm_native:resource_info/0,1`).
-module(dreamvm_info_contract).
-export([build_info/0, build_info_dynamic/0, resource_info/0,
         resource_info_one/0, resource_info_badarg/0, blocking_pool_info/0,
         native_info_fiber/1, native_info_thread/1, native_info_cohorts/1,
         native_info_beam/0, native_info_idle/0, native_info_badarg/0]).

build_info() ->
    check_build_info(dreamvm:build_info()).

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

resource_info() ->
    case dreamvm_native:resource_info() of
        #{info_probe := #{live := 7, leaked_destructors := 0},
          info_idle := #{live := 0, leaked_destructors := 0}} -> <<"ok">>;
        Other -> render(Other)
    end.

resource_info_one() ->
    case {dreamvm_native:resource_info(info_probe),
          dreamvm_native:resource_info(info_idle),
          dreamvm_native:resource_info(unregistered)} of
        {#{live := 7, leaked_destructors := 0},
         #{live := 0, leaked_destructors := 0},
         undefined} -> <<"ok">>;
        Other -> render(Other)
    end.

blocking_pool_info() ->
    case dreamvm:blocking_pool_info() of
        #{in_flight := InFlight, pool_size := PoolSize} = Info when map_size(Info) =:= 2 ->
            {InFlight, PoolSize};
        Other -> render(Other)
    end.

native_info_fiber(Pid) -> native_info_of(Pid, fiber, fiber).

native_info_thread(Pid) -> native_info_of(Pid, thread, thread).

native_info_of(Pid, Type, Home) ->
    case {native_info_pid(Pid, Type, Home), cohort_listed(Type, Home, dreamvm_native:info())} of
        {ok, true} -> <<"ok">>;
        Other -> render(Other)
    end.

native_info_pid(Pid, Type, Home) ->
    case dreamvm_native:info(Pid) of
        #{type := Type, home := Home, crate := Crate, generation := 1,
          vm_heap_bytes := VmBytes, rust_heap_bytes := RustBytes,
          suspend_point := Pending, held_resources := Held} = Info
          when is_binary(Crate), map_size(Info) =:= 8,
               is_integer(VmBytes), VmBytes >= 0,
               is_integer(RustBytes), RustBytes >= 0,
               is_list(Held),
               Pending =:= none orelse Pending =:= beam_reentry orelse Pending =:= await_mailbox ->
            ok;
        Other -> render(Other)
    end.

cohort_listed(Type, Home, [#{type := Type, home := Home, count := Count} | _])
  when is_integer(Count), Count >= 1 -> true;
cohort_listed(Type, Home, [_ | Rest]) -> cohort_listed(Type, Home, Rest);
cohort_listed(_, _, []) -> false.

native_info_cohorts(Expected) ->
    Cohorts = dreamvm_native:info(),
    Total = sum_counts(Cohorts, 0),
    case Total >= Expected of
        true -> <<"ok">>;
        false -> render({Total, Cohorts})
    end.

sum_counts([], Acc) -> Acc;
sum_counts([#{count := C} | Rest], Acc) -> sum_counts(Rest, Acc + C).

native_info_beam() ->
    Beam = spawn(fun() -> receive stop -> ok after 2000 -> ok end end),
    Dead = spawn(fun() -> ok end),
    Monitor = erlang:monitor(process, Dead),
    receive {'DOWN', Monitor, process, Dead, _} -> ok end,
    case {dreamvm_native:info(self()), dreamvm_native:info(Beam), dreamvm_native:info(Dead)} of
        {undefined, undefined, undefined} -> <<"ok">>;
        Other -> render(Other)
    end.

native_info_idle() ->
    case dreamvm_native:info() of
        [] -> <<"ok">>;
        _ -> <<"busy">>
    end.

native_info_badarg() ->
    Bad = [not_a_pid, 1, {pid}, {wrong_tag, self()}, []],
    Rejected = [try dreamvm_native:info(Arg) of R -> {Arg, R} catch error:badarg -> badarg end
                || Arg <- Bad],
    case all_badarg(Rejected) of
        true -> <<"ok">>;
        false -> render(Rejected)
    end.

all_badarg([]) -> true;
all_badarg([badarg | Rest]) -> all_badarg(Rest);
all_badarg(_) -> false.

resource_info_badarg() ->
    Rejected = [begin
                    try dreamvm_native:resource_info(Arg) of
                        Result -> {Arg, Result}
                    catch
                        error:badarg -> badarg
                    end
                end || Arg <- ["info_probe", <<"info_probe">>, 7, {info_probe}, []]],
    case Rejected of
        [badarg, badarg, badarg, badarg, badarg] -> <<"ok">>;
        Other -> render(Other)
    end.

render(Term) ->
    erlang:display(Term),
    <<"mismatch: see stdout">>.
