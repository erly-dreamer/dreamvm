-module(dependency_probe).

-export([probe/0]).

probe() ->
    AppFile = code:where_is_file("dependency_probe.app"),
    true = lists:suffix(
        "/dependency_probe-2.0.0/ebin/dependency_probe.app",
        AppFile
    ),
    ok = application:load(dependency_probe),
    {ok, "Bundled dependency probe"} =
        application:get_key(dependency_probe, description),
    Priv = code:priv_dir(dependency_probe),
    true = lists:suffix("/dependency_probe-2.0.0/priv", Priv),
    {ok, <<"dependency payload from the executable\n">>} =
        file:read_file(Priv ++ "/message.txt"),
    dependency_probe.
