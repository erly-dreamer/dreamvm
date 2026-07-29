#!/usr/bin/env escript
%%! -noshell
main([Scenario, OutFile]) ->
    %% dets reuses the file in place; remove any prior fixture so output is
    %% byte-deterministic across regeneration.
    case file:delete(OutFile) of
        ok -> ok;
        {error, enoent} -> ok
    end,
    Tab = make_ref(),
    {Type, Entries} = scenario(list_to_atom(Scenario)),
    {ok, Tab} = dets:open_file(Tab, [{file, OutFile}, {type, Type},
                                      {keypos, 1}]),
    ok = dets:insert(Tab, Entries),
    ok = dets:close(Tab),
    ok.

scenario(set_typical) ->
    {set, [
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
    {set, [{I, I * 2} || I <- lists:seq(1, 600)]};

scenario(bag_typical) ->
    {bag, [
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
    {duplicate_bag, [
        {key1, value_a},
        {key1, value_a},
        {key1, value_b},
        {key2, only_one},
        {key3, dupe},
        {key3, dupe},
        {key3, dupe}
    ]}.
