-module(native_app_env_facade_probe).

-export([run/0]).

run() ->
    ok = application:set_env(kernel, dreamvm_native_pool_size, 4),
    4 = native_app_env_facade:pool_size(),
    ok = application:set_env(kernel, dreamvm_native_pool_size, 8),
    8 = native_app_env_facade:pool_size(),
    ok = application:unset_env(kernel, dreamvm_native_pool_size),
    undefined = native_app_env_facade:pool_size(),
    ok = application:set_env(kernel, dreamvm_native_pool_size, not_an_integer),
    bad_config = native_app_env_facade:pool_size(),
    pass.
