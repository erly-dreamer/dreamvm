%% Conversion-BIF differential oracle fixture.
%%
%% Drives the identity-term <-> charlist conversion BIFs end-to-end through
%% the interpreter and returns OTP-canonical results. The caller
%% (crates/dreamvm/tests/conv_bif_oracle.rs) loads this module, runs each
%% function via Vm::run_scheduled, and asserts DREAM's output matches the
%% value documented here and verified against OTP 29.0.1.
%%
%% The discipline under test is the OTP "dense channel number" rule
%% (erl_node_container_utils.h dist_entry_channel_no): for a term that
%% belongs to the local node the printed channel number is 0; for a remote
%% node it is the atom-table index of the node-name atom (atom_val(sysname)).
%%
%% This fixture only exercises LOCAL terms (self(), make_ref(), and the
%% canonical "<0...>" / "#Ref<0...>" / "#Port<0...>" forms), because the
%% remote-channel value is an internal, per-VM-instance atom index that is
%% NOT portable across VM instances -- and OTP itself raises badarg for
%% list_to_pid("<1.2.3>") when no dist entry exists at channel 1
%% (bif.c list_to_pid_1 -> erts_channel_no_to_dist_entry returns NULL).
%% The remote dense-index discipline is proven by the process-BIF unit tests,
%% including rejection of an interned-but-disconnected node and preservation
%% of a connected peer's exact handshake creation. A self-contained .beam
%% cannot construct a remote term without a live peer.
%%
%% OTP canonical values verified against OTP 29.0.1 via:
%%
%%   erl -noshell -eval \
%%     'P=self(),io:format("~ts~n",[pid_to_list(P)]),halt(0).'
%%   % <0.10.0>            (channel is 0 for the local node)
%%
%%   erl -noshell -eval \
%%     'io:format("~ts~n",[pid_to_list(list_to_pid("<0.42.0>"))]),halt(0).'
%%   % <0.42.0>
%%
%%   erl -noshell -eval \
%%     'io:format("~ts~n",[ref_to_list(list_to_ref("#Ref<0.1.0.3>"))]),halt(0).'
%%   % #Ref<0.1.0.3>
%%
%%   erl -noshell -eval \
%%     'io:format("~ts~n",[port_to_list(list_to_port("#Port<0.5>"))]),halt(0).'
%%   % #Port<0.5>
%%
%%   erl -noshell -eval \
%%     'R=make_ref(),io:format("~p~n",[list_to_ref(ref_to_list(R)) =:= R]),halt(0).'
%%   % true
%%
%% ADR 0008: real .beam fixture; OTP differential oracle.
%% OTP source: erts/emulator/beam/bif.c (pid_to_list_1, list_to_pid_1,
%%   list_to_ref_1, list_to_port_1), erl_node_container_utils.h
%%   (dist_entry_channel_no).
%% OTP version: 29.0.1
-module(conv_bif_oracle).
-export([
    pid_to_list_self_channel/0,
    pid_roundtrip_canonical/0,
    ref_roundtrip_canonical/0,
    port_roundtrip_canonical/0,
    ref_roundtrip_make_ref/0,
    pid_roundtrip_self/0,
    strict_identity_inputs/0,
    strict_local_ref_semantics/0
]).

%% pid_to_list(self()) prints the local channel as 0: "<0.Id.Serial>".
%% We return the charlist; the test asserts it begins with "<0." (the dense
%% local channel number is exactly 0, per OTP dist_entry_channel_no).
%% OTP 29.0.1: e.g. "<0.10.0>".
pid_to_list_self_channel() ->
    pid_to_list(self()).

%% list_to_pid then pid_to_list on the canonical local form round-trips
%% byte-for-byte. OTP 29.0.1: "<0.42.0>".
pid_roundtrip_canonical() ->
    pid_to_list(list_to_pid("<0.42.0>")).

%% list_to_ref then ref_to_list on the canonical local form round-trips
%% byte-for-byte. The middle printed word is the internal word-one scheduler
%% field; zero keeps the oracle valid under every +S total, including DREAM's
%% one-scheduler synchronous fixture runner. OTP 29.0.1: "#Ref<0.1.0.3>".
ref_roundtrip_canonical() ->
    ref_to_list(list_to_ref("#Ref<0.1.0.3>")).

%% list_to_port then port_to_list on the canonical local form round-trips
%% byte-for-byte. OTP 29.0.1: "#Port<0.5>".
port_roundtrip_canonical() ->
    port_to_list(list_to_port("#Port<0.5>")).

%% A live local ref survives ref_to_list -> list_to_ref unchanged.
%% OTP 29.0.1: true.
ref_roundtrip_make_ref() ->
    R = make_ref(),
    list_to_ref(ref_to_list(R)) =:= R.

%% A live local pid survives pid_to_list -> list_to_pid unchanged.
%% OTP 29.0.1: true.
pid_roundtrip_self() ->
    P = self(),
    list_to_pid(pid_to_list(P)) =:= P.

%% OTP's text-to-identity BIFs call intlist_to_buf: binaries, non-byte
%% integers, improper lists, and inputs beyond each fixed C buffer are badarg.
strict_identity_inputs() ->
    pid_badarg(<<"<0.1.0>">>)
        andalso port_badarg(<<"#Port<0.1>">>)
        andalso ref_badarg(<<"#Ref<0.3.0.1>">>)
        andalso pid_badarg([256])
        andalso port_badarg([256])
        andalso ref_badarg([256])
        andalso pid_badarg([60 | 0])
        andalso port_badarg([35 | 0])
        andalso ref_badarg([35 | 0])
        andalso pid_badarg("<0." ++ lists:duplicate(64, $0) ++ ".0>")
        andalso port_badarg("#Port<0." ++ lists:duplicate(38, $0) ++ ">")
        andalso ref_badarg("#Ref<0." ++ lists:duplicate(71, $0) ++ ".0.1>").

%% Pin OTP's local-reference shape, bound, marker precedence, and ordinary
%% fallback behavior through real bytecode. The scheduler bound is derived at
%% runtime so this remains valid under both OTP and DREAM's configured +S.
strict_local_ref_semantics() ->
    Schedulers = erlang:system_info(schedulers),
    Scheduler = integer_to_list(Schedulers),
    AboveScheduler = integer_to_list(Schedulers + 1),
    ValidSchedulerRef = "#Ref<0.0." ++ Scheduler ++ ".1>",
    InvalidSchedulerRef = "#Ref<0.0." ++ AboveScheduler ++ ".1>",
    ref_badarg("#Ref<0.1>")
        andalso ref_badarg("#Ref<0.2.1>")
        andalso ref_badarg("#Ref<0.4.3.2.1>")
        andalso ref_badarg("#Ref<0.6.5.4.3.2.1>")
        andalso ref_to_list(list_to_ref("#Ref<0.5.4.3.0.1>"))
            =:= "#Ref<0.3.0.1>"
        andalso ref_to_list(list_to_ref(ValidSchedulerRef)) =:= ValidSchedulerRef
        andalso ref_badarg(InvalidSchedulerRef)
        andalso ref_to_list(list_to_ref("#Ref<0.3.65536.1>"))
            =:= "#Ref<0.3.65536.1>"
        andalso ref_to_list(list_to_ref("#Ref<0.3.131072.1>"))
            =:= "#Ref<0.3.131072.1>"
        andalso ref_to_list(list_to_ref("#Ref<0.5.4.3.131072.1>"))
            =:= "#Ref<0.3.131072.1>"
        andalso ref_to_list(list_to_ref("#Ref<0.0.67.3.196608.1>"))
            =:= "#Ref<0.0.67.3.196608.1>"
        andalso ref_badarg("#Ref<0.0.68.3.196608.1>").

pid_badarg(Text) ->
    try list_to_pid(Text) of
        _ -> false
    catch
        error:badarg -> true
    end.

port_badarg(Text) ->
    try list_to_port(Text) of
        _ -> false
    catch
        error:badarg -> true
    end.

ref_badarg(Text) ->
    try list_to_ref(Text) of
        _ -> false
    catch
        error:badarg -> true
    end.
