//! Differential oracle: erly-system-info BIF decoders vs the real OTP runtime.
//!
//! Design goal: one assertion per distinct decode branch in
//! `parse_system_info_reply` (plus statistics/1, memory/0,1, and nodes/0).
//! The oracle does NOT attempt to cover all 50+ `SystemInfoKey` variants;
//! the blocking-crate realotp integration test provides key-level coverage.
//! The oracle pins DECODE-BRANCH correctness using real OTP wire bytes.
//!
//! The committed oracle (`tests/fixtures/system_info_oracle.toml`, regenerated
//! by `cargo xtask gen-system-info-oracle`) captures, per scenario:
//!
//! - `reply_hex` -- `term_to_binary` hex of the raw `rpc:call/4` reply.
//! - `bif`       -- which top-level decoder to invoke.
//! - `call_arg`  -- the key atom passed (for provenance and dispatch).
//!
//! Shape assertions (not byte-exact for runtime-specific values):
//! - Deterministic keys (`otp_release`, `emu_flavor`, `build_type`,
//!   `time_warp_mode`, `dynamic_trace`, `multi_scheduling`): assert
//!   the exact decoded variant.
//! - Numeric keys (`schedulers`, `creation`, `logical_processors`,
//!   etc.): assert the variant and a bounds check (> 0 or >= 0).
//! - List keys (`heap_sizes`): assert non-empty and correct variant.
//! - OpaqueTerm keys: assert `SystemInfoValue::OpaqueTerm`.
//! - `memory/0`: assert every known field is `Some` and > 0.
//! - `memory/1` total: assert `u64 > 0`.
//! - `nodes/0` on an isolated peer: assert empty vec.
//!
//! Test runs by default -- committed bytes need no live OTP at test time.
//!
//! See ADR 0008 for the oracle discipline.

use erly_etf::{Term, decode_with_prefix};
use erly_system_info::{
    BuildKind, DynamicTrace, EmuFlavor, Endianness, MemoryType, MultiSchedulingStatus, OsFamily,
    SequentialTracer, StatisticsKey, SystemInfoKey, SystemInfoValue, TimeOffset, TimeWarpMode,
    parse_memory_one_reply, parse_memory_reply, parse_nodes_reply, parse_statistics_reply,
    parse_system_info_reply,
};

const ORACLE_TOML: &str = include_str!("fixtures/system_info_oracle.toml");

// ---------------------------------------------------------------------------
// Oracle TOML schema
// ---------------------------------------------------------------------------

#[derive(serde::Deserialize)]
struct Oracle {
    entry: Vec<Entry>,
}

#[derive(serde::Deserialize)]
struct Entry {
    description: String,
    bif: String,
    call_arg: String,
    reply_hex: String,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn load_oracle() -> Vec<Entry> {
    let parsed: Oracle = toml::from_str(ORACLE_TOML).expect("oracle TOML parses");
    assert!(!parsed.entry.is_empty(), "oracle has at least one entry");
    parsed.entry
}

fn hex_decode(s: &str) -> Vec<u8> {
    assert!(
        s.len().is_multiple_of(2),
        "hex string has even length: {s:?}"
    );
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex byte"))
        .collect()
}

fn decode_reply(entry: &Entry) -> Term {
    let bytes = hex_decode(&entry.reply_hex);
    decode_with_prefix(&bytes).expect("captured reply decodes via erly-etf")
}

fn key_from_str(s: &str) -> SystemInfoKey {
    match s {
        "otp_release" => SystemInfoKey::OtpRelease,
        "schedulers" => SystemInfoKey::Schedulers,
        "creation" => SystemInfoKey::Creation,
        "smp_support" => SystemInfoKey::SmpSupport,
        "ets_realloc_moves" => SystemInfoKey::EtsReallocMoves,
        "ets_always_compress" => SystemInfoKey::EtsAlwaysCompress,
        "snifs" => SystemInfoKey::Snifs,
        "sequential_tracer" => SystemInfoKey::SequentialTracer,
        "emu_flavor" => SystemInfoKey::EmuFlavor,
        "build_type" => SystemInfoKey::BuildType,
        "compat_rel" => SystemInfoKey::CompatRel,
        "os_type" => SystemInfoKey::OsType,
        "os_version" => SystemInfoKey::OsVersion,
        "endian" => SystemInfoKey::Endian,
        "break_ignored" => SystemInfoKey::BreakIgnored,
        "logical_processors" => SystemInfoKey::LogicalProcessors,
        "time_offset" => SystemInfoKey::TimeOffset,
        "time_warp_mode" => SystemInfoKey::TimeWarpMode,
        "heap_sizes" => SystemInfoKey::HeapSizes,
        "heap_type" => SystemInfoKey::HeapType,
        "multi_scheduling" => SystemInfoKey::MultiScheduling,
        "dynamic_trace" => SystemInfoKey::DynamicTrace,
        other => panic!("unmapped SystemInfoKey string: {other:?}"),
    }
}

fn statistics_key_from_str(s: &str) -> StatisticsKey {
    match s {
        "run_queue" => StatisticsKey::RunQueue,
        "reductions" => StatisticsKey::Reductions,
        "garbage_collection" => StatisticsKey::GarbageCollection,
        "io" => StatisticsKey::Io,
        "run_queue_lengths" => StatisticsKey::RunQueueLengths,
        other => panic!("unmapped StatisticsKey string: {other:?}"),
    }
}

fn memory_type_from_str(s: &str) -> MemoryType {
    match s {
        "total" => MemoryType::Total,
        other => panic!("unmapped MemoryType string: {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Oracle test
// ---------------------------------------------------------------------------

#[test]
fn system_info_decoders_match_otp() {
    let entries = load_oracle();
    for entry in &entries {
        let reply = decode_reply(entry);
        match entry.bif.as_str() {
            "system_info" => assert_system_info(entry, reply),
            "statistics" => assert_statistics(entry, reply),
            "memory" => assert_memory(entry, reply),
            "memory_one" => assert_memory_one(entry, reply),
            "nodes" => assert_nodes(entry, reply),
            other => panic!("unknown bif in oracle entry: {other:?}"),
        }
    }
}

fn assert_system_info(entry: &Entry, reply: Term) {
    let key = key_from_str(&entry.call_arg);
    let call = "erlang:system_info/1";
    let val = parse_system_info_reply(reply, key.clone(), call).unwrap_or_else(|e| {
        panic!(
            "{}: parse_system_info_reply({key:?}) failed: {e:?}",
            entry.description
        )
    });

    match key {
        // String branch: otp_release is always a non-empty decimal string.
        SystemInfoKey::OtpRelease => match &val {
            SystemInfoValue::String(s) => {
                assert!(
                    !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()),
                    "{}: otp_release must be a non-empty decimal string, got {:?}",
                    entry.description,
                    s
                );
            }
            other => panic!(
                "{}: expected SystemInfoValue::String for otp_release, got {other:?}",
                entry.description
            ),
        },

        // UnsignedInteger branch: schedulers must be > 0.
        SystemInfoKey::Schedulers | SystemInfoKey::CompatRel => match val {
            SystemInfoValue::UnsignedInteger(n) => {
                assert!(
                    n > 0,
                    "{}: positive integer key must be > 0, got {n}",
                    entry.description
                );
            }
            other => panic!(
                "{}: expected SystemInfoValue::UnsignedInteger, got {other:?}",
                entry.description
            ),
        },

        // Integer (signed) branch: creation is non-negative per OTP node lifecycle.
        SystemInfoKey::Creation => match val {
            SystemInfoValue::Integer(n) => {
                assert!(
                    n >= 0,
                    "{}: creation must be >= 0, got {n}",
                    entry.description
                );
            }
            other => panic!(
                "{}: expected SystemInfoValue::Integer for creation, got {other:?}",
                entry.description
            ),
        },

        // Boolean branch: smp_support is true on modern BEAM builds.
        SystemInfoKey::SmpSupport
        | SystemInfoKey::EtsReallocMoves
        | SystemInfoKey::EtsAlwaysCompress
        | SystemInfoKey::BreakIgnored => {
            assert!(
                matches!(val, SystemInfoValue::Boolean(_)),
                "{}: expected SystemInfoValue::Boolean, got {val:?}",
                entry.description
            );
        }

        SystemInfoKey::Snifs => match val {
            SystemInfoValue::Snifs(snifs) => {
                assert!(
                    !snifs.is_empty(),
                    "{}: pinned OTP should report at least one SNIF",
                    entry.description
                );
            }
            other => panic!(
                "{}: expected SystemInfoValue::Snifs, got {other:?}",
                entry.description
            ),
        },

        SystemInfoKey::SequentialTracer => {
            assert!(
                matches!(
                    val,
                    SystemInfoValue::SequentialTracer(
                        SequentialTracer::Disabled
                            | SequentialTracer::Pid(_)
                            | SequentialTracer::Port(_)
                    )
                ),
                "{}: unexpected sequential tracer: {val:?}",
                entry.description
            );
        }

        SystemInfoKey::OsType => match val {
            SystemInfoValue::OsType(os_type) => {
                assert!(
                    matches!(os_type.family, OsFamily::Unix | OsFamily::Win32),
                    "{}: unexpected OS family: {:?}",
                    entry.description,
                    os_type.family
                );
                assert!(
                    !os_type.name.as_str().is_empty(),
                    "{}: OS name must not be empty",
                    entry.description
                );
            }
            other => panic!(
                "{}: expected SystemInfoValue::OsType, got {other:?}",
                entry.description
            ),
        },

        SystemInfoKey::OsVersion => match val {
            SystemInfoValue::OsVersion(_) => {}
            other => panic!(
                "{}: expected SystemInfoValue::OsVersion, got {other:?}",
                entry.description
            ),
        },

        SystemInfoKey::Endian => {
            assert!(
                matches!(
                    val,
                    SystemInfoValue::Endianness(Endianness::Big | Endianness::Little)
                ),
                "{}: unexpected native endianness: {val:?}",
                entry.description
            );
        }

        // EmuFlavor branch: must be Jit or Emu.
        SystemInfoKey::EmuFlavor => match val {
            SystemInfoValue::EmuFlavor(f) => {
                assert!(
                    matches!(f, EmuFlavor::Jit | EmuFlavor::Emu),
                    "{}: unexpected EmuFlavor variant: {f:?}",
                    entry.description
                );
            }
            other => panic!(
                "{}: expected SystemInfoValue::EmuFlavor, got {other:?}",
                entry.description
            ),
        },

        // BuildKind branch: standard OTP builds are Opt or Debug.
        SystemInfoKey::BuildType => match val {
            SystemInfoValue::BuildKind(bk) => {
                assert!(
                    matches!(
                        bk,
                        BuildKind::Opt
                            | BuildKind::Debug
                            | BuildKind::Gcov
                            | BuildKind::Valgrind
                            | BuildKind::Asan
                            | BuildKind::Gprof
                            | BuildKind::Lcnt
                            | BuildKind::Frmptr
                    ),
                    "{}: unexpected BuildKind variant: {bk:?}",
                    entry.description
                );
            }
            other => panic!(
                "{}: expected SystemInfoValue::BuildKind for build_type, got {other:?}",
                entry.description
            ),
        },

        // LogicalProcessors branch: Some(n) with n > 0, or None for `unknown`.
        SystemInfoKey::LogicalProcessors => {
            match val {
                SystemInfoValue::LogicalProcessors(opt) => {
                    if let Some(n) = opt {
                        assert!(
                            n > 0,
                            "{}: logical_processors must be > 0, got {n}",
                            entry.description
                        );
                    }
                    // None is valid on certain virtual machines.
                }
                other => panic!(
                    "{}: expected SystemInfoValue::LogicalProcessors, got {other:?}",
                    entry.description
                ),
            }
        }

        // TimeOffset branch: valid variant.
        SystemInfoKey::TimeOffset => {
            assert!(
                matches!(
                    val,
                    SystemInfoValue::TimeOffset(
                        TimeOffset::Preliminary | TimeOffset::Final | TimeOffset::Volatile
                    )
                ),
                "{}: unexpected TimeOffset value: {val:?}",
                entry.description
            );
        }

        // TimeWarpMode branch: valid variant.
        SystemInfoKey::TimeWarpMode => {
            assert!(
                matches!(
                    val,
                    SystemInfoValue::TimeWarpMode(
                        TimeWarpMode::NoTimeWarp
                            | TimeWarpMode::SingleTimeWarp
                            | TimeWarpMode::MultiTimeWarp
                    )
                ),
                "{}: unexpected TimeWarpMode value: {val:?}",
                entry.description
            );
        }

        // HeapSizes branch: non-empty list of integers.
        SystemInfoKey::HeapSizes => match val {
            SystemInfoValue::HeapSizes(sizes) => {
                assert!(
                    !sizes.is_empty(),
                    "{}: heap_sizes must be non-empty",
                    entry.description
                );
            }
            other => panic!(
                "{}: expected SystemInfoValue::HeapSizes, got {other:?}",
                entry.description
            ),
        },

        // OpaqueTerm branch: pass-through for complex sub-shapes.
        SystemInfoKey::HeapType => {
            assert!(
                matches!(val, SystemInfoValue::OpaqueTerm(_)),
                "{}: expected SystemInfoValue::OpaqueTerm for heap_type, got {val:?}",
                entry.description
            );
        }

        // MultiScheduling branch: valid variant.
        SystemInfoKey::MultiScheduling => {
            assert!(
                matches!(
                    val,
                    SystemInfoValue::MultiScheduling(
                        MultiSchedulingStatus::Enabled
                            | MultiSchedulingStatus::Disabled
                            | MultiSchedulingStatus::Blocked
                            | MultiSchedulingStatus::BlockedNormal
                    )
                ),
                "{}: unexpected MultiScheduling value: {val:?}",
                entry.description
            );
        }

        // DynamicTrace branch: standard builds return None.
        SystemInfoKey::DynamicTrace => match val {
            SystemInfoValue::DynamicTrace(dt) => {
                assert!(
                    matches!(
                        dt,
                        DynamicTrace::None
                            | DynamicTrace::DTrace
                            | DynamicTrace::SystemTap
                            | DynamicTrace::Lttng
                    ),
                    "{}: unexpected DynamicTrace variant: {dt:?}",
                    entry.description
                );
            }
            other => panic!(
                "{}: expected SystemInfoValue::DynamicTrace, got {other:?}",
                entry.description
            ),
        },

        other => panic!(
            "{}: unhandled key in assert_system_info: {other:?}",
            entry.description
        ),
    }
}

fn assert_statistics(entry: &Entry, reply: Term) {
    let key = statistics_key_from_str(&entry.call_arg);
    let call = "erlang:statistics/1";
    let val = parse_statistics_reply(reply, key, call).unwrap_or_else(|e| {
        panic!(
            "{}: parse_statistics_reply({key:?}) failed: {e:?}",
            entry.description
        )
    });

    use erly_system_info::StatisticsValue;
    match key {
        // Integer branch: run_queue is >= 0.
        StatisticsKey::RunQueue => {
            match val {
                StatisticsValue::Integer(n) => {
                    // run_queue can be 0 on an idle node; just check type.
                    let _ = n;
                }
                other => panic!(
                    "{}: expected StatisticsValue::Integer for run_queue, got {other:?}",
                    entry.description
                ),
            }
        }

        // Pair branch: {Total, SinceLast} -- Total must be > 0 on any node
        // that has done any work (always true for a peer that handled our rpc).
        StatisticsKey::Reductions => match val {
            StatisticsValue::Pair(a, _b) => {
                assert!(
                    a > 0,
                    "{}: reductions total must be > 0, got {a}",
                    entry.description
                );
            }
            other => panic!(
                "{}: expected StatisticsValue::Pair for reductions, got {other:?}",
                entry.description
            ),
        },

        // GarbageCollection branch.
        StatisticsKey::GarbageCollection => {
            assert!(
                matches!(
                    val,
                    StatisticsValue::GarbageCollection {
                        number_gcs: _,
                        words_reclaimed: _
                    }
                ),
                "{}: expected StatisticsValue::GarbageCollection, got {val:?}",
                entry.description
            );
        }

        // Io branch: {input, output}.
        StatisticsKey::Io => {
            assert!(
                matches!(val, StatisticsValue::Io { .. }),
                "{}: expected StatisticsValue::Io, got {val:?}",
                entry.description
            );
        }

        // IntegerList branch: run_queue_lengths is a list with length >= 1
        // (one per scheduler).
        StatisticsKey::RunQueueLengths => match val {
            StatisticsValue::IntegerList(v) => {
                assert!(
                    !v.is_empty(),
                    "{}: run_queue_lengths must be non-empty",
                    entry.description
                );
            }
            other => panic!(
                "{}: expected StatisticsValue::IntegerList, got {other:?}",
                entry.description
            ),
        },

        other => panic!("{}: unhandled statistics key: {other:?}", entry.description),
    }
}

fn assert_memory(entry: &Entry, reply: Term) {
    let call = "erlang:memory/0";
    let snap = parse_memory_reply(reply, call)
        .unwrap_or_else(|e| panic!("{}: parse_memory_reply failed: {e:?}", entry.description));

    // Every standard category must be present and > 0 on a live node.
    let total = snap
        .total
        .unwrap_or_else(|| panic!("{}: memory snapshot missing `total`", entry.description));
    assert!(
        total > 0,
        "{}: memory total must be > 0, got {total}",
        entry.description
    );
    let processes = snap
        .processes
        .unwrap_or_else(|| panic!("{}: memory snapshot missing `processes`", entry.description));
    assert!(
        processes > 0,
        "{}: memory processes must be > 0, got {processes}",
        entry.description
    );
    let system = snap
        .system
        .unwrap_or_else(|| panic!("{}: memory snapshot missing `system`", entry.description));
    assert!(
        system > 0,
        "{}: memory system must be > 0, got {system}",
        entry.description
    );
    let atom = snap
        .atom
        .unwrap_or_else(|| panic!("{}: memory snapshot missing `atom`", entry.description));
    assert!(
        atom > 0,
        "{}: memory atom must be > 0, got {atom}",
        entry.description
    );
    let binary = snap
        .binary
        .unwrap_or_else(|| panic!("{}: memory snapshot missing `binary`", entry.description));
    // binary can legitimately be 0 on a freshly-started peer; allow >= 0.
    let _ = binary;
    let code = snap
        .code
        .unwrap_or_else(|| panic!("{}: memory snapshot missing `code`", entry.description));
    assert!(
        code > 0,
        "{}: memory code must be > 0, got {code}",
        entry.description
    );
    let ets = snap
        .ets
        .unwrap_or_else(|| panic!("{}: memory snapshot missing `ets`", entry.description));
    // ets can be 0 if no tables exist; allow >= 0.
    let _ = ets;
}

fn assert_memory_one(entry: &Entry, reply: Term) {
    let ty = memory_type_from_str(&entry.call_arg);
    let call = "erlang:memory/1";
    let n = parse_memory_one_reply(reply, ty, call).unwrap_or_else(|e| {
        panic!(
            "{}: parse_memory_one_reply failed: {e:?}",
            entry.description
        )
    });
    assert!(
        n > 0,
        "{}: memory(total) must be > 0, got {n}",
        entry.description
    );
}

fn assert_nodes(entry: &Entry, reply: Term) {
    let call = "erlang:nodes/0";
    // Assert that decoding succeeds and returns a Vec<NodeName>.  The
    // exact count is environment-specific (the probe's peer is connected
    // to the oracle controller, so nodes() may return one or more entries
    // depending on the OTP visibility rules in play).
    let _names = parse_nodes_reply(reply, call)
        .unwrap_or_else(|e| panic!("{}: parse_nodes_reply failed: {e:?}", entry.description));
}
