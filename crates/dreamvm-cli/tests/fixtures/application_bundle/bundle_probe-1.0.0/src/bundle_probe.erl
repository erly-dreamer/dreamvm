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
    {bundle_probe, dependency_probe:probe()}.
