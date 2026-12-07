#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! `prim_buffer:copying_read/2` through the ordinary BIF dispatcher under a binary quota,
//! reached as OTP's own `prim_buffer:read/2` reaches it.
//!
//! The dispatcher rejects a result when the isolate is over its binary quota after the call,
//! so a read that has already dequeued its bytes would lose them to `system_limit`. Small
//! writes sit in the buffer's coalescing accumulator, which holds no quota-charged storage;
//! a read must not turn it into one.

use std::process::Command;
use std::sync::Arc;

use dreamvm_core_actor::DetachedTerm;
use dreamvm_core_code::CodeServer;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::SimCluster;
use dreamvm_core_heap::quota::{IsolateMemoryQuota, IsolateQuotaAccount, with_isolate_quota};
use dreamvm_core_word::AtomTable;

const SOURCE: &str = "-module(prim_buffer_quota_probe).\n\
    -export([read_one/0]).\n\
    read_one() ->\n\
    \x20   B = prim_buffer:new(),\n\
    \x20   Chunk = <<\"0123456789abcdef\">>,\n\
    \x20   ok = prim_buffer:write(B, [Chunk]),\n\
    \x20   ok = prim_buffer:write(B, [Chunk]),\n\
    \x20   ok = prim_buffer:write(B, [Chunk]),\n\
    \x20   ok = prim_buffer:write(B, [Chunk]),\n\
    \x20   64 = prim_buffer:size(B),\n\
    \x20   <<\"0\">> = prim_buffer:read(B, 1),\n\
    \x20   63 = prim_buffer:size(B),\n\
    \x20   <<\"123456789abcdef0\">> = prim_buffer:read(B, 16),\n\
    \x20   47.\n";

/// OTP's preloaded `prim_buffer`, whose `read/2` is the only caller of the private NIF leaf.
fn preloaded_prim_buffer() -> Vec<u8> {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
    let erts = std::fs::read_dir(otp.root().join("lib"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("erts-"))
        })
        .expect("an erts library directory");
    std::fs::read(erts.join("ebin/prim_buffer.beam")).expect("preloaded prim_buffer.beam")
}

fn compile_probe() -> Vec<u8> {
    let scratch = std::env::temp_dir().join(format!("prim_buffer_quota_{}", std::process::id()));
    std::fs::create_dir_all(&scratch).unwrap();
    let erl = scratch.join("prim_buffer_quota_probe.erl");
    std::fs::write(&erl, SOURCE).unwrap();
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
    otp.require_canonical_beam()
        .expect("canonical C BEAM required");
    let status = Command::new(otp.executable("erlc").expect("erlc executable"))
        .args(["-o", scratch.to_str().unwrap(), erl.to_str().unwrap()])
        .env("ERL_CRASH_DUMP", "/dev/null")
        .status()
        .expect("erlc must execute");
    assert!(status.success(), "erlc failed");
    let beam = std::fs::read(scratch.join("prim_buffer_quota_probe.beam")).unwrap();
    std::fs::remove_dir_all(scratch).unwrap();
    beam
}

/// A 64-byte accumulator under a 32-byte binary quota: the one-byte read is an inline result,
/// so the dispatcher admits it and the queue keeps the other 63 bytes.
#[test]
fn copying_read_from_the_accumulator_charges_no_binary_quota() {
    let _ = dreamvm_bif_stdlib::core_bif_link_anchor();
    let beam = compile_probe();
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let mut code = CodeServer::new();
    for bytes in [preloaded_prim_buffer(), beam] {
        code.register_module(load_beam_module(&bytes, &atoms).expect("load .beam module"));
    }
    let mut cluster = SimCluster::with_code_and_atoms(1, 9, Arc::new(code), Arc::clone(&atoms));
    let pid = cluster.spawn_beam_mfa("prim_buffer_quota_probe", "read_one", &[]);
    let quota = IsolateQuotaAccount::new(IsolateMemoryQuota {
        max_binary_bytes: 32,
        ..IsolateMemoryQuota::unlimited()
    });
    with_isolate_quota(Some(&quota), || {
        cluster.run_until_quiescent(1_000, 4_000);
    });
    let record = cluster.completed_record(pid).expect("probe finished");
    assert_eq!(quota.last_refusal_kind(), None);
    if let Some((_, DetachedTerm::Immediate(reason))) = &record.uncaught_exception {
        let name = reason.as_atom().and_then(|id| atoms.resolve(id));
        panic!("the probe raised {name:?}");
    }
    assert!(record.uncaught_exception.is_none());
    match record.normal_return {
        Some(DetachedTerm::Immediate(w)) => assert_eq!(w.as_small(), Some(47)),
        other => panic!("unexpected return {other:?}"),
    }
}
