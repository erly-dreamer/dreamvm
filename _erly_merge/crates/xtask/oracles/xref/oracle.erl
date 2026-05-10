#!/usr/bin/env escript
%%! -noshell
main([FixtureDir]) ->
    Modules = ["xref_demo_main", "xref_demo_util", "xref_demo_dep"],
    BeamPaths = [filename:join(FixtureDir, M ++ ".beam") || M <- Modules],

    {ok, XS} = xref:start([]),
    try
        xref:set_default(XS, [{warnings, false}]),
        lists:foreach(fun(P) ->
            {ok, _} = xref:add_module(XS, P, [{warnings, false}])
        end, BeamPaths),

        %% Collect per-analysis results for the whole set.
        {ok, UndefinedRaw}    = xref:analyze(XS, undefined_functions),
        {ok, UnusedExports}   = xref:analyze(XS, exports_not_used),
        {ok, DeprecatedRaw}   = xref:analyze(XS, deprecated_functions),

        lists:foreach(fun(ModName) ->
            ModAtom = list_to_atom(ModName),
            Undefined  = [MFA || {M,_,_} = MFA <- UndefinedRaw,  M =:= ModAtom],
            Unused     = [MFA || {M,_,_} = MFA <- UnusedExports,  M =:= ModAtom],
            Deprecated = [MFA || {M,_,_} = MFA <- DeprecatedRaw, M =:= ModAtom],
            io:format("~s\t~s\t~s\t~s~n", [
                ModName,
                encode_mfa_list(Deprecated),
                encode_mfa_list(Undefined),
                encode_mfa_list(Unused)
            ])
        end, Modules)
    after
        xref:stop(XS)
    end.

encode_mfa_list([]) -> "";
encode_mfa_list(MFAs) ->
    Parts = lists:map(fun({M, F, A}) ->
        lists:flatten(io_lib:format("~w:~w/~w", [M, F, A]))
    end, MFAs),
    string:join(Parts, ";").
