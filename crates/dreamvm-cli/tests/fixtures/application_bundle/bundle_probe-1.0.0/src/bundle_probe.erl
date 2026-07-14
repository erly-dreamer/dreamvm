-module(bundle_probe).

-export([ping/0, probe/0]).

ping() ->
    pong.

probe() ->
    AppFile = code:where_is_file("bundle_probe.app"),
    true = lists:suffix("/bundle_probe-1.0.0/ebin/bundle_probe.app", AppFile),
    ok = application:load(bundle_probe),
    {ok, "Bundled application probe"} =
        application:get_key(bundle_probe, description),
    Priv = code:priv_dir(bundle_probe),
    true = lists:suffix("/bundle_probe-1.0.0/priv", Priv),
    {ok, <<"payload from the executable\n">>} =
        file:read_file(Priv ++ "/message.txt"),
    {ok, ["message.txt", "templates"]} =
        sorted_list_dir(fun file:list_dir/1, Priv),
    {ok, ["welcome.txt"]} =
        sorted_list_dir(fun prim_file:list_dir/1, Priv ++ "/templates"),
    {ok, ["welcome.txt"]} =
        sorted_list_dir(fun file:list_dir_all/1, Priv ++ "/templates"),
    {ok, ["welcome.txt"]} =
        sorted_list_dir(fun prim_file:list_dir_all/1, Priv ++ "/templates"),
    {error, enotdir} = file:list_dir(Priv ++ "/message.txt"),
    {error, enoent} = prim_file:list_dir(Priv ++ "/missing"),
    Templates = Priv ++ "/templates",
    Welcome = Templates ++ "/welcome.txt",
    ExcludedSource = filename:dirname(Priv) ++ "/src/bundle_probe.erl",
    {ok, <<"hello from nested priv\n">>} = file:read_file(Welcome),
    WelcomeInfo = archive_info(23, regular, 8#100644),
    {ok, WelcomeInfo} =
        file:read_file_info(Welcome, [{time, universal}]),
    {ok, WelcomeInfo} =
        file:read_link_info(Welcome, [{time, universal}]),
    {ok, WelcomeInfo} = erl_prim_loader:read_file_info(Welcome),
    TemplatesInfo = archive_info(0, directory, 8#40755),
    {ok, TemplatesInfo} =
        prim_file:read_file_info(Templates, [{time, posix}]),
    {ok, TemplatesInfo} =
        prim_file:read_link_info(Templates, [{time, posix}]),
    true = filelib:is_file(Welcome),
    true = filelib:is_regular(Welcome),
    false = filelib:is_dir(Welcome),
    true = filelib:is_file(Templates),
    false = filelib:is_regular(Templates),
    true = filelib:is_dir(Templates),
    23 = filelib:file_size(Welcome),
    {error, enoent} = file:read_file_info(Priv ++ "/missing"),
    error = erl_prim_loader:read_file_info(Priv ++ "/missing"),
    {error, enoent} = prim_file:read_file_info(ExcludedSource),
    false = filelib:is_file(ExcludedSource),
    {error, enoent} = file:read_file(ExcludedSource),
    {bundle_probe, dependency_probe:probe()}.

sorted_list_dir(ListDir, Path) ->
    case ListDir(Path) of
        {ok, Names} -> {ok, lists:sort(Names)};
        Error -> Error
    end.

archive_info(Size, Type, Mode) ->
    {file_info, Size, Type, read,
     undefined, undefined, undefined,
     Mode, 1, 0, 0, 0, 0, 0}.
