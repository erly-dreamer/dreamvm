#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_panics_doc)]

//! Local references are unique across every producer, as OTP guarantees per node.
//!
//! `make_ref/0` and the kernel's monitor, timer and alias references used to come
//! from separate counters (`make_ref` from 10 000, the kernel from 2^20), so about a
//! million `make_ref` calls minted the ids of earlier monitor and timer references.
//! The fixture takes those kernel references first, then compares 1.1 million
//! `make_ref/0` results against them. The `dreamvm-cli` reference differential
//! covers the `ref_to_list/1` / `list_to_ref/1` round trip in the assembled VM.

use std::process::Command;
use std::sync::Arc;

use dreamvm_core_actor::DetachedTerm;
use dreamvm_core_code::CodeServer;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::SimCluster;
use dreamvm_core_word::{AtomTable, RawWord};

const PEER_SRC: &str = r#"-module(local_ref_peer).
-export([run/1, high_payload_isolation/0]).

run(N) ->
    Self = self(),
    Monitor = erlang:monitor(process, Self),
    Timer = erlang:start_timer(600000, Self, tick),
    Alias = erlang:alias(),
    Kernel = [Monitor, Timer, Alias],
    Collisions = collisions(N, Kernel, 0),
    Printed = [ref_to_list(R) || R <- [make_ref() | Kernel]],
    Distinct = length([P || P <- Printed, length([Q || Q <- Printed, Q =:= P]) =:= 1]),
    Cancelled = is_integer(erlang:cancel_timer(Timer)),
    case {Collisions, Distinct, Cancelled} of
        {0, 4, true} -> ok;
        Failed -> {failed, Failed}
    end.

collisions(0, _Kernel, Acc) -> Acc;
collisions(N, Kernel, Acc) ->
    Ref = make_ref(),
    collisions(N - 1, Kernel, Acc + length([K || K <- Kernel, K =:= Ref])).

flip_n2_bit14(Ref) ->
    Bin = term_to_binary(Ref),
    PrefixLen = byte_size(Bin) - 4,
    <<Prefix:PrefixLen/binary, N2:32/big>> = Bin,
    binary_to_term(<<Prefix/binary, (N2 bxor (1 bsl 14)):32/big>>).

high_payload_isolation() ->
    Child = spawn(fun() -> receive stop -> ok end end),
    Mon = erlang:monitor(process, Child),
    FakeMon = flip_n2_bit14(Mon),
    false = (FakeMon =:= Mon),
    false = erlang:demonitor(FakeMon, [info]),
    true = erlang:demonitor(Mon, [info]),
    Child ! stop,

    Timer = erlang:start_timer(600000, self(), tick),
    FakeTimer = flip_n2_bit14(Timer),
    false = erlang:cancel_timer(FakeTimer),
    true = is_integer(erlang:cancel_timer(Timer)),

    Alias = erlang:alias(),
    FakeAlias = flip_n2_bit14(Alias),
    false = erlang:unalias(FakeAlias),
    FakeAlias ! {forged, 1},
    Alias ! {genuine, 2},
    Msg = receive M -> M after 0 -> none end,
    true = erlang:unalias(Alias),
    Extra = receive M2 -> M2 after 0 -> none end,
    case {Msg, Extra} of
        {{genuine, 2}, none} -> ok;
        Other -> {failed, Other}
    end.
"#;

fn peer_beam() -> Vec<u8> {
    let dir = std::env::temp_dir().join(format!("dreamvm_local_ref_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let src = dir.join("local_ref_peer.erl");
    std::fs::write(&src, PEER_SRC).unwrap();
    let otp = dreamvm_test::toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
    let status = Command::new(otp.executable("erlc").expect("erlc executable"))
        .arg("-o")
        .arg(&dir)
        .arg(&src)
        .stdin(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "erlc must compile local_ref_peer.erl");
    let bytes = std::fs::read(dir.join("local_ref_peer.beam")).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    bytes
}

#[test]
fn make_ref_never_mints_a_kernel_reference() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut cs = CodeServer::new();
    cs.register_module(load_beam_module(&peer_beam(), &atoms).unwrap());
    let mut sim = SimCluster::with_code_and_atoms(1, 11, Arc::new(cs), Arc::clone(&atoms));

    let pid = sim.spawn_beam_mfa(
        "local_ref_peer",
        "run",
        &[DetachedTerm::immediate(RawWord::small(1_100_000))],
    );
    sim.run_until_quiescent(2_000, 1_000_000);

    let record = sim.completed_record(pid).expect("the fixture must finish");
    let result = record
        .normal_return
        .clone()
        .unwrap_or_else(|| panic!("the fixture must return: {record:?}"));
    assert!(
        matches!(result, DetachedTerm::Immediate(w) if w == RawWord::atom(atoms.intern("ok"))),
        "expected ok, got {{failed, {{Collisions, DistinctPrinted, TimerCancelled}}}}: {result:?}"
    );
}

#[test]
fn forged_high_payload_local_ref_never_aliases_vm_handles() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut cs = CodeServer::new();
    cs.register_module(load_beam_module(&peer_beam(), &atoms).unwrap());
    let mut sim = SimCluster::with_code_and_atoms(1, 12, Arc::new(cs), Arc::clone(&atoms));

    let pid = sim.spawn_beam_mfa("local_ref_peer", "high_payload_isolation", &[]);
    sim.run_until_quiescent(1_000, 100_000);

    let record = sim.completed_record(pid).expect("the fixture must finish");
    let result = record
        .normal_return
        .clone()
        .unwrap_or_else(|| panic!("the fixture must return: {record:?}"));
    assert!(
        matches!(result, DetachedTerm::Immediate(w) if w == RawWord::atom(atoms.intern("ok"))),
        "expected ok, got: {result:?}"
    );
}
