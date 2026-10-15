%% The compiler writes a whole-file gzip stream through file:write_file/3.
-module(compressed_loader).
-compile(compressed).
-export([run/0]).
run() -> 120.
