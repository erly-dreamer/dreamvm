//! Differential for process aliases and `{alias, reply_demonitor}` monitor
//! semantics, DREAM vs the pinned OTP.
//!
//! ## What this guards
//!
//! A process alias (`erlang:alias/0,1`) is a reference that routes a send to the
//! owning process's mailbox until the alias is deactivated. `erlang:monitor/3`
//! with `{alias, UnaliasOpt}` makes the monitor ref double as an alias; the
//! `UnaliasOpt` controls when the alias deactivates. This probe pins the two
//! behaviours whose deactivation timing must match BEAM exactly:
//!
//! - **plain alias + `unalias/1`**: a send to an active alias is delivered; a
//!   send after `unalias/1` is silently dropped.
//! - **`{alias, reply_demonitor}` (OTP `ERTS_ML_STATE_ALIAS_ONCE`)**: the alias
//!   deactivates AND the monitor is auto-removed on whichever comes first --
//!   - *reply wins*: the FIRST message delivered via the alias is received, a
//!     second alias-directed message is then dropped, and the monitor is gone
//!     (killing the target afterwards produces no `'DOWN'`);
//!   - *DOWN wins*: if the target dies before replying, the `'DOWN'` is
//!     delivered, the alias deactivates, and a later alias send is dropped.
//!
//! The reply-triggered deactivation fires at *delivery* of the first
//! alias-directed message, not at receive-match time: the probe's server sends
//! two replies back-to-back before the client receives either, and OTP drops the
//! second because the alias deactivated when the first was delivered.
//!
//! The probe asserts which branch fires and the mailbox/monitor post-conditions
//! (dropped vs delivered, DOWN vs no DOWN), never a wall-clock duration. Every
//! pid/ref/alias is matched with `_` and never printed. Lowercase_snake result
//! tags keep them past `result_lines`.
//!
//! Skips when the reference OTP installation is unavailable.

#[allow(unused_imports)]
use crate::support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript,
};

/// Three alias-deactivation cases run sequentially in one process. `collect`
/// folds a received reply-or-DOWN into a tagged tuple so the winning branch is
/// asserted positionally.
const ALIAS_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    %% Plain alias: an active alias delivers; after unalias/1 the send is dropped.
    A = alias(),
    A ! {via, 1},
    R1 = receive {via, V1} -> V1 after 1000 -> timeout end,
    unalias(A),
    A ! {via, 2},
    R2 = receive {via, V2} -> V2 after 200 -> timeout end,
    io:format("plain_alias|~p|~p~n", [R1, R2]),

    %% Last explicit mode wins. Both sends precede the first receive, so
    %% dropping the second reply must happen at signal admission.
    AliasMode = fun(Options) ->
        Ref = alias(Options),
        Ref ! {mode, Ref, first},
        Ref ! {mode, Ref, second},
        First = receive {mode, Ref, first} -> first after 1000 -> timeout end,
        Second = receive {mode, Ref, second} -> second after 0 -> dropped end,
        {First, Second, unalias(Ref)}
    end,
    io:format("alias_mode_order|~0p~n", [{
        AliasMode([reply]), AliasMode([reply, explicit_unalias]),
        AliasMode([explicit_unalias, priority, reply]), unalias(make_ref())}]),

    %% reply_demonitor, reply wins: the first alias reply is delivered; the
    %% second (sent back-to-back before we received the first) is dropped because
    %% the alias deactivated on the first delivery; the monitor is auto-removed,
    %% so killing the server afterwards yields no DOWN.
    S1 = spawn(fun() ->
        receive {req, AR} ->
            AR ! {reply, AR, ok},
            AR ! {reply, AR, second},
            receive after infinity -> ok end
        end
    end),
    M1 = monitor(process, S1, [{alias, reply_demonitor}]),
    S1 ! {req, M1},
    Rep1 = receive
               {reply, M1, X} -> {reply, X};
               {'DOWN', M1, process, _, Rn} -> {down, Rn}
           after 1000 -> timeout end,
    Rep2 = receive {reply, M1, X2} -> {reply, X2} after 200 -> timeout end,
    exit(S1, kill),
    LateDown = receive {'DOWN', M1, process, _, Rk} -> {down, Rk} after 300 -> no_down end,
    io:format("reply_demonitor_reply|~p|~p|~p~n", [Rep1, Rep2, LateDown]),

    %% reply_demonitor, DOWN wins: the server dies before replying, so the DOWN is
    %% delivered, the alias deactivates, and a later alias send is dropped.
    S2 = spawn(fun() -> receive {req, _} -> exit(boom) end end),
    M2 = monitor(process, S2, [{alias, reply_demonitor}]),
    S2 ! {req, M2},
    Down = receive
               {reply, M2, _} -> unexpected_reply;
               {'DOWN', M2, process, _, Rn2} -> {down, Rn2}
           after 1000 -> timeout end,
    M2 ! {late, 1},
    Late = receive {late, _} -> got after 200 -> timeout end,
    io:format("reply_demonitor_down|~p|~p~n", [Down, Late]),
    halt(0).
"#;

/// Process alias deactivation and `{alias, reply_demonitor}` once-semantics --
/// plain `unalias/1` drop, reply-triggered deactivate + auto-demonitor, and the
/// DOWN-triggered path -- must match the pinned OTP on which branch fires and what is
/// dropped.
#[test]
fn alias_reply_demonitor_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = support::executable_tempfile("alias-reply-demonitor", ".escript", ALIAS_PROBE);
    let otp_out = run_otp_escript(&otp_root, &script, &[]);
    let dream_out = run_dream_escript(&otp_root, &script, &[]);
    let otp = result_lines(&otp_out);
    let dream = result_lines(&dream_out);

    // Sanity: OTP actually ran the alias battery (not an empty skip).
    assert_eq!(
        otp,
        vec![
            "plain_alias|1|timeout",
            "alias_mode_order|{{first,dropped,false},{first,second,true},{first,dropped,false},false}",
            "reply_demonitor_reply|{reply,ok}|timeout|no_down",
            "reply_demonitor_down|{down,boom}|timeout",
        ],
        "sanity: pinned OTP alias / reply_demonitor baseline changed:\n{otp:#?}"
    );

    assert_result_lines_match(
        &dream,
        &otp,
        &dream_out,
        "DREAM alias / reply_demonitor deactivation diverged from the pinned OTP",
    );
}
