%% Exercises: put_record (OTP 29+ native-record construction opcode 189).
%%
%% OTP source: erts/emulator/beam/erl_record.c
%%   erl_create_local_native_record / erl_update_native_record
%% Semantics: create (Src=nil) or update (Src=register) a native record.
%%
%% Compiled with OTP 29.0.1.  The OTP 29+ compiler emits `put_record` for
%% native-record literals and update expressions when the module uses the
%% `-record #name{fields}` syntax.
%%
%% DREAM stubs opcode 189 as always raising error:{badrecord, Id}.
%% The fixture is loaded to verify that modules containing `put_record`
%% ops are accepted by the loader and lowerer without UnsupportedOpcode.
-module(put_record_test).
-export([make/2, update/3, fields/2, roundtrip/4, is_point/2]).

%% A local (unexported) native record.
-record #point{x=0, y=0}.

%% make/2 -- constructs a fresh native record.
%% Emits: put_record {f,0}, {atom,point}, nil, {x,0}, ...
make(X, Y) ->
    #point{x=X, y=Y}.

%% update/3 -- copies-and-updates an existing native record.
%% Emits: put_record {f,0}, {atom,point}, {x,0}, {x,0}, ...
update(P, X, Y) ->
    P#point{x=X, y=Y}.

%% The harness cannot pass a native record across the call boundary, so these
%% entry points build and take apart the records inside the module.
fields(X, Y) ->
    #point{x = A, y = B} = make(X, Y),
    {A, B}.

roundtrip(X, Y, X2, Y2) ->
    #point{x = A, y = B} = update(make(X, Y), X2, Y2),
    {A, B}.

is_point(X, Y) ->
    is_record(make(X, Y), point).
