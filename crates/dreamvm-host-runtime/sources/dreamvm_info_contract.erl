%% Contract probes for the `dreamvm:*` observability functions that read
%% process-wide registries (`build_info/0`, `resource_info/0,1`) and the VM's
%% thread pool (`blocking_pool_info/0`).
%%
%% Each probe returns <<"ok">>, or prints the term it found and returns a
%% mismatch marker. The host-runtime test stamps
%% the build provenance and registers the resource types these probes expect.
-module(dreamvm_info_contract).
-export([build_info/0, build_info_dynamic/0, resource_info/0,
         resource_info_one/0, resource_info_badarg/0, blocking_pool_info/0]).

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
