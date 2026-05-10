#!/usr/bin/env escript
%%! -noshell
main([DestDir]) ->
    Sources = [
        {"xref_demo_main.erl",    demo_main_src()},
        {"xref_demo_util.erl",    demo_util_src()},
        {"xref_demo_dep.erl",     demo_dep_src()}
    ],
    lists:foreach(fun({Name, Src}) ->
        SrcPath = filename:join(DestDir, Name),
        ok = file:write_file(SrcPath, Src),
        case compile:file(SrcPath, [debug_info, {outdir, DestDir}]) of
            {ok, _Mod} ->
                io:format("compiled ~s~n", [Name]);
            error ->
                io:format(standard_error, "compile failed: ~s~n", [Name]),
                halt(1);
            {error, Errors, _Warnings} ->
                io:format(standard_error, "compile errors ~s: ~p~n", [Name, Errors]),
                halt(1)
        end
    end, Sources).

demo_main_src() ->
    "-module(xref_demo_main).\n"
    "-export([start/0, helper/1, unused_export/0]).\n"
    "\n"
    "start() ->\n"
    "    R = xref_demo_util:double(21),\n"
    "    xref_demo_dep:run(),\n"
    "    xref_demo_dep:legacy(),\n"
    "    L = lists:reverse([1,2,3]),\n"
    "    A = erlang:atom_to_list(foo),\n"
    "    {R, L, A}.\n"
    "\n"
    "helper(X) ->\n"
    "    xref_demo_main:does_not_exist(X, bar).\n"
    "\n"
    "unused_export() ->\n"
    "    ok.\n".

demo_util_src() ->
    "-module(xref_demo_util).\n"
    "-export([double/1, triple/1, quadruple/1]).\n"
    "\n"
    "double(X)    -> X * 2.\n"
    "triple(X)    -> X * 3.\n"
    "quadruple(X) -> X * 4.\n".

demo_dep_src() ->
    "-module(xref_demo_dep).\n"
    "-export([run/0, legacy/0]).\n"
    "-deprecated([{legacy, 0}]).\n"
    "\n"
    "run()    -> ok.\n"
    "legacy() -> ok.\n".
