%% systools:make_relup/4 over two generated releases, printing the relup term.
-module(dream_relup_probe).
-export([run/1]).

line(Label, Value) -> io:format("~s -> ~0p~n", [Label, Value]).

vsn(App) ->
    _ = application:load(App),
    {ok, Vsn} = application:get_key(App, vsn),
    Vsn.

write(Path, Term) ->
    ok = filelib:ensure_dir(Path),
    ok = file:write_file(Path, io_lib:format("~p.~n", [Term])).

app_file(Vsn, Mods) ->
    {application, relapp,
     [{description, "relup probe app"}, {vsn, Vsn}, {modules, Mods},
      {registered, []}, {applications, [kernel, stdlib]}]}.

run(Root) ->
    Erts = erlang:system_info(version),
    Kernel = vsn(kernel),
    Stdlib = vsn(stdlib),
    Sasl = vsn(sasl),
    Ebin1 = filename:join([Root, "relapp-1", "ebin"]),
    Ebin2 = filename:join([Root, "relapp-2", "ebin"]),
    write(filename:join(Ebin1, "relapp.app"), app_file("1", [systools_relup_mod])),
    write(filename:join(Ebin2, "relapp.app"), app_file("2", [systools_relup_mod, systools_relup_extra])),
    write(filename:join(Ebin2, "relapp.appup"),
          {"2",
           [{"1", [{update, systools_relup_mod, {advanced, extra}},
                   {add_module, systools_relup_extra}]}],
           [{"1", [{delete_module, systools_relup_extra},
                   {update, systools_relup_mod, {advanced, extra}}]}]}),
    Rel = fun(Vsn) ->
        {release, {"relprobe", Vsn}, {erts, Erts},
         [{kernel, Kernel}, {stdlib, Stdlib}, {sasl, Sasl}, {relapp, Vsn}]}
    end,
    To = filename:join(Root, "relprobe-2"),
    From = filename:join(Root, "relprobe-1"),
    write(To ++ ".rel", Rel("2")),
    write(From ++ ".rel", Rel("1")),
    Paths = [Ebin1, Ebin2, filename:join(Root, "relapp-*/ebin")],
    Result = systools:make_relup(To, [From], [From],
                                 [{path, Paths}, {outdir, Root}, silent]),
    case Result of
        {ok, Relup, systools_relup, Warnings} ->
            line("warnings", Warnings),
            line("relup", Relup),
            line("relup_digest", erlang:md5(term_to_binary(Relup)));
        Other ->
            line("make_relup", Other)
    end,
    line("missing_from", catch_error(fun() ->
        systools:make_relup(To, [filename:join(Root, "absent")], [From],
                            [{path, Paths}, {outdir, Root}, silent]) end)),
    halt(0).

catch_error(Fun) ->
    try Fun() catch C:E -> {C, E} end.
