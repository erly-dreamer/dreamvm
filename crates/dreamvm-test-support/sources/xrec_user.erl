%% Cross-module native records (OTP 29) -- the USING module.
%%
%% Constructs and reads `xrec_defs`'s EXPORTED record via the external
%% `#xrec_defs:vec{}` form -- exercising DREAM's cross-module record-definition
%% resolution (the defining module's `RecordDef` is looked up through the loaded
%% module table). The `z=100` default is filled from `xrec_defs`'s definition at
%% runtime, proving the foreign definition -- not just the instance -- is
%% consulted on create.
%%
%% Also covers native-record `term_to_binary` / `binary_to_term` (RECORD_EXT,
%% tag 67) and the cross-module error shapes. Compiled with the mise-pinned
%% OTP 29 erlc.
-module(xrec_user).
-export([make_ext/2, roundtrip/2, read_ext_x/1,
         to_bin/2, from_bin/1, from_bin_fields/1,
         create_unexported/0, create_badfield/0]).

%% Create a foreign exported record; read its fields (incl. the foreign
%% z=100 default). OTP: make_ext(5, 6) => {5, 6, 100}.
make_ext(X, Y) ->
    R = #xrec_defs:vec{x=X, y=Y},
    {R#xrec_defs:vec.x, R#xrec_defs:vec.y, R#xrec_defs:vec.z}.

%% B creates the record externally, hands the instance to A to read (the
%% instance flows cross-module). OTP: roundtrip(7, 8) => {7, 8, 100}.
roundtrip(X, Y) ->
    R = #xrec_defs:vec{x=X, y=Y},
    {xrec_defs:read_x(R), xrec_defs:read_y(R), xrec_defs:read_z(R)}.

read_ext_x(R) -> R#xrec_defs:vec.x.

%% term_to_binary of a native record -> RECORD_EXT bytes.
to_bin(X, Y) -> term_to_binary(#xrec_defs:vec{x=X, y=Y}).

%% binary_to_term of RECORD_EXT bytes -> a native record (self-describing;
%% no reference to the defining module's loaded definition needed).
from_bin(B) -> binary_to_term(B).

from_bin_fields(B) ->
    R = binary_to_term(B),
    {R#xrec_defs:vec.x, R#xrec_defs:vec.y, R#xrec_defs:vec.z}.

%% External create of an UNEXPORTED foreign record.
%% OTP: {badrecord, {xrec_defs, secret}}.
create_unexported() ->
    try #xrec_defs:secret{a=9} of _ -> ok catch error:E -> E end.

%% External create naming a field the foreign record does not have.
%% OTP: {badfield, {{xrec_defs, vec}, nope}}.
create_badfield() ->
    try #xrec_defs:vec{nope=1} of _ -> ok catch error:E -> E end.
