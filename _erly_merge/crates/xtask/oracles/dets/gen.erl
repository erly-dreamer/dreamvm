#!/usr/bin/env escript
%%! -noshell
-compile({nowarn_deprecated_function, [{erlang, phash, 2}]}).

main([Scenario, OutFile]) ->
    %% dets reuses the file in place; remove any prior fixture so output is
    %% byte-deterministic across regeneration.
    case file:delete(OutFile) of
        ok -> ok;
        {error, enoent} -> ok
    end,
    Tab = make_ref(),
    {HashMethod, Type, Entries} = scenario(list_to_atom(Scenario)),
    maybe_install_legacy_dets_v9(HashMethod),
    {ok, Tab} = dets:open_file(Tab, [{file, OutFile}, {type, Type},
                                      {keypos, 1}]),
    ok = dets:insert(Tab, Entries),
    ok = dets:close(Tab),
    %% Reopening through the ordinary public API proves that OTP accepts the
    %% generated header, hash method, slot table, and object collections.
    {ok, Verify} = dets:open_file(OutFile),
    ExpectedCount = length(Entries),
    ExpectedCount = dets:info(Verify, no_objects),
    HashMethod = dets:info(Verify, hash),
    ok = dets:close(Verify),
    ok.

scenario(set_typical) ->
    {phash2, set, [
        {1, alpha, [a, b, c]},
        {2, beta, []},
        {3, gamma, [d]},
        {4, delta, [{nested, "value"}]},
        {5, epsilon, 12345},
        {6, zeta, <<"binary payload">>},
        {7, eta, #{k1 => v1, k2 => v2}},
        {8, theta, 3.14159},
        {9, iota, true},
        {10, kappa, undefined},
        {key_atom, lambda, "string content"},
        {<<"key_bin">>, mu, false},
        {{compound, key}, nu, [1, 2, 3]},
        {-1, xi, 1000000000000},
        {0, omicron, []}
    ]};

%% Six hundred distinct keys force OTP's linear hash table past its
%% first split boundary with the default 256-slot floor. The resulting
%% header has next > m, so readers must traverse 0..next rather than
%% stopping at the current hash modulus m.
scenario(set_grown) ->
    {phash2, set, [{I, I * 2} || I <- lists:seq(1, 600)]};

scenario(bag_typical) ->
    {phash2, bag, [
        {one, alpha},
        {one, beta},
        {one, gamma},
        {two, alpha},
        {two, beta},
        {three, only},
        {four, a},
        {four, b}
    ]};

scenario(duplicate_bag_typical) ->
    {phash2, duplicate_bag, [
        {key1, value_a},
        {key1, value_a},
        {key1, value_b},
        {key2, only_one},
        {key3, dupe},
        {key3, dupe},
        {key3, dupe}
    ]};

scenario(set_indexed_phash2) ->
    {phash2, set, indexed_entries(phash2)};

scenario(set_indexed_phash) ->
    {phash, set, indexed_entries(phash)}.

indexed_entries(HashMethod) ->
    {CollisionA, CollisionB} = collision_pair(HashMethod),
    NativeRecord =
        records:create(
          dets_fixture, indexed,
          [{z_field, 3}, {a_field, 1}, {m_field, 2}],
          #{is_exported => true}),
    [
        {CollisionA, collision_a},
        {CollisionB, collision_b},
        {{compound, [key, 42]}, compound_value},
        {list_to_pid("<0.42.0>"), pid_value},
        {list_to_port("#Port<0.42>"), port_value},
        {list_to_ref("#Ref<0.0.0.42>"), reference_value},
        {NativeRecord, native_record_value}
    ].

collision_pair(HashMethod) ->
    collision_pair(1, HashMethod, #{}).

collision_pair(N, HashMethod, Seen) ->
    Slot = initial_slot(N, HashMethod),
    case maps:find(Slot, Seen) of
        {ok, Other} ->
            {Other, N};
        error ->
            collision_pair(N + 1, HashMethod, Seen#{Slot => N})
    end.

initial_slot(Key, phash2) ->
    erlang:phash2(Key) band 255;
initial_slot(Key, phash) ->
    (erlang:phash(Key, 16#3ffffff) - 1) rem 256.

%% OTP v9 retains the complete legacy phash read/write implementation for
%% tables upgraded from R8/R9. Modern new-file creation selects phash2
%% unconditionally. For the legacy fixture, compile the pinned stdlib source
%% with only that creation choice changed, then let OTP itself build, close,
%% and reopen the file. The modified module lives only in this escript VM.
maybe_install_legacy_dets_v9(phash2) ->
    ok;
maybe_install_legacy_dets_v9(phash) ->
    SrcDir = filename:join(code:lib_dir(stdlib), "src"),
    SourcePath = filename:join(SrcDir, "dets_v9.erl"),
    {ok, Source} = file:read_file(SourcePath),
    Needle =
        <<"Auto, DoInitSegments, M, N, Next, phash2, 0, 0).">>,
    Replacement =
        <<"Auto, DoInitSegments, M, N, Next, phash, 0, 0).">>,
    [_] = binary:matches(Source, Needle),
    LegacySource = binary:replace(Source, Needle, Replacement),
    LegacyPath = filename:absname("dets_v9_legacy.erl"),
    ok = file:write_file(LegacyPath, LegacySource),
    CompileResult =
        compile:file(
          LegacyPath,
          [binary, return_errors, return_warnings, {i, SrcDir}]),
    Beam =
        case CompileResult of
            {ok, dets_v9, Binary} -> Binary;
            {ok, dets_v9, Binary, _Warnings} -> Binary
        end,
    true = code:unstick_mod(dets_v9),
    _ = code:purge(dets_v9),
    _ = code:delete(dets_v9),
    {module, dets_v9} =
        code:load_binary(dets_v9, "otp-pinned-legacy-dets_v9.erl", Beam),
    ok.
