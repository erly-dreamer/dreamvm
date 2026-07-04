%% Cross-module native records (OTP 29) -- the DEFINING module.
%%
%% Defines an EXPORTED record (`vec`) and an UNEXPORTED record (`secret`).
%% The companion module `xrec_user` constructs and reads `#xrec_defs:vec{}`
%% via the external `#Module:Name{}` form -- the cross-module residual DREAM
%% closes in v0.7. `secret` is unexported so an external create of it from
%% another module raises `{badrecord, {xrec_defs, secret}}` (OTP
%% `erl_create_native_record`: entry found but `is_exported == false`).
%%
%% Compiled with the mise-pinned OTP 29 erlc; every export returns a plain
%% term so results byte-match the OTP 29 oracle across the VM boundary.
-module(xrec_defs).
-export([make_local/2, read_x/1, read_y/1, read_z/1, local_secret/0]).

-export_record([vec]).
-record #vec{x=0, y=0, z=100}.

%% Unexported: reachable from THIS module (local access), never via an
%% external `#xrec_defs:secret{}` create in another module.
-record #secret{a=1}.

%% A instance created locally; xrec_user hands B-created instances here too.
make_local(X, Y) -> #?MODULE:vec{x=X, y=Y}.

read_x(R) -> R#?MODULE:vec.x.
read_y(R) -> R#?MODULE:vec.y.
read_z(R) -> R#?MODULE:vec.z.

%% Local (same-module) access to the unexported record works.
local_secret() ->
    R = #secret{a=5},
    R#secret.a.
