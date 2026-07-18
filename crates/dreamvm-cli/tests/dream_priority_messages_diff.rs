//! Differential for OTP 28+ priority message reception, DREAM vs OTP 29.0.1.
//!
//! ## What this guards
//!
//! Since OTP 28.0 a process can enable *priority message reception* by creating
//! a *priority alias* (`erlang:alias([priority])`). A signal is accepted as a
//! priority message only when BOTH the priority alias is used as the
//! destination AND the `priority` option is passed to `erlang:send/3`. An
//! accepted priority message is inserted after the last priority message
//! already in the queue -- i.e. ahead of every ordinary message -- so a later
//! priority send jumps in front of ordinary messages already queued. Priority
//! messages preserve order among themselves, ordinary messages preserve order
//! among themselves, and neither the priority alias alone nor the `priority`
//! option alone is enough to promote a message. See the "Enabling Priority
//! Message Reception" section of the Erlang reference manual (processes).
//!
//! This probe pins down two behaviours whose ordering must match BEAM exactly:
//!
//! - **priority jumps the queue**: with `o1, o2` (ordinary) already queued, a
//!   `priority` send of `p1` lands ahead of them; a later `o3` (ordinary) and
//!   `p2` (priority) slot into `[p1, p2, o1, o2, o3]` -- priorities first in
//!   send order, then ordinaries in send order.
//! - **both the alias and the option are required**: a send *to the priority
//!   alias but without the `priority` option* (the `!` operator) is ordinary,
//!   and a send *with the `priority` option* is only promoted because it also
//!   targets the alias. `[x3, x1, x2]` proves it: `x3` (priority) leads, then
//!   the two ordinaries `x1`, `x2` in send order.
//!
//! The probe drains the mailbox into a list and asserts the resulting *order*,
//! never a wall-clock duration.
//!
//! Skips when the reference OTP installation is unavailable.

mod support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript,
};

/// Two priority-ordering cases run sequentially in one process. `drain/0`
/// folds the whole mailbox into a list so the resulting queue order is
/// asserted positionally. `flush/0` resets the mailbox between cases.
const PRIORITY_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Self = self(),

    %% Priority sends jump ahead of ordinary messages already queued.
    flush(),
    PA = alias([priority]),
    erlang:send(Self, {m, o1}),
    erlang:send(Self, {m, o2}),
    erlang:send(PA, {m, p1}, [priority]),
    erlang:send(Self, {m, o3}),
    erlang:send(PA, {m, p2}, [priority]),
    io:format("prio_order|~p~n", [drain()]),

    %% Both the priority alias AND the priority option are required: a bare
    %% `!' to the alias is ordinary; only the [priority] send is promoted.
    flush(),
    PA2 = alias([priority]),
    erlang:send(Self, {m, x1}),
    erlang:send(PA2, {m, x2}),
    erlang:send(PA2, {m, x3}, [priority]),
    io:format("prio_alias_needs_opt|~p~n", [drain()]),
    halt(0).

drain() -> drain([]).
drain(Acc) ->
    receive {m, X} -> drain([X | Acc]) after 100 -> lists:reverse(Acc) end.
flush() -> receive _ -> flush() after 0 -> ok end.
"#;

/// OTP 28+ priority message reception -- a priority-alias + `priority`-option
/// send jumping ahead of ordinary messages, and the requirement that both the
/// alias and the option be present -- must match OTP 29.0.1 on queue order.
#[test]
fn priority_messages_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = support::executable_tempfile("priority-messages", ".escript", PRIORITY_PROBE);
    let otp_out = run_otp_escript(&otp_root, &script, &[]);
    let dream_out = run_dream_escript(&otp_root, &script, &[]);
    let otp = result_lines(&otp_out);
    let dream = result_lines(&dream_out);

    // Sanity: OTP actually ran the priority battery (not an empty skip).
    assert_eq!(
        otp,
        vec![
            "prio_order|[p1,p2,o1,o2,o3]",
            "prio_alias_needs_opt|[x3,x1,x2]",
        ],
        "sanity: OTP 29.0.1 priority-message baseline changed:\n{otp:#?}"
    );

    assert_result_lines_match(
        &dream,
        &otp,
        &dream_out,
        "DREAM priority-message queue ordering diverged from OTP 29.0.1",
    );
}
