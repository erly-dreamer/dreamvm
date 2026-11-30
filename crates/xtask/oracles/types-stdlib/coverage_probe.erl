#!/usr/bin/env escript
%%! -noshell
%% coverage_probe.erl -- completeness discriminator for erly-types-stdlib.

main(_) ->
    each_line().

each_line() ->
    case io:get_line("") of
        eof -> ok;
        Line ->
            Module = list_to_atom(string:trim(Line)),
            io:format("~s~n", [report(Module)]),
            each_line()
    end.

beam_path(Module) ->
    case code:which(Module) of
        preloaded ->
            filename:join([code:lib_dir(erts), "ebin",
                           atom_to_list(Module) ++ ".beam"]);
        Path ->
            Path
    end.

specd(Module) ->
    case beam_lib:chunks(beam_path(Module), [abstract_code]) of
        {ok, {Module, [{abstract_code, {_, Forms}}]}} ->
            lists:usort([{F, A} || {attribute, _, spec, {{F, A}, _}} <- Forms]);
        Other ->
            throw({no_abstract_code, Module, Other})
    end.

documented(Module) ->
    case code:get_doc(Module) of
        {ok, {docs_v1, _, _, _, _, _, Docs}} ->
            sets:from_list(
                [{F, A}
                 || Entry <- Docs,
                    {function, F, A} <- [element(1, Entry)],
                    is_map(element(4, Entry))]);
        Other ->
            throw({no_doc_chunk, Module, Other})
    end.

report(Module) ->
    case code:ensure_loaded(Module) of
        {module, Module} -> report_loaded(Module);
        {error, Reason} ->
            [atom_to_list(Module), $\t, io_lib:format("error:load:~p", [Reason])]
    end.

report_loaded(Module) ->
    Exports = lists:usort(
        [{F, A} || {F, A} <- Module:module_info(exports), F =/= module_info]),
    Specd = specd(Module),
    SpecLess = [FA || FA <- Exports, not lists:member(FA, Specd)],
    Gaps =
        case SpecLess of
            [] -> [];
            _ ->
                Documented = documented(Module),
                [FA || FA <- SpecLess, sets:is_element(FA, Documented)]
        end,
    case Gaps of
        [] -> [atom_to_list(Module), $\t, "none"];
        _ ->
            Csv = lists:join(",", [io_lib:format("~p/~p", [F, A]) || {F, A} <- Gaps]),
            [atom_to_list(Module), $\t, Csv]
    end.
