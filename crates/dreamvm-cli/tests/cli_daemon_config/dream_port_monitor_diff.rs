//! Differential for `erlang:monitor(port, Port)` and its readback / teardown /
//! DOWN-delivery observables, DREAM vs the pinned OTP.
//!
//! ## What this guards
//!
//! A process can monitor a port with `erlang:monitor(port, PortOrName)`. OTP
//! then reports the relationship both ways and fires a `port` DOWN on the port's
//! exit. The full observable surface, all pinned here:
//!
//! - **create**: `monitor(port, P)` returns a reference.
//! - **readback (port side)**: `erlang:port_info(P, monitored_by)` lists every
//!   monitoring pid; `erlang:port_info(P, monitors)` is the *reverse* set
//!   (processes the port itself monitors -- always `[]` for these).
//! - **readback (process side)**: `process_info(Pid, monitors)` lists
//!   `{port, P}` for each port the process monitors.
//! - **DOWN on close**: closing the port delivers
//!   `{'DOWN', Ref, port, P, normal}` to each monitoring process; the DOWN
//!   object is the port handle when monitored by handle.
//! - **already-dead port**: monitoring a closed port *handle* returns a ref and
//!   an immediate `noproc` DOWN.
//! - **by registered name**: `monitor(port, Name)` resolves `Name` as a
//!   registered port name; the DOWN object is then `{Name, Node}` (not the bare
//!   port), exactly like a by-name process monitor. An unregistered name gets a
//!   ref plus an immediate `noproc` DOWN carrying `{Name, Node}`.
//! - **teardown + flush**: `demonitor(Ref, [flush])` drops the observer from
//!   `monitored_by` and discards any already-queued DOWN -- including a DOWN
//!   that the port's death has already produced but nothing has delivered yet
//!   (the flush in the same reduction window as the `port_close/1`).
//! - **bad target**: a non-port, non-atom target (`pid`, integer) raises
//!   `badarg`.
//! - **multiple observers**: every monitoring pid appears in `monitored_by`.
//! - **owner death**: a port dies with its owner, and its monitors observe the
//!   *owner's* exit reason, not a synthetic `normal` -- `boom` for
//!   `exit(boom)`, `killed` for `exit(Pid, kill)`, `normal` for a clean return.
//!   The clean-return case matters most: an observer that never receives the
//!   DOWN blocks forever.
//! - **death arrival order**: a process watching both the owner and its port
//!   receives the owner's process DOWN before the port's.
//!
//! Reasons/objects are printed only where deterministic and free of transient
//! identity (`{Name, Node}` uses the stable `nonode@nohost`); pids/refs/ports
//! are compared with `=:=`/membership and never printed raw. Lowercase_snake
//! result tags survive `result_lines`.
//!
//! Skips when the reference OTP installation is unavailable.

#[allow(unused_imports)]
use crate::support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript,
};

/// One process drives every port-monitor observable in sequence. Each case
/// emits a `tag|value` line whose value is identity-free (booleans, reason
/// atoms, `{Name, Node}` shapes) so two runs compare byte-for-byte.
const PORT_MONITOR_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Self = self(),

    %% -- create + both-way readback ------------------------------------------
    P = open_port({spawn, "cat"}, [binary]),
    Ref = erlang:monitor(port, P),
    io:format("mon_is_ref|~p~n", [is_reference(Ref)]),
    {monitored_by, MB} = erlang:port_info(P, monitored_by),
    io:format("monitored_by_has_self|~p~n", [lists:member(Self, MB)]),
    io:format("self_monitors|~p~n", [process_info(Self, monitors) =:= {monitors, [{port, P}]}]),
    io:format("port_monitors|~p~n", [erlang:port_info(P, monitors)]),

    %% -- DOWN delivered on close ---------------------------------------------
    true = port_close(P),
    Down = receive {'DOWN', Ref, port, DP, R} -> {DP =:= P, R} after 2000 -> timeout end,
    io:format("down_on_close|~p~n", [Down]),

    %% -- monitoring an already-closed port handle: ref + immediate noproc -----
    P2 = open_port({spawn, "cat"}, [binary]),
    true = port_close(P2),
    Ref2 = erlang:monitor(port, P2),
    D2 = receive {'DOWN', Ref2, port, _, R2} -> R2 after 1000 -> timeout end,
    io:format("down_dead_port|~p~n", [{is_reference(Ref2), D2}]),

    %% -- by registered name: DOWN object is {Name, Node} ---------------------
    P3 = open_port({spawn, "cat"}, [binary]),
    register(myport, P3),
    Ref3 = erlang:monitor(port, myport),
    {monitored_by, MB3} = erlang:port_info(P3, monitored_by),
    io:format("named_ok|~p~n", [{is_reference(Ref3), lists:member(Self, MB3)}]),
    true = port_close(P3),
    ND = receive {'DOWN', Ref3, port, Obj3, R3} -> {Obj3, R3} after 1000 -> timeout end,
    io:format("named_down|~p~n", [ND]),

    %% -- unregistered name: ref + immediate noproc, object {Name, Node} ------
    Ref4 = erlang:monitor(port, no_such_port_name),
    D4 = receive {'DOWN', Ref4, port, Obj4, R4} -> {Obj4, R4} after 500 -> timeout end,
    io:format("unregistered_name|~p~n", [{is_reference(Ref4), D4}]),

    %% -- demonitor(flush) drops the observer and discards a queued DOWN ------
    P5 = open_port({spawn, "cat"}, [binary]),
    Ref5 = erlang:monitor(port, P5),
    {monitored_by, MB5a} = erlang:port_info(P5, monitored_by),
    true = erlang:demonitor(Ref5, [flush]),
    {monitored_by, MB5b} = erlang:port_info(P5, monitored_by),
    io:format("demonitor_before_after|~p~n", [{lists:member(Self, MB5a), lists:member(Self, MB5b)}]),
    true = port_close(P5),
    D5 = receive {'DOWN', Ref5, port, _, _} -> got_down after 300 -> no_down end,
    io:format("demonitored_no_down|~p~n", [D5]),

    %% -- bad targets ---------------------------------------------------------
    io:format("pid_as_port|~p~n", [try erlang:monitor(port, Self) of _ -> noexc catch C:E -> {C, E} end]),
    io:format("int_as_port|~p~n", [try erlang:monitor(port, 123) of _ -> noexc catch Ci:Ei -> {Ci, Ei} end]),

    %% -- multiple observers both listed --------------------------------------
    P6 = open_port({spawn, "cat"}, [binary]),
    Other = spawn(fun() -> erlang:monitor(port, P6), Self ! ready, receive stop -> ok end end),
    receive ready -> ok end,
    erlang:monitor(port, P6),
    {monitored_by, MB6} = erlang:port_info(P6, monitored_by),
    io:format("two_observers|~p~n", [{lists:member(Self, MB6), lists:member(Other, MB6), length(MB6)}]),
    Other ! stop,
    port_close(P6),

    %% -- flush in the same reduction window as the death ---------------------
    %% The port is already dead when `demonitor` runs, so its DOWN has left the
    %% monitor set; nothing has delivered it to the mailbox yet either. `[flush]`
    %% must still discard it.
    P7 = open_port({spawn, "cat"}, [binary]),
    Ref7 = erlang:monitor(port, P7),
    true = port_close(P7),
    io:format("flush_same_window_ret|~p~n", [erlang:demonitor(Ref7, [flush])]),
    io:format("flush_same_window_down|~p~n",
              [receive {'DOWN', Ref7, port, _, _} -> got_down after 300 -> no_down end]),

    %% -- owner death: the DOWN reason is the OWNER's exit reason -------------
    io:format("owner_crash_down|~p~n", [owner_death(fun(O) -> O ! crash end)]),
    io:format("owner_normal_down|~p~n", [owner_death(fun(O) -> O ! normal end)]),
    io:format("owner_kill_down|~p~n", [owner_death(fun(O) -> exit(O, kill) end)]),

    %% -- demonitor(flush) after the owner-death DOWN has landed --------------
    {PD, RefD, OwnerD} = start_owned_port(Self),
    OwnerD ! normal,
    timer:sleep(300),
    io:format("flush_after_owner_death|~p~n",
              [{erlang:demonitor(RefD, [flush]),
                receive {'DOWN', RefD, port, _, _} -> got_down after 300 -> no_down end,
                erlang:port_info(PD) =:= undefined}]),

    %% -- arrival order: the owner's own DOWN precedes its port's -------------
    {_PO, RefPO, OwnerO} = start_owned_port(Self),
    RefOO = erlang:monitor(process, OwnerO),
    OwnerO ! crash,
    io:format("down_order|~p~n", [{next_down(RefPO, RefOO), next_down(RefPO, RefOO)}]),
    halt(0).

%% Spawn an owner holding a `cat` port, hand the port back, and monitor that
%% port. The owner then waits for the message that decides how it dies, so a
%% kill from the parent is never raced by a self-exit already in flight.
start_owned_port(Parent) ->
    Owner = spawn(fun() ->
        P = open_port({spawn, "cat"}, [binary]),
        Parent ! {owned_port, self(), P},
        receive
            normal -> ok;
            crash -> exit(boom)
        end
    end),
    receive {owned_port, Owner, P} -> {P, erlang:monitor(port, P), Owner} end.

%% End the owner's life with `Stop`, then report `{DownObjectIsThePort, Reason}`
%% for the port monitor plus whether the port itself is gone.
owner_death(Stop) ->
    {P, Ref, Owner} = start_owned_port(self()),
    Stop(Owner),
    D = receive {'DOWN', Ref, port, DP, R} -> {DP =:= P, R} after 5000 -> timeout end,
    {D, erlang:port_info(P) =:= undefined}.

%% The next DOWN for either ref, tagged by which monitor it belongs to.
next_down(PortRef, ProcRef) ->
    receive
        {'DOWN', PortRef, port, _, R} -> {port, R};
        {'DOWN', ProcRef, process, _, R} -> {process, R}
    after 5000 -> timeout end.
"#;

/// `erlang:monitor(port, _)` and every observable riding it -- both-way
/// readback, DOWN on close, immediate `noproc` for a dead port, by-name
/// `{Name, Node}` object, `demonitor` + flush (before the death and inside the
/// undelivered-DOWN window), bad-target `badarg`, multiple observers, the
/// owner-death reasons, and the owner-vs-port DOWN arrival order -- must match
/// The pinned OTP.
#[test]
fn port_monitor_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = support::executable_tempfile("port-monitor", ".escript", PORT_MONITOR_PROBE);
    let otp_out = run_otp_escript(&otp_root, &script, &[]);
    let dream_out = run_dream_escript(&otp_root, &script, &[]);
    let otp = result_lines(&otp_out);
    let dream = result_lines(&dream_out);

    // Sanity: OTP actually ran the whole battery (not an empty skip).
    assert_eq!(
        otp,
        vec![
            "mon_is_ref|true",
            "monitored_by_has_self|true",
            "self_monitors|true",
            "port_monitors|{monitors,[]}",
            "down_on_close|{true,normal}",
            "down_dead_port|{true,noproc}",
            "named_ok|{true,true}",
            "named_down|{{myport,nonode@nohost},normal}",
            "unregistered_name|{true,{{no_such_port_name,nonode@nohost},noproc}}",
            "demonitor_before_after|{true,false}",
            "demonitored_no_down|no_down",
            "pid_as_port|{error,badarg}",
            "int_as_port|{error,badarg}",
            "two_observers|{true,true,2}",
            "flush_same_window_ret|true",
            "flush_same_window_down|no_down",
            "owner_crash_down|{{true,boom},true}",
            "owner_normal_down|{{true,normal},true}",
            "owner_kill_down|{{true,killed},true}",
            "flush_after_owner_death|{true,no_down,true}",
            "down_order|{{process,boom},{port,boom}}",
        ],
        "sanity: pinned OTP port-monitor baseline changed:\n{otp:#?}"
    );

    assert_result_lines_match(
        &dream,
        &otp,
        &dream_out,
        "DREAM erlang:monitor(port, _) observables diverged from the pinned OTP",
    );
}
