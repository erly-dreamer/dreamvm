#!/usr/bin/env escript
%%! -noshell
-mode(compile).

%% Which M:F/A an EXPORT_EXT may name under binary_to_term(Bin, [safe]): the
%% active export entries (erts_active_export_entry in dec_term). Each line is
%% `tag|true` when the safe decode yields a fun and `tag|badarg` when it is
%% refused.

ext(M, F, A) ->
    <<131, 113, 119, (byte_size(atom_to_binary(M))), (atom_to_binary(M))/binary,
      119, (byte_size(atom_to_binary(F))), (atom_to_binary(F))/binary, 97, A>>.

safe(M, F, A) ->
    try is_function(binary_to_term(ext(M, F, A), [safe]))
    catch error:badarg -> badarg
    end.

p(Tag, V) -> io:format("~s|~p~n", [Tag, V]).

tag(Prefix, {M, F, A}) ->
    lists:flatten(io_lib:format("~s_~s_~s_~p", [Prefix, M, F, A])).

load(Mod, Forms) ->
    {ok, Mod, Bin} = compile:forms(Forms, [binary]),
    {module, Mod} = code:load_binary(Mod, "nofile", Bin).

fun_body(Expr) ->
    [{function, 1, f, 0, [{clause, 1, [], [], [Expr]}]}].

main(_) ->
    %% Exports of loaded and not-yet-loaded modules, NIF stubs, BIFs and
    %% Erlang-implemented functions of the erlang module.
    [p(tag(entry, C), safe(M, F, A)) || {M, F, A} = C <-
        [{erlang, abs, 1}, {erlang, apply, 3}, {lists, map, 2}, {lists, map, 3},
         {ets, new, 2}, {ets, select, 3}, {maps, get, 2}, {io, format, 2},
         {prim_file, get_cwd, 0}, {prim_file, get_cwd_nif, 0}, {zlib, open, 0},
         {zlib, open_nif, 0}, {erts_internal, map_next, 3}, {erlang, nif_error, 1},
         {string, lexemes, 2}, {gb_trees, empty, 0}, {re, run, 2}, {crypto, hash, 2},
         {lists, reverse, 1}, {lists, reverse, 3}, {binary, split, 2},
         {erlang, get_module_info, 1}, {erlang, module_info, 0}, {lists, module_info, 0},
         {persistent_term, get, 1}, {atomics, new, 2}, {counters, add, 3}]],
    %% Every bif.tab BIF has an entry from boot, implemented or not.
    [p(tag(bif, C), safe(M, F, A)) || {M, F, A} = C <-
        [{erlang, dt_get_tag, 0}, {erlang, dt_spread_tag, 1}, {erlang, system_monitor, 0},
         {erts_internal, dist_spawn_request, 4}, {erlang, dist_ctrl_get_opt, 2},
         {erts_debug, lcnt_control, 1}, {erlang, nif_error, 2}, {erlang, abs, 2}]],
    %% Loading makes an entry for each `fun M:F/A` literal and each import.
    p("literal_before", safe(nosuch_lit_mod, nosuch_fun, 7)),
    load(lit_holder,
         [{attribute, 1, module, lit_holder}, {attribute, 1, export, [{f, 0}]}
          | fun_body({'fun', 1, {function, {atom, 1, nosuch_lit_mod},
                                 {atom, 1, nosuch_fun}, {integer, 1, 7}}})]),
    p("literal_after", safe(nosuch_lit_mod, nosuch_fun, 7)),
    p("import_before", safe(nosuch_imp_mod, g, 2)),
    load(imp_holder,
         [{attribute, 1, module, imp_holder}, {attribute, 1, export, [{f, 0}]}
          | fun_body({call, 1, {remote, 1, {atom, 1, nosuch_imp_mod}, {atom, 1, g}},
                      [{integer, 1, 1}, {integer, 1, 2}]})]),
    p("import_after", safe(nosuch_imp_mod, g, 2)),
    %% An entry is never removed: deleting or purging the code keeps it.
    load(gone_mod,
         [{attribute, 1, module, gone_mod}, {attribute, 1, export, [{h, 1}]},
          {function, 1, h, 1, [{clause, 1, [{var, 1, 'X'}], [], [{var, 1, 'X'}]}]}]),
    p("gone_loaded", safe(gone_mod, h, 1)),
    p("gone_module_info", safe(gone_mod, module_info, 0)),
    true = code:delete(gone_mod),
    p("gone_deleted", safe(gone_mod, h, 1)),
    _ = code:purge(gone_mod),
    p("gone_purged", safe(gone_mod, h, 1)),
    %% Nor does a reload that drops the export.
    load(shrink_mod,
         [{attribute, 1, module, shrink_mod}, {attribute, 1, export, [{a, 0}, {b, 0}]},
          {function, 1, a, 0, [{clause, 1, [], [], [{atom, 1, a}]}]},
          {function, 1, b, 0, [{clause, 1, [], [], [{atom, 1, b}]}]}]),
    load(shrink_mod,
         [{attribute, 1, module, shrink_mod}, {attribute, 1, export, [{a, 0}]},
          {function, 1, a, 0, [{clause, 1, [], [], [{atom, 1, a}]}]}]),
    p("shrink_dropped_export", safe(shrink_mod, b, 0)),
    p("shrink_never_exported", safe(shrink_mod, c, 0)),
    %% A trusted decode makes a stub entry, which becomes active with the next
    %% code change, a load, a delete or a purge.
    _ = binary_to_term(ext(stub_mod, s, 3)),
    p("stub_same_code_index", safe(stub_mod, s, 3)),
    load(commit_trigger, [{attribute, 1, module, commit_trigger}]),
    p("stub_after_load", safe(stub_mod, s, 3)),
    _ = binary_to_term(ext(stub_mod2, s, 3)),
    true = code:delete(commit_trigger),
    p("stub_after_delete", safe(stub_mod2, s, 3)),
    halt(0).
