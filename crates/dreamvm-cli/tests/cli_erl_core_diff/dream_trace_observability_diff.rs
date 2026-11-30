//! Differential test for the BEAM *observability* surface -- `seq_trace`,
//! `erlang:system_monitor/0,1,2`, `erlang:system_profile/0,2`, and
//! `erlang:trace_delivered/1` -- run end-to-end through the `dreamvm` binary
//! against OTP-29's own `escript`.
//!
//! These BIFs power `recon` / `observer` / `dbg` / OpenTelemetry-style tooling.
//! The settings round-trip is the contract those tools depend on: when they set
//! a monitor / profiler and read it back (or read the *previous* settings the
//! set call returns), the term must be byte-identical to C BEAM's, because the
//! tool pattern-matches on it. This battery pins DREAM's stdout to OTP's, line
//! for line, per probe.
//!
//! ## What it covers (and the DREAM bugs it guards)
//!
//! - **`system_monitor/2` settings canonicalisation.** OTP rebuilds the option
//!   list in a FIXED order (`system_monitor_make_list`, `erl_bif_trace.c`):
//!   `[busy_dist_port, busy_port, {large_heap, _}, {long_schedule, _},
//!   {long_gc, _}, {long_message_queue, _}]` -- it does NOT echo the caller's
//!   list verbatim. It also CLAMPS thresholds (`term_to_limit`): `large_heap`
//!   to a minimum of `16384` words, `long_gc` / `long_schedule` to a minimum of
//!   `1`. The atom `false` as a threshold value REMOVES that option. An option
//!   the parser does not recognise raises `badarg` and leaves the prior monitor
//!   untouched. DREAM used to store the caller's list verbatim, so the order,
//!   the clamps, the `false`-removal, and the bad-option rejection all diverged.
//! - **`system_profile/2` settings canonicalisation.** OTP's
//!   `system_profile_get` rebuilds the activity list in the FIXED order
//!   `[exclusive, scheduler, runnable_procs, runnable_ports]` and reports ONLY
//!   the four activity flags -- the timestamp options (`timestamp` /
//!   `monotonic_timestamp` / `strict_monotonic_timestamp`) set the internal
//!   ts-type but are NOT echoed in the read-back. An empty option list CLEARS
//!   the profiler (`list == NIL` arm of `system_profile_2`); an unrecognised
//!   option raises `badarg`. DREAM stored the caller's list verbatim.
//! - **`seq_trace:reset_trace/0`** (which calls
//!   `erlang:system_flag(reset_seq_trace, true)`): OTP clears every process's
//!   seq_trace token and returns `true`. DREAM's `system_flag/2` did not handle
//!   `reset_seq_trace`, so `reset_trace/0` crashed with `badarg`.
//! - **`seq_trace` token set/get round-trip + the system-tracer registry**:
//!   the label/serial/flag prior-value contract and `set/get_system_tracer/0`.
//! - **`trace_delivered/1`** (`all` and a concrete pid): delivers a
//!   `{trace_delivered, Tracee, Ref}` message.
//!
//! Each probe collapses to a stable, value-free token (no pids / refs /
//! timestamps), so the comparison is on BEHAVIOUR.
//!
//! Skips when the mise-pinned OTP is not installed (CI without `mise install`).

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;
use support::{TempFile, executable_tempfile};

/// Probe script body. `clean/1` strips the monitor / profiler pid from the
/// settings tuple so the comparison is on the OPTION LIST -- the part that is
/// canonicalised and the part tools pattern-match.
const PROBE_BODY: &str = r#"
    %% Keep complete terms on one line for the key=value verdict filter.
    Pr = fun(K, V) -> io:format("~s=~0p~n", [K, V]) end,
    Clean = fun({_Pid, Opts}) -> {pid, Opts}; (X) -> X end,

    %% ===== system_monitor: canonical order + clamps + removal + badarg =====
    Pr("sm_init", erlang:system_monitor()),
    SmOld = erlang:system_monitor(self(),
        [{long_gc, 100}, {large_heap, 1000}, busy_port, busy_dist_port]),
    Pr("sm_set_prior", SmOld),
    %% Canonical read-back: sorted order, large_heap clamped to 16384.
    Pr("sm_get", Clean(erlang:system_monitor())),
    %% set returns the PREVIOUS (already-canonicalised) settings.
    SmOld2 = erlang:system_monitor(self(), [{long_schedule, 50}]),
    Pr("sm_replace_prior", Clean(SmOld2)),
    Pr("sm_get2", Clean(erlang:system_monitor())),
    SmCleared = erlang:system_monitor(undefined),
    Pr("sm_clear_prior", Clean(SmCleared)),
    Pr("sm_after_clear", erlang:system_monitor()),
    %% large_heap clamp boundary: below 16384 -> 16384, above -> kept.
    erlang:system_monitor(self(), [{large_heap, 4096}]),
    Pr("sm_lh_4096", Clean(erlang:system_monitor())),
    erlang:system_monitor(self(), [{large_heap, 20000}]),
    Pr("sm_lh_20000", Clean(erlang:system_monitor())),
    erlang:system_monitor(undefined),
    %% long_gc minimum is 1: {long_gc, 0} -> {long_gc, 1}.
    erlang:system_monitor(self(), [{long_gc, 0}]),
    Pr("sm_long_gc_0", Clean(erlang:system_monitor())),
    erlang:system_monitor(undefined),
    %% {large_heap, false} REMOVES the option -> empty list.
    erlang:system_monitor(self(), [{large_heap, false}]),
    Pr("sm_lh_false_get", Clean(erlang:system_monitor())),
    erlang:system_monitor(undefined),
    %% An unrecognised option is badarg and leaves the prior monitor untouched.
    Pr("sm_unknown",
       try erlang:system_monitor(self(), [bogus]) catch Cm:Em -> {Cm, Em} end),
    Pr("sm_after_unknown", erlang:system_monitor()),

    %% A custom PID-tracer session updates one monitor option at a time.
    Session = trace:session_create(custom_monitor_probe, self(), []),
    Pr("custom_initial", erts_internal:system_monitor(Session)),
    Pr("custom_gc_set", trace:system(Session, long_gc, 7)),
    Pr("custom_gc_get", Clean(erts_internal:system_monitor(Session))),
    Pr("custom_busy_set", trace:system(Session, busy_port, true)),
    Pr("custom_both_get", Clean(erts_internal:system_monitor(Session))),
    Pr("custom_gc_clear", trace:system(Session, long_gc, false)),
    Pr("custom_busy_get", Clean(erts_internal:system_monitor(Session))),
    Pr("custom_destroy", trace:session_destroy(Session)),

    %% ===== system_profile: canonical order, ts dropped, empty clears, badarg =====
    Pr("sp_init", erlang:system_profile()),
    SpOld = erlang:system_profile(self(),
        [runnable_procs, scheduler, runnable_ports, exclusive, timestamp]),
    Pr("sp_set_prior", SpOld),
    %% Canonical read-back: fixed order, timestamp option NOT echoed.
    Pr("sp_get", Clean(erlang:system_profile())),
    %% Empty option list CLEARS the profiler (returns prior, then undefined).
    SpEmptyPrior = erlang:system_profile(self(), []),
    Pr("sp_set_empty_prior", Clean(SpEmptyPrior)),
    Pr("sp_after_empty", erlang:system_profile()),
    %% Unrecognised option -> badarg, profiler unchanged (still cleared).
    Pr("sp_unknown",
       try erlang:system_profile(self(), [bogus_opt]) catch Cp:Ep -> {Cp, Ep} end),
    Pr("sp_after_unknown", erlang:system_profile()),
    %% A live local Port is a valid receiver, with the same prior-settings
    %% terminal and canonical read-back as a process receiver.
    ProfilePort = erlang:open_port({spawn_executable, "/bin/cat"}, [binary]),
    Pr("sp_port_prior", erlang:system_profile(ProfilePort, [runnable_procs])),
    Pr("sp_port_get",
       case erlang:system_profile() of
           {ProfilePort, Opts} -> {port, Opts};
           OtherProfile -> OtherProfile
       end),
    erlang:system_profile(undefined, []),
    erlang:port_close(ProfilePort),

    %% The timestamp is captured at the runnable edge; compare its semantic
    %% shape rather than the clock value or nondeterministic extra edges.
    erlang:system_profile(self(), [runnable_procs, monotonic_timestamp]),
    ProfileChild = spawn(fun() -> receive after 5 -> ok end end),
    %% Runnable events arrive asynchronously through OTP's system message
    %% queue. Select the exact child edge without consuming unrelated traffic.
    ProfileChildActive = receive
        {profile, ProfileChild, active, _, ChildStamp} -> is_integer(ChildStamp)
    after 1000 -> false
    end,
    Pr("sp_child_active", ProfileChildActive),
    erlang:system_profile(undefined, []),

    %% An immediate ram_file_drv callback brackets the port with active and
    %% inactive. `exclusive` brackets that callback with caller transitions.
    RamProfilePort = erlang:open_port({spawn, "ram_file_drv"}, [binary]),
    RamProfileParent = self(),
    RamProfileCollector = spawn(fun() ->
        Gather = fun G(Acc) ->
            receive
                {fetch, From} -> From ! {ram_profile_events, lists:reverse(Acc)};
                {profile, Who, Activity, _Where, _Stamp}
                  when Who =:= RamProfileParent; Who =:= RamProfilePort ->
                    G([{Who, Activity} | Acc]);
                _ -> G(Acc)
            end
        end,
        Gather([])
    end),
    erlang:system_profile(RamProfileCollector,
        [runnable_procs, runnable_ports, exclusive, monotonic_timestamp]),
    erlang:port_command(RamProfilePort, <<1, 0, 0, 0, 3>>),
    RamReply = receive
        {RamProfilePort, {data, Bytes}} -> Bytes
    after 1000 -> timeout
    end,
    timer:sleep(30),
    RamProfileCollector ! {fetch, self()},
    RamProfileEvents = receive
        {ram_profile_events, Events} -> Events
    after 1000 -> []
    end,
    RamExpected = [{RamProfileParent, inactive},
                   {RamProfilePort, active},
                   {RamProfilePort, inactive},
                   {RamProfileParent, active}],
    HasRamOrder = fun F([]) -> false;
                      F([_ | Rest] = Events) ->
                          lists:prefix(RamExpected, Events) orelse F(Rest)
                  end,
    Pr("sp_ram_reply", RamReply),
    Pr("sp_ram_exclusive_order", HasRamOrder(RamProfileEvents)),
    erlang:system_profile(undefined, []),
    erlang:port_close(RamProfilePort),

    %% prim_inet adds the linked-driver control magic to GETTYPE (15).
    %% Even the unopened descriptor's error reply is one driver callback.
    InetProfilePort = erlang:open_port({spawn_driver, "tcp_inet"}, [binary]),
    erlang:system_profile(self(), [runnable_ports, monotonic_timestamp]),
    InetProfileReply = erlang:port_control(InetProfilePort, 16#03f1a30f, []),
    InetDrain = fun F(0, Acc) -> lists:reverse(Acc);
                   F(N, Acc) ->
                       receive
                           {profile, InetProfilePort, Activity, 0, _Stamp} ->
                               F(N - 1, [Activity | Acc])
                       after 30 -> lists:reverse(Acc)
                       end
                end,
    InetProfileEdges = InetDrain(4, []),
    erlang:system_profile(undefined, []),
    Pr("sp_inet_reply", InetProfileReply),
    Pr("sp_inet_edges", InetProfileEdges),
    erlang:port_close(InetProfilePort),

    %% trace_ip_drv's $p callback retains a binary reply and records the
    %% same immediate active/inactive pair after successful reply admission.
    IpProfilePort = (dbg:trace_port(ip, 0))(),
    erlang:system_profile(self(), [runnable_ports, monotonic_timestamp]),
    IpProfileReply = erlang:port_control(IpProfilePort, $p, []),
    IpDrain = fun F(0, Acc) -> lists:reverse(Acc);
                 F(N, Acc) ->
                     receive
                         {profile, IpProfilePort, Activity, 0, _Stamp} ->
                             F(N - 1, [Activity | Acc])
                     after 30 -> lists:reverse(Acc)
                     end
              end,
    IpProfileEdges = IpDrain(4, []),
    erlang:system_profile(undefined, []),
    Pr("sp_ip_reply_shape", case IpProfileReply of <<0, _:16>> -> true;
                                               _ -> false end),
    Pr("sp_ip_edges", IpProfileEdges),
    erlang:system_profile(self(), [runnable_ports, monotonic_timestamp]),
    IpRawCommand = erlang:port_command(IpProfilePort, <<1>>),
    IpEtfCommand = erlang:port_command(IpProfilePort, <<131,97,1>>),
    IpCommandEdges = IpDrain(4, []),
    erlang:system_profile(undefined, []),
    Pr("sp_ip_command_returns", {IpRawCommand, IpEtfCommand}),
    Pr("sp_ip_command_edges", IpCommandEdges),
    erlang:system_profile(self(), [runnable_ports, monotonic_timestamp]),
    IpBangReturn = (IpProfilePort ! {self(), {command, <<1>>}}),
    IpBangEdges = IpDrain(2, []),
    erlang:system_profile(undefined, []),
    Pr("sp_ip_bang_return", IpBangReturn =:= {self(), {command, <<1>>}}),
    Pr("sp_ip_bang_edges", IpBangEdges),
    erlang:port_close(IpProfilePort),

    %% BIND and LISTEN carry a saved reply across their admitted host syscall.
    %% Private parser errors are still immediate linked-driver callbacks.
    BindProfilePort = erlang:open_port({spawn_driver, "tcp_inet"}, [binary]),
    erlang:system_profile(self(), [runnable_ports, monotonic_timestamp]),
    BadBind = erlang:port_control(BindProfilePort, 16#03f1a306, []),
    BadListen = erlang:port_control(BindProfilePort, 16#03f1a31b, []),
    OpenReply = erlang:port_control(BindProfilePort, 16#03f1a301, [1,1,1]),
    BindReply = erlang:port_control(BindProfilePort, 16#03f1a306, [3,0,0]),
    ListenReply = erlang:port_control(BindProfilePort, 16#03f1a31b, [0,5]),
    BindDrain = fun F(0, Acc) -> lists:reverse(Acc);
                    F(N, Acc) ->
                        receive
                            {profile, BindProfilePort, Activity, 0, _Stamp} ->
                                F(N - 1, [Activity | Acc])
                        after 30 -> lists:reverse(Acc)
                        end
                end,
    BindEdges = BindDrain(10, []),
    erlang:system_profile(undefined, []),
    Pr("sp_bind_listen_reply_shape",
       BadBind =:= [0 | "einval"] andalso
       BadListen =:= [0 | "exbadport"] andalso
       OpenReply =:= [1] andalso
       (case BindReply of [1, _, _] -> true; _ -> false end) andalso
       ListenReply =:= [1]),
    Pr("sp_bind_listen_edges", BindEdges),
    erlang:port_close(BindProfilePort),

    %% Both direct and bang ownership transfer enter an immediate Port
    %% callback. The bang form also acknowledges its old owner.
    ConnectProfilePort = erlang:open_port({spawn, "ram_file_drv"}, [binary]),
    erlang:system_profile(self(), [runnable_ports, monotonic_timestamp]),
    DirectConnect = erlang:port_connect(ConnectProfilePort, self()),
    BangConnect = (ConnectProfilePort ! {self(), {connect, self()}}),
    ConnectDrain = fun F(0, Acc) -> lists:reverse(Acc);
                       F(N, Acc) ->
                           receive
                               {profile, ConnectProfilePort, Activity, 0, _Stamp} ->
                                   F(N - 1, [Activity | Acc])
                           after 30 -> lists:reverse(Acc)
                           end
                   end,
    ConnectEdges = ConnectDrain(4, []),
    ConnectedAck = receive {ConnectProfilePort, connected} -> true
                   after 30 -> false end,
    erlang:system_profile(undefined, []),
    Pr("sp_connect_returns", {DirectConnect,
        BangConnect =:= {self(), {connect, self()}}, ConnectedAck}),
    Pr("sp_connect_edges", ConnectEdges),
    erlang:port_close(ConnectProfilePort),

    %% Every live port-info callback enters the driver, including a private
    %% invalid Item that returns badarg.
    InfoProfilePort = erlang:open_port({spawn, "ram_file_drv"}, [binary]),
    erlang:system_profile(self(), [runnable_ports, monotonic_timestamp]),
    InfoAll = erlang:port_info(InfoProfilePort),
    InfoConnected = erlang:port_info(InfoProfilePort, connected),
    InfoUnknown = erts_internal:port_info(InfoProfilePort, dream_unknown_info_item),
    InfoNonatom = erts_internal:port_info(InfoProfilePort, 0),
    InfoDrain = fun F(0, Acc) -> lists:reverse(Acc);
                    F(N, Acc) ->
                        receive
                            {profile, InfoProfilePort, Activity, 0, _Stamp} ->
                                F(N - 1, [Activity | Acc])
                        after 100 -> lists:reverse(Acc)
                        end
                end,
    InfoEdges = InfoDrain(8, []),
    erlang:system_profile(undefined, []),
    Pr("sp_info_returns", {is_list(InfoAll),
        InfoConnected =:= {connected, self()},
        InfoUnknown =:= badarg, InfoNonatom =:= badarg}),
    Pr("sp_info_edges", [case Edge of active -> a; inactive -> i end
                          || Edge <- InfoEdges]),
    erlang:port_close(InfoProfilePort),

    %% Only the first owner unlink enters the driver callback. An idempotent
    %% second unlink returns true without another runnable-port pair.
    UnlinkProfilePort = erlang:open_port({spawn, "ram_file_drv"}, [binary]),
    erlang:system_profile(self(), [runnable_ports, monotonic_timestamp]),
    FirstUnlink = erlang:unlink(UnlinkProfilePort),
    SecondUnlink = erlang:unlink(UnlinkProfilePort),
    UnlinkDrain = fun F(0, Acc) -> lists:reverse(Acc);
                      F(N, Acc) ->
                          receive
                              {profile, UnlinkProfilePort, Activity, 0, _Stamp} ->
                                  F(N - 1, [Activity | Acc])
                          after 100 -> lists:reverse(Acc)
                          end
                  end,
    UnlinkEdges = UnlinkDrain(2, []),
    erlang:system_profile(undefined, []),
    Pr("sp_unlink_returns", {FirstUnlink, SecondUnlink}),
    Pr("sp_unlink_edges", UnlinkEdges),
    erlang:port_close(UnlinkProfilePort),

    %% Explicit close, bang close, and exit(Port, Reason) share the driver
    %% exit callback, with one runnable-port pair per committed close.
    CloseDrain = fun F(_ClosePort, 0, Acc) -> lists:reverse(Acc);
                     F(ClosePort, N, Acc) ->
                         receive
                             {profile, ClosePort, Activity, 0, _Stamp} ->
                                 F(ClosePort, N - 1, [Activity | Acc])
                         after 100 -> lists:reverse(Acc)
                         end
                 end,
    DirectClosePort = erlang:open_port({spawn, "ram_file_drv"}, [binary]),
    erlang:system_profile(self(), [runnable_ports, monotonic_timestamp]),
    DirectClose = erlang:port_close(DirectClosePort),
    DirectCloseEdges = CloseDrain(DirectClosePort, 2, []),
    BangClosePort = erlang:open_port({spawn, "ram_file_drv"}, [binary]),
    BangClose = (BangClosePort ! {self(), close}),
    BangCloseEdges = CloseDrain(BangClosePort, 2, []),
    ClosedAck = receive {BangClosePort, closed} -> true
                after 100 -> false end,
    ExitClosePort = erlang:open_port({spawn, "ram_file_drv"}, [binary]),
    ExitClose = erlang:exit(ExitClosePort, normal),
    ExitCloseEdges = CloseDrain(ExitClosePort, 2, []),
    erlang:system_profile(undefined, []),
    Pr("sp_close_returns", {DirectClose,
        BangClose =:= {self(), close}, ClosedAck, ExitClose}),
    Pr("sp_close_edges",
        {DirectCloseEdges, BangCloseEdges, ExitCloseEdges}),

    %% Which signals reach a port in line, each with one runnable-port pair:
    %% a call that fails in the driver still does, while an existing link, a
    %% second unlink, port data, and a closed port do not.
    SigPort = erlang:open_port({spawn, "ram_file_drv"}, [binary]),
    SigSelf = self(),
    SigCollector = spawn(fun() ->
        SigGather = fun G(Acc) ->
            receive
                {fetch, From} -> From ! {sig_events, lists:reverse(Acc)};
                {mark, Op} -> G([Op | Acc]);
                {profile, SigPort, Activity, 0, _} -> G([Activity | Acc]);
                _ -> G(Acc)
            end
        end,
        SigGather([])
    end),
    erlang:system_profile(SigCollector, [runnable_ports]),
    SigOps = [{command, fun() -> erlang:port_command(SigPort, <<1, 0, 0, 0, 3>>),
                                 receive {SigPort, {data, _}} -> ok end end},
              {control_badarg, fun() -> catch erlang:port_control(SigPort, 1, []) end},
              {call_badarg, fun() -> catch erlang:port_call(SigPort, 1, []) end},
              {info, fun() -> erlang:port_info(SigPort, connected) end},
              {link_again, fun() -> erlang:link(SigPort) end},
              {unlink, fun() -> erlang:unlink(SigPort) end},
              {unlink_again, fun() -> erlang:unlink(SigPort) end},
              {monitor, fun() -> put(sig_mon, erlang:monitor(port, SigPort)) end},
              {demonitor, fun() -> erlang:demonitor(get(sig_mon)) end},
              {set_data, fun() -> erlang:port_set_data(SigPort, x) end},
              {get_data, fun() -> erlang:port_get_data(SigPort) end},
              {close, fun() -> erlang:port_close(SigPort) end},
              {closed_info, fun() -> erlang:port_info(SigPort, connected) end}],
    [begin SigCollector ! {mark, Op}, timer:sleep(5), F(), timer:sleep(10) end
     || {Op, F} <- SigOps],
    erlang:system_profile(undefined, []),
    SigCollector ! {fetch, SigSelf},
    Pr("sp_port_signal_edges", receive {sig_events, SigEvents} -> SigEvents
                               after 1000 -> timeout end),

    %% ===== seq_trace token round-trip =====
    %% A fresh process answers the DEFAULT prior (label 0 / flag false /
    %% serial {0,0}) before the materialised token, never []. Serial values are
    %% perturbed by every message send (io:format sends to the group leader), so
    %% the round-trip is captured WITHOUT an intervening Pr send: set + read back
    %% within one tuple so the serial is deterministic ({3,9} verbatim, no
    %% increment between set and get because no send happens in between).
    Pr("st_label_prior", seq_trace:set_token(label, 42)),
    Pr("st_label_get", seq_trace:get_token(label)),
    %% set + get in ONE tuple so no message send increments the serial between
    %% them -- get_token returns {3,9} verbatim. The set's PRIOR value is NOT
    %% printed: it is perturbed by boot-time sends and so non-deterministic.
    Pr("st_serial_get",
       element(2, {seq_trace:set_token(serial, {3, 9}), seq_trace:get_token(serial)})),
    Pr("st_send_flag_prior", seq_trace:set_token(send, true)),

    %% ===== seq_trace:reset_trace/0 -> true, token cleared =====
    Pr("reset_trace_ret", seq_trace:reset_trace()),
    Pr("after_reset_label", seq_trace:get_token(label)),
    Pr("after_reset_token", seq_trace:get_token()),

    %% Serials accept small integers and reject out-of-range bignums.
    erlang:seq_trace(serial, {-1, -1}),
    self() ! st_negative_serial,
    {serial, {StNegPrev, StNegCurr}} = erlang:seq_trace_info(serial),
    StNegativeOk = is_integer(StNegPrev) andalso is_integer(StNegCurr),
    receive st_negative_serial -> ok end,
    erlang:seq_trace(sequential_trace_token, []),
    erlang:seq_trace(serial, {0, (1 bsl 59) - 1}),
    self() ! st_boundary_serial,
    {serial, {StBoundPrev, StBoundCurr}} = erlang:seq_trace_info(serial),
    StBoundaryOk = is_integer(StBoundPrev) andalso is_integer(StBoundCurr),
    receive st_boundary_serial -> ok end,
    erlang:seq_trace(sequential_trace_token, []),
    StWideRejected = case catch erlang:seq_trace(serial, {0, 1 bsl 64}) of
                         {'EXIT', {badarg, _}} -> true;
                         _ -> false
                     end,
    erlang:seq_trace(serial, {3, 9}),
    erlang:seq_trace(sequential_trace_token, []),
    erlang:seq_trace(label, retained_counter),
    StRetained = erlang:seq_trace_info(serial),
    erlang:seq_trace(sequential_trace_token, []),
    io:format("st_signed_serial=~w~n", [{StNegativeOk, StBoundaryOk, StWideRejected, StRetained}]),

    erlang:seq_trace(timestamp, true),
    erlang:seq_trace(monotonic_timestamp, true),
    erlang:seq_trace(strict_monotonic_timestamp, true),
    StTimestampFlags = {erlang:seq_trace_info(timestamp),
                        erlang:seq_trace_info(monotonic_timestamp),
                        erlang:seq_trace_info(strict_monotonic_timestamp)},
    StWholeFlags = erlang:seq_trace(sequential_trace_token, []),
    Pr("st_independent_timestamps", {element(1, StWholeFlags),
                                     StTimestampFlags =:= {{timestamp, true},
                                       {monotonic_timestamp, true},
                                       {strict_monotonic_timestamp, true}}}),
    StGraphLabel = {label_graph, #{bytes => <<7,8>>}, [self()]},
    erlang:seq_trace(label, StGraphLabel),
    StGraphRead = erlang:seq_trace_info(label) =:= {label, StGraphLabel},
    StGraphClear = erlang:seq_trace(sequential_trace_token, []),
    Pr("st_arbitrary_label", {StGraphRead, element(2, StGraphClear) =:= StGraphLabel}),

    erlang:seq_trace(label, StGraphLabel),
    erlang:seq_trace(print, false),
    erlang:seq_trace(serial, {7,9}),
    StPrintDisabled = erlang:seq_trace_print(#{message => [<<1,2>>, self()]}),
    StPrintSerial = erlang:seq_trace_info(serial),
    StPrintMismatch = erlang:seq_trace_print({different, StGraphLabel}, ignored),
    StMismatchSerial = erlang:seq_trace_info(serial),
    StPrintMatched = erlang:seq_trace_print(StGraphLabel, {unrestricted, [self()]}),
    StMatchedSerial = erlang:seq_trace_info(serial),
    erlang:seq_trace(sequential_trace_token, []),
    StPrintAbsent = erlang:seq_trace_print(absent),
    io:format("st_print_disabled=~w~n", [{StPrintDisabled, StPrintSerial,
        StPrintMismatch, StMismatchSerial, StPrintMatched, StMatchedSerial, StPrintAbsent}]),

    %% Target-owned process_info reads preserve the worker's token, so the
    %% reset row cannot pass merely because a tokenless user request clears it.
    StParent = self(),
    StWorkers = [spawn(fun() ->
                          erlang:seq_trace(label, {before_reset, I}),
                          StParent ! {st_worker_ready, self()},
                          receive
                              {st_fresh, FreshLabel} ->
                                  erlang:seq_trace(label, FreshLabel),
                                  StParent ! {st_worker_fresh, self()},
                                  receive st_stop -> ok end
                          end
                      end) || I <- lists:seq(1, 4)],
    StWaitReady = fun F(0) -> ok;
                      F(N) -> receive {st_worker_ready, _} -> F(N - 1) end
                 end,
    StWaitReady(4),
    StBeforeReset = lists:all(fun(P) ->
                                case process_info(P, sequential_trace_token) of
                                    {sequential_trace_token, {_, {before_reset, _}, _, _, _}} -> true;
                                    _ -> false
                                end
                             end, StWorkers),
    StReset = erlang:system_flag(reset_seq_trace, true),
    StAfterReset = lists:all(fun(P) ->
                               process_info(P, sequential_trace_token) =:=
                                 {sequential_trace_token, []}
                            end, StWorkers),
    [P ! {st_fresh, fresh_after_reset} || P <- StWorkers],
    StWaitFresh = fun F(0) -> ok;
                      F(N) -> receive {st_worker_fresh, _} -> F(N - 1) end
                 end,
    StWaitFresh(4),
    StAfterFresh = lists:all(fun(P) ->
                               case process_info(P, sequential_trace_token) of
                                   {sequential_trace_token, {_, fresh_after_reset, _, _, _}} -> true;
                                   _ -> false
                               end
                            end, StWorkers),
    erlang:seq_trace(sequential_trace_token, []),
    [P ! st_stop || P <- StWorkers],
    Pr("st_vm_reset_workers", {StBeforeReset, StReset, StAfterReset, StAfterFresh}),

    %% ===== system tracer get/set =====
    Pr("st_sys_tracer_init", seq_trace:get_system_tracer()),
    StPrev = seq_trace:set_system_tracer(self()),
    Pr("st_set_sys_tracer_prior", StPrev),
    Pr("st_get_sys_tracer_is_self", seq_trace:get_system_tracer() =:= self()),
    Pr("st_sys_tracer_clear_prior_is_self",
       seq_trace:set_system_tracer(false) =:= self()),
    Pr("st_sys_tracer_cleared", seq_trace:get_system_tracer()),

    %% ===== trace_delivered/1 =====
    DRef = erlang:trace_delivered(all),
    Pr("trace_delivered_all",
       receive {trace_delivered, all, DRef} -> ok after 1000 -> timeout end),
    DRef2 = erlang:trace_delivered(self()),
    Pr("trace_delivered_self",
       receive {trace_delivered, _, DRef2} -> ok after 1000 -> timeout end),
    Pr("trace_delivered_badarg",
       try erlang:trace_delivered(not_all) catch C:E -> {C, E} end),

    halt(0).
"#;

/// Write the probe escript and `chmod +x` it.
///
/// Interpret this large battery to isolate observability contracts from the
/// compiler optimizer workload. `dream_escript_run` and the compiled halt
/// probes exercise source compilation separately. Both engines run this exact
/// authored mode through their ordinary escript launcher.
fn write_probe_escript() -> TempFile {
    let src = format!(
        "#!/usr/bin/env escript\n%%! -noshell\n-mode(interpret).\nmain(_) ->{}\n",
        PROBE_BODY
    );
    executable_tempfile("trace-obs", ".escript", src)
}

fn run_otp(otp_root: &Path, script: &Path) -> String {
    let out = Command::new(support::tool_bin(otp_root, "escript"))
        .arg(script)
        .output()
        .expect("spawn OTP escript");
    support::tagged_lines(&String::from_utf8_lossy(&out.stdout), '=')
        .into_iter()
        .map(|line| line + "\n")
        .collect::<String>()
}

fn run_dream(otp_root: &Path, script: &Path) -> String {
    let out = Command::new(support::dream_bin())
        .arg("escript")
        .arg(script)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn dreamvm escript");
    support::tagged_lines(&String::from_utf8_lossy(&out.stdout), '=')
        .into_iter()
        .map(|line| line + "\n")
        .collect::<String>()
}

/// The observability-surface battery: DREAM's stdout must equal OTP-29's, line
/// for line.
#[test]
fn dream_trace_observability_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: dream_trace_observability requires mise-pinned OTP");
        return;
    };
    let script = write_probe_escript();

    let otp = run_otp(&otp_root, &script);
    // Sanity: the oracle exercised the canonicalisation contracts (guards a
    // silently-empty oracle).
    assert!(
        otp.contains("sm_get={pid,[busy_dist_port,busy_port,{large_heap,16384},{long_gc,100}]}\n"),
        "OTP sanity: system_monitor settings must come back canonicalised + \
         clamped; got:\n{otp}"
    );
    assert!(
        otp.contains("sp_get={pid,[exclusive,scheduler,runnable_procs,runnable_ports]}\n"),
        "OTP sanity: system_profile settings must come back in fixed order \
         without the timestamp option; got:\n{otp}"
    );
    assert!(
        otp.contains("sp_after_empty=undefined\n"),
        "OTP sanity: system_profile(Pid, []) clears the profiler; got:\n{otp}"
    );
    assert!(
        otp.contains("sp_port_get={port,[runnable_procs]}\n"),
        "OTP sanity: a live local Port is a system-profile target; got:\n{otp}"
    );
    assert!(
        otp.contains("sp_child_active=true\n"),
        "OTP sanity: child runnable event has monotonic timestamp; got:\n{otp}"
    );
    assert!(
        otp.contains("sp_ram_exclusive_order=true\n"),
        "OTP sanity: exclusive immediate RAM callback must bracket port activity; got:\n{otp}"
    );
    assert!(
        otp.contains("sp_inet_reply=[0,101,105,110,118,97,108]\nsp_inet_edges=[active,inactive]\n"),
        "OTP sanity: linked inet GETTYPE error is a profiled driver callback; got:\n{otp}"
    );
    assert!(
        otp.contains("sp_ip_reply_shape=true\nsp_ip_edges=[active,inactive]\n"),
        "OTP sanity: IP tracer control retains its binary reply and profile edges; got:\n{otp}"
    );
    assert!(
        otp.contains("sp_ip_command_returns={true,true}\nsp_ip_command_edges=[active,inactive,active,inactive]\n"),
        "OTP sanity: arbitrary IP tracer output is profiled at each callback; got:\n{otp}"
    );
    assert!(
        otp.contains("sp_ip_bang_return=true\nsp_ip_bang_edges=[active,inactive]\n"),
        "OTP sanity: IP tracer bang-send uses the same profiled output callback; got:\n{otp}"
    );
    assert!(
        otp.contains("sp_bind_listen_reply_shape=true\nsp_bind_listen_edges=[active,inactive,active,inactive,active,inactive,active,inactive,active,inactive]\n"),
        "OTP sanity: linked inet BIND and LISTEN callbacks include private errors; got:\n{otp}"
    );
    assert!(
        otp.contains("sp_connect_returns={true,true,true}\nsp_connect_edges=[active,inactive,active,inactive]\n"),
        "OTP sanity: direct and bang port connect each enter one driver callback; got:\n{otp}"
    );
    assert!(
        otp.contains("sp_info_returns={true,true,true,true}\nsp_info_edges=[a,i,a,i,a,i,a,i]\n"),
        "OTP sanity: each live port-info query enters the driver callback; got:\n{otp}"
    );
    assert!(
        otp.contains("sp_unlink_returns={true,true}\nsp_unlink_edges=[active,inactive]\n"),
        "OTP sanity: only the first owner port unlink enters the callback; got:\n{otp}"
    );
    assert!(
        otp.contains("sp_close_returns={true,true,true,true}\nsp_close_edges={[active,inactive],[active,inactive],[active,inactive]}\n"),
        "OTP sanity: direct, bang, and signal port close each enter one driver callback; got:\n{otp}"
    );
    assert!(
        otp.contains("sp_port_signal_edges=[command,active,inactive,control_badarg,active,inactive,call_badarg,active,inactive,info,active,inactive,link_again,unlink,active,inactive,unlink_again,monitor,active,inactive,demonitor,active,inactive,set_data,get_data,close,active,inactive,closed_info]\n"),
        "OTP sanity: each signal that reaches an open port in line is one runnable-port pair; got:\n{otp}"
    );
    assert!(otp.contains("st_independent_timestamps={56,true}\n"));
    assert!(otp.contains("st_arbitrary_label={true,true}\n"));
    assert!(otp.contains("st_print_disabled={true,{serial,{7,10}},false,{serial,{7,10}},true,{serial,{7,11}},false}\n"));
    assert!(otp.contains("st_vm_reset_workers={true,true,true,true}\n"));
    assert!(otp.contains("st_signed_serial={true,true,true,{serial,{3,0}}}\n"));
    assert!(
        otp.contains("reset_trace_ret=true\n"),
        "OTP sanity: seq_trace:reset_trace/0 returns true; got:\n{otp}"
    );
    assert!(
        otp.contains("sm_unknown={error,badarg}\n"),
        "OTP sanity: a bad system_monitor option must raise badarg; got:\n{otp}"
    );
    assert!(
        otp.contains("custom_both_get={pid,[busy_port,{long_gc,7}]}\n"),
        "OTP sanity: a custom session keeps earlier monitor options after \
         a later update; got:\n{otp}"
    );

    let dream = run_dream(&otp_root, &script);

    assert_eq!(
        dream, otp,
        "DREAM observability surface (seq_trace / system_monitor / \
         system_profile / trace_delivered) diverged from OTP-29.\n\
         --- DREAM ---\n{dream}\n--- OTP ---\n{otp}"
    );
}
