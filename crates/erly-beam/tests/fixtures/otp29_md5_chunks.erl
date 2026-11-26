%% Fixture for the OTP 29 significant-chunk inventory (Recs + DbgB) and
%% the module_md5 digest computed over it.
%%
%% The committed beam was compiled with OTP 29 (compiler 10.0.1) using
%% the options recorded in its CInf chunk. `+beam_debug_info` is what
%% preserves the DbgB chunk -- a default `erlc` invocation drops it:
%%   erlc +debug_info +beam_debug_info +no_copt +no_bsm_opt +no_bool_opt \
%%     +no_share_opt +no_recv_opt +no_ssa_opt +no_throw_opt \
%%     -o tests/fixtures tests/fixtures/otp29_md5_chunks.erl
-module(otp29_md5_chunks).

-export([make/0]).

-record #point{x = 0, y = 0}.

-export_record([point]).

make() ->
    #point{x = 1, y = 2}.
