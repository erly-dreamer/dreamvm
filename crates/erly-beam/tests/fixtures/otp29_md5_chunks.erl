-module(otp29_md5_chunks).

-export([make/0]).

-record #point{x = 0, y = 0}.

-export_record([point]).

make() ->
    #point{x = 1, y = 2}.
