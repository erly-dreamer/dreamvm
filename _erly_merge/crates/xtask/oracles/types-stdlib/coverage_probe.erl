#!/usr/bin/env escript
%%! -noshell
%% coverage_probe.erl -- completeness discriminator for erly-types-stdlib.
%%
%% The corpus claims to cover every *documented* function in its module
%% set: each such function carries a `-spec` in its `.beam`, which the
%% generator lowers into a signature builder. Functions without a `-spec`
%% are deliberately absent (the corpus never invents a signature). For
%% that "complete within the declared domain" claim to hold, the only
%% spec-less exports may be undocumented internals (`-doc false`) or the
%% compiler-injected `behaviour_info/1` -- never a documented function.
%%
%% This probe is the executable form of that discriminator. Reads one
%% module name per line on stdin; for each, emits exactly one line:
%%
%%   <module>\t<documented-spec-less f/a, comma-separated | "none">
%%
%% "none" is the healthy answer. Any other value is a documented function
%% the corpus would resolve to `None` -- a coverage gap the Rust side
%% turns into a hard failure. The check guards against silent drift when
%% the pinned OTP is bumped (a newly documented spec-less export trips it).
%%
%% Authoritative sources: `M:module_info(exports)` for the surface, the
%% `-spec` attributes in the `.beam` abstract code for the spec'd set, and
%% the EEP-48 `code:get_doc/1` doc chunk for documentation status.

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

%% Preloaded modules (e.g. `erlang`, `init`, `zlib`, `prim_inet`, ...) are
%% not stored in an application ebin visible to `code:which/1`; instead,
%% `code:which/1` returns the atom `preloaded` for them. Their `.beam` files
%% live under the erts ebin. All other modules resolve normally via
%% `code:which/1`.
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

%% The set of {F,A} for every documented (non-hidden) function. A function
%% is documented iff its doc entry's Doc field is a map (the language-keyed
%% doc body); `hidden` (`-doc false`) and `none` are not. Fails loud if the
%% EEP-48 Docs chunk is unretrievable: a corpus module that lost its docs
%% would otherwise silently classify every spec-less export as undocumented
%% (a false pass), so we refuse to classify rather than guess.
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
    _ = code:ensure_loaded(Module),
    Exports = lists:usort(
        [{F, A} || {F, A} <- Module:module_info(exports), F =/= module_info]),
    Specd = specd(Module),
    SpecLess = [FA || FA <- Exports, not lists:member(FA, Specd)],
    %% Only consult docs when there is a spec-less export to classify; a
    %% fully-spec'd module needs no doc chunk.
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
