%% A module whose `on_load` refuses every load. Pinned OTP 29: `code:ensure_loaded/1`
%% answers `{error, on_load_failure}` and a call to it raises `undef`.
-module(on_load_refused).
-on_load(init/0).
-export([init/0, hello/0]).

init() -> {error, refused}.

hello() -> world.
