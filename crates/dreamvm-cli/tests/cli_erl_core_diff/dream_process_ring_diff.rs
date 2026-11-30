//! Differential for a process ring: N workers forwarding a token around a
//! closed ring, DREAM vs the pinned OTP.
//!
//! ## What this guards
//!
//! The token-ring is the classic BEAM concurrency smoke test -- it exercises
//! `spawn`, inter-process `!` send, selective `receive`, and (critically)
//! *message ordering*. Each worker knows its successor; the coordinator seeds
//! the first worker with `{token, N*Laps, []}` and every hop decrements the
//! counter and prepends the visiting worker's index to an accumulator. When a
//! worker receives the `0` token it hands the reversed visit-list back to the
//! coordinator.
//!
//! Because the ring is closed and the hop count is fixed, the *entire visit
//! order* is deterministic: `[1,2,3,4,5,1,2,...]` for as many laps as the
//! counter allows, ending on whichever worker receives the `0`. A divergence
//! in send ordering, selective-receive matching, or the spawn/link handshake
//! would perturb that sequence, so the probe asserts the whole ordered list,
//! not just a final scalar. No pids appear in the output -- only stable worker
//! indices -- so nothing needs masking.
//!
//! Skips when the reference OTP installation is unavailable.

#[allow(unused_imports)]
use crate::support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript,
};

/// Five workers, three laps: the token makes `5 * 3 = 15` hops, so worker 1
/// (which seeded it) is also the one that receives the `0` token, and the visit
/// list is three full laps plus the final landing on worker 1 -- 16 entries.
const RING_PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Coord = self(),
    N = 5, Laps = 3,
    Pids = [spawn(fun() -> worker(I, Coord) end) || I <- lists:seq(1, N)],
    Ring = Pids ++ [hd(Pids)],
    lists:foreach(fun({P, Next}) -> P ! {next, Next} end, lists:zip(Pids, tl(Ring))),
    hd(Pids) ! {token, N * Laps, []},
    receive
        {done, LastI, Visited} ->
            io:format("ring_last_worker|~p~n", [LastI]),
            io:format("ring_len|~p~n", [length(Visited)]),
            io:format("ring_visits|~w~n", [Visited])
    after 5000 -> io:format("ring|timeout~n", []) end,
    halt(0).

worker(I, Coord) ->
    receive {next, Next} -> worker_loop(I, Next, Coord) end.

worker_loop(I, Next, Coord) ->
    receive
        {token, 0, Visited} -> Coord ! {done, I, lists:reverse([I | Visited])};
        {token, Count, Visited} ->
            Next ! {token, Count - 1, [I | Visited]},
            worker_loop(I, Next, Coord)
    end.
"#;

/// A closed ring of processes forwarding a token must produce the same final
/// worker, visit count, and full ordered visit sequence on DREAM as on OTP
/// 29.0.5 -- the send/receive ordering guarantee end to end.
#[test]
fn process_ring_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = support::executable_tempfile("process-ring", ".escript", RING_PROBE);
    let otp_out = run_otp_escript(&otp_root, &script, &[]);
    let dream_out = run_dream_escript(&otp_root, &script, &[]);
    let otp = result_lines(&otp_out);
    let dream = result_lines(&dream_out);

    // Sanity: OTP actually ran the ring to completion (not an empty skip).
    assert_eq!(
        otp,
        vec![
            "ring_last_worker|1",
            "ring_len|16",
            "ring_visits|[1,2,3,4,5,1,2,3,4,5,1,2,3,4,5,1]",
        ],
        "sanity: pinned OTP process-ring baseline changed:\n{otp:#?}"
    );

    assert_result_lines_match(
        &dream,
        &otp,
        &dream_out,
        "DREAM process ring diverged from the pinned OTP (spawn / send / selective receive ordering)",
    );
}
