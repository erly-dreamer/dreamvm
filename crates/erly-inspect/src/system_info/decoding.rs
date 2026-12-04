//! Decoding of system-info BIF RPC replies.
//!
//! Entry points:
//! - [`parse_system_info_reply`]: decodes a single `system_info(Key)` reply.
//! - [`parse_statistics_reply`]: decodes a `statistics(Key)` reply.
//! - [`parse_memory_reply`]: decodes a `memory()` proplist reply.
//! - [`parse_memory_one_reply`]: decodes a `memory(Type)` integer reply.
//! - [`parse_nodes_reply`]: decodes a `nodes()` or `nodes(Filter)` list reply.
//! - [`parse_nodes_with_info_reply`]: decodes a `nodes(Filters, Opts)` map-list reply.
//! - [`parse_system_flag_reply`]: decodes a `system_flag(Flag, Value)` previous-value reply.

use crate::deps::erly_rpc::take_badrpc_reason;
use erly_etf::{
    BigInt, Sign, Term, decode_string as etf_decode_string, describe_term,
    expect_bool as etf_expect_bool, expect_list_ref as etf_expect_list_ref,
    expect_nonneg_integer as etf_expect_nonneg_integer, expect_tuple_ref as etf_expect_tuple_ref,
};
use erly_symbols::NodeName;

use crate::system_info::error::{ErrorKey, SystemInfoError, TermDescription};
use crate::system_info::keys::{
    MaxHeapSizeSettings, MemoryType, NodeFilter, NodesInfoOptions, StatisticsKey, SystemFlag,
    SystemInfoKey,
};
use crate::system_info::keys::{MultiSchedulingState, SystemFlagPrevious};
use crate::system_info::types::{
    BuildKind, DynamicTrace, EmuFlavor, Endianness, MemorySnapshot, MultiSchedulingStatus,
    NodeInfo, NodeTypeInfo, OsFamily, OsType, OsVersion, SchedulerWallTime, SequentialTracer, Snif,
    StatisticsValue, SystemInfo, SystemInfoValue, SystemLogger, TimeOffset, TimeWarpMode,
};

// ---------------------------------------------------------------------------
// system_info
// ---------------------------------------------------------------------------

/// Parse the reply term from `erlang:system_info(Key)`.
///
/// Returns `Ok(SystemInfoValue)` on success, or an error on shape mismatch.
pub fn parse_system_info_reply(
    mut term: Term,
    key: SystemInfoKey,
    call: &'static str,
) -> Result<SystemInfoValue, SystemInfoError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(SystemInfoError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match key {
        // String keys
        SystemInfoKey::SystemVersion
        | SystemInfoKey::OtpRelease
        | SystemInfoKey::Version
        | SystemInfoKey::SystemArchitecture
        | SystemInfoKey::Machine
        | SystemInfoKey::DriverVersion
        | SystemInfoKey::NifVersion => {
            let s = decode_string(&term, ErrorKey::SystemInfo(key), call)?;
            Ok(SystemInfoValue::String(s))
        }

        // Unsigned integer (count/limit/scheduler counts/etc.)
        SystemInfoKey::CompatRel
        | SystemInfoKey::ProcessCount
        | SystemInfoKey::ProcessLimit
        | SystemInfoKey::PortCount
        | SystemInfoKey::PortLimit
        | SystemInfoKey::AtomCount
        | SystemInfoKey::AtomLimit
        | SystemInfoKey::EtsCount
        | SystemInfoKey::EtsLimit
        | SystemInfoKey::Schedulers
        | SystemInfoKey::SchedulersOnline
        | SystemInfoKey::DirtyCpuSchedulers
        | SystemInfoKey::DirtyCpuSchedulersOnline
        | SystemInfoKey::DirtyIoSchedulers
        | SystemInfoKey::EndTime
        | SystemInfoKey::ThreadPoolSize => {
            let n = expect_nonneg_integer(&term, ErrorKey::SystemInfo(key), call)?;
            Ok(SystemInfoValue::UnsignedInteger(n))
        }

        // wordsize family: OTP declares `wordsize() = 4 | 8`
        // (erlang.erl:10505); any other value is a malformed reply.
        SystemInfoKey::Wordsize
        | SystemInfoKey::WordsizeInternal
        | SystemInfoKey::WordsizeExternal => {
            let n = expect_nonneg_integer(&term, ErrorKey::SystemInfo(key.clone()), call)?;
            if n != 4 && n != 8 {
                return Err(SystemInfoError::DecodeKey {
                    call,
                    key: ErrorKey::SystemInfo(key),
                    got: describe_u64(n),
                });
            }
            Ok(SystemInfoValue::UnsignedInteger(n))
        }

        // Node creation: the producer builds it from the unsigned epmd
        // creation (erl_bif_info.c builds an unsigned term), so a negative
        // reply is malformed. The value stays `Integer` for the public
        // surface; every real creation fits `i64` losslessly.
        SystemInfoKey::Creation => {
            let n = expect_nonneg_integer(&term, ErrorKey::SystemInfo(key.clone()), call)?;
            let n64 = i64::try_from(n).map_err(|_| SystemInfoError::DecodeKey {
                call,
                key: ErrorKey::SystemInfo(key),
                got: describe_u64(n),
            })?;
            Ok(SystemInfoValue::Integer(n64))
        }

        // Signed integer
        SystemInfoKey::StartTime => {
            let n = expect_integer(&term, ErrorKey::SystemInfo(key), call)?;
            Ok(SystemInfoValue::Integer(n))
        }

        // Boolean
        SystemInfoKey::SmpSupport
        | SystemInfoKey::TimeCorrection
        | SystemInfoKey::AsyncDist
        | SystemInfoKey::KernelPoll
        | SystemInfoKey::DebugCompiled
        | SystemInfoKey::EtsReallocMoves
        | SystemInfoKey::EtsAlwaysCompress
        | SystemInfoKey::BreakIgnored => {
            let b = expect_bool(&term, ErrorKey::SystemInfo(key), call)?;
            Ok(SystemInfoValue::Boolean(b))
        }

        // os_type: {unix | win32, OsNameAtom}
        SystemInfoKey::OsType => {
            let fields = expect_tuple_ref(&term, 2, ErrorKey::SystemInfo(key.clone()), call)?;
            let family = match expect_atom_str(
                &fields[0],
                ErrorKey::SystemInfo(key.clone()),
                call,
            )? {
                "unix" => OsFamily::Unix,
                "win32" => OsFamily::Win32,
                other => {
                    return Err(SystemInfoError::DecodeKey {
                        call,
                        key: ErrorKey::SystemInfo(key),
                        got: TermDescription::Atom(other.to_owned()),
                    });
                }
            };
            let name = match &fields[1] {
                Term::Atom(name) => name.clone(),
                other => {
                    return Err(SystemInfoError::DecodeKey {
                        call,
                        key: ErrorKey::SystemInfo(key),
                        got: describe_term(other),
                    });
                }
            };
            Ok(SystemInfoValue::OsType(OsType { family, name }))
        }

        // os_version: {Major, Minor, Release}
        SystemInfoKey::OsVersion => {
            let fields = expect_tuple_ref(&term, 3, ErrorKey::SystemInfo(key.clone()), call)?;
            Ok(SystemInfoValue::OsVersion(OsVersion {
                major: expect_nonneg_integer(
                    &fields[0],
                    ErrorKey::SystemInfo(key.clone()),
                    call,
                )?,
                minor: expect_nonneg_integer(
                    &fields[1],
                    ErrorKey::SystemInfo(key.clone()),
                    call,
                )?,
                release: expect_nonneg_integer(&fields[2], ErrorKey::SystemInfo(key), call)?,
            }))
        }

        // endian: big | little
        SystemInfoKey::Endian => {
            let endian =
                match expect_atom_str(&term, ErrorKey::SystemInfo(key.clone()), call)? {
                    "big" => Endianness::Big,
                    "little" => Endianness::Little,
                    other => {
                        return Err(SystemInfoError::DecodeKey {
                            call,
                            key: ErrorKey::SystemInfo(key),
                            got: TermDescription::Atom(other.to_owned()),
                        });
                    }
                };
            Ok(SystemInfoValue::Endianness(endian))
        }

        // emu_flavor
        SystemInfoKey::EmuFlavor => {
            let a = expect_system_info_atom_str(&term, &key, call)?;
            let f = match a {
                "emu" => EmuFlavor::Emu,
                "jit" => EmuFlavor::Jit,
                other => {
                    return Err(SystemInfoError::DecodeKey {
                        call,
                        key: ErrorKey::SystemInfo(key),
                        got: TermDescription::Atom(other.to_owned()),
                    });
                }
            };
            Ok(SystemInfoValue::EmuFlavor(f))
        }

        // emu_type / build_type
        SystemInfoKey::EmuType | SystemInfoKey::BuildType => {
            let a = expect_system_info_atom_str(&term, &key, call)?;
            let bk = decode_build_kind(a, key, call)?;
            Ok(SystemInfoValue::BuildKind(bk))
        }

        // logical_processors family: integer or atom `unknown`
        SystemInfoKey::LogicalProcessors
        | SystemInfoKey::LogicalProcessorsOnline
        | SystemInfoKey::LogicalProcessorsAvailable => match &term {
            Term::Atom(a) if a.as_str() == "unknown" => {
                Ok(SystemInfoValue::LogicalProcessors(None))
            }
            _ => {
                // OTP documents a positive count or the atom `unknown`
                // (erl_bif_info.c:3192-3199); zero is a malformed reply.
                let n = expect_system_info_nonneg_integer(&term, &key, call)?;
                if n == 0 {
                    return Err(SystemInfoError::DecodeKey {
                        call,
                        key: ErrorKey::SystemInfo(key),
                        got: describe_u64(n),
                    });
                }
                let n32 = u32::try_from(n).map_err(|_| SystemInfoError::DecodeKey {
                    call,
                    key: ErrorKey::SystemInfo(key),
                    got: describe_u64(n),
                })?;
                Ok(SystemInfoValue::LogicalProcessors(Some(n32)))
            }
        },

        // time_offset
        SystemInfoKey::TimeOffset => {
            let a = expect_system_info_atom_str(&term, &key, call)?;
            let to = match a {
                "preliminary" => TimeOffset::Preliminary,
                "final" => TimeOffset::Final,
                "volatile" => TimeOffset::Volatile,
                other => {
                    return Err(SystemInfoError::DecodeKey {
                        call,
                        key: ErrorKey::SystemInfo(key),
                        got: TermDescription::Atom(other.to_owned()),
                    });
                }
            };
            Ok(SystemInfoValue::TimeOffset(to))
        }

        // time_warp_mode
        SystemInfoKey::TimeWarpMode => {
            let a = expect_system_info_atom_str(&term, &key, call)?;
            let twm = match a {
                "no_time_warp" => TimeWarpMode::NoTimeWarp,
                "single_time_warp" => TimeWarpMode::SingleTimeWarp,
                "multi_time_warp" => TimeWarpMode::MultiTimeWarp,
                other => {
                    return Err(SystemInfoError::DecodeKey {
                        call,
                        key: ErrorKey::SystemInfo(key),
                        got: TermDescription::Atom(other.to_owned()),
                    });
                }
            };
            Ok(SystemInfoValue::TimeWarpMode(twm))
        }

        // heap_sizes: list of non-neg integers
        SystemInfoKey::HeapSizes => {
            let elems = expect_list_ref(
                &term,
                ErrorKey::SystemInfo(SystemInfoKey::HeapSizes),
                call,
            )?;
            let mut sizes = Vec::with_capacity(elems.len());
            for e in elems {
                sizes.push(expect_nonneg_integer(
                    e,
                    ErrorKey::SystemInfo(SystemInfoKey::HeapSizes),
                    call,
                )?);
            }
            Ok(SystemInfoValue::HeapSizes(sizes))
        }

        // ----- Widened keys -----

        // OpaqueTerm: complex sub-shapes deferred to caller-side decoders.
        SystemInfoKey::AllocatedAreas
        | SystemInfoKey::Allocator
        // {allocator, Alloc} and {allocator_sizes, Alloc} return allocator-specific
        // proplists. Typed reply decoder deferred; sub-shape is caller-specific.
        // Reference: erlang.erl:10419-10424; erl_bif_info.c:2508-2537.
        | SystemInfoKey::AllocatorInfo(_)
        | SystemInfoKey::AllocatorSizes(_)
        | SystemInfoKey::CCompilerUsed
        | SystemInfoKey::CheckIo
        | SystemInfoKey::CpuTopology
        // {cpu_topology, defined|detected|used} returns a nested topology term.
        // Typed reply decoder deferred; topology sub-shape is complex.
        // Reference: erlang.erl:10433; erl_bif_info.c:2541-2545.
        | SystemInfoKey::CpuTopologyVariant(_)
        | SystemInfoKey::DistCtrl
        | SystemInfoKey::Embedded3pps
        | SystemInfoKey::FullsweepAfter
        | SystemInfoKey::GarbageCollection
        | SystemInfoKey::HeapType
        | SystemInfoKey::MaxHeapSize
        | SystemInfoKey::MessageQueueData
        | SystemInfoKey::MinHeapSize
        | SystemInfoKey::MinBinVheapSize
        | SystemInfoKey::ModifiedTimingLevel
        | SystemInfoKey::MultiSchedulingBlockers
        | SystemInfoKey::NormalMultiSchedulingBlockers
        | SystemInfoKey::OsMonotonicTimeSource
        | SystemInfoKey::OsSystemTimeSource
        | SystemInfoKey::SchedulerBindType
        | SystemInfoKey::SchedulerBindings => Ok(SystemInfoValue::OpaqueTerm(term)),

        // alloc_util_allocators: list of atoms -- pass through as opaque since
        // the list element type is arbitrary atom and no typed list shape exists yet.
        SystemInfoKey::AllocUtilAllocators => Ok(SystemInfoValue::OpaqueTerm(term)),

        // Binary blobs
        SystemInfoKey::Dist
        | SystemInfoKey::Info
        | SystemInfoKey::Loaded
        | SystemInfoKey::Procs => Ok(SystemInfoValue::OpaqueTerm(term)),

        // cpu_quota: pos_integer() | unknown
        SystemInfoKey::CpuQuota => match &term {
            Term::Atom(a) if a.as_str() == "unknown" => Ok(SystemInfoValue::CpuQuota(None)),
            _ => {
                // OTP documents a positive integer or `unknown`; zero is a
                // malformed reply.
                let n = expect_system_info_nonneg_integer(&term, &key, call)?;
                if n == 0 {
                    return Err(SystemInfoError::DecodeKey {
                        call,
                        key: ErrorKey::SystemInfo(key),
                        got: describe_u64(n),
                    });
                }
                let n32 = u32::try_from(n).map_err(|_| SystemInfoError::DecodeKey {
                    call,
                    key: ErrorKey::SystemInfo(key),
                    got: describe_u64(n),
                })?;
                Ok(SystemInfoValue::CpuQuota(Some(n32)))
            }
        },

        // delayed_node_table_gc: infinity | non_neg_integer()
        SystemInfoKey::DelayedNodeTableGc => match &term {
            Term::Atom(a) if a.as_str() == "infinity" => {
                Ok(SystemInfoValue::DelayedNodeTableGc(None))
            }
            _ => {
                let n = expect_nonneg_integer(&term, ErrorKey::SystemInfo(key), call)?;
                Ok(SystemInfoValue::DelayedNodeTableGc(Some(n)))
            }
        },

        // dist_buf_busy_limit: non_neg_integer()
        SystemInfoKey::DistBufBusyLimit => {
            let n = expect_nonneg_integer(&term, ErrorKey::SystemInfo(key), call)?;
            Ok(SystemInfoValue::UnsignedInteger(n))
        }

        // dynamic_trace: none | dtrace | systemtap | lttng
        // (erlang.erl spec lists none|dtrace|systemtap; the C handler at
        // erts/emulator/beam/erl_bif_info.c:3458-3460 also returns am_lttng
        // when OTP is built with --with-dynamic-trace=lttng.)
        SystemInfoKey::DynamicTrace => {
            let a = expect_system_info_atom_str(&term, &key, call)?;
            let dt = match a {
                "none" => DynamicTrace::None,
                "dtrace" => DynamicTrace::DTrace,
                "systemtap" => DynamicTrace::SystemTap,
                "lttng" => DynamicTrace::Lttng,
                other => {
                    return Err(SystemInfoError::DecodeKey {
                        call,
                        key: ErrorKey::SystemInfo(key),
                        got: TermDescription::Atom(other.to_owned()),
                    });
                }
            };
            Ok(SystemInfoValue::DynamicTrace(dt))
        }

        // dynamic_trace_probes / eager_check_io / port_parallelism / threads
        SystemInfoKey::DynamicTraceProbes
        | SystemInfoKey::EagerCheckIo
        | SystemInfoKey::PortParallelism
        | SystemInfoKey::Threads => {
            let b = expect_bool(&term, ErrorKey::SystemInfo(key), call)?;
            Ok(SystemInfoValue::Boolean(b))
        }

        // snifs: [{Module, Function, Arity}]
        SystemInfoKey::Snifs => {
            let elements = expect_list_ref(&term, ErrorKey::SystemInfo(key.clone()), call)?;
            let mut snifs = Vec::with_capacity(elements.len());
            for element in elements {
                let fields =
                    expect_tuple_ref(element, 3, ErrorKey::SystemInfo(key.clone()), call)?;
                let module = match &fields[0] {
                    Term::Atom(atom) => atom.clone(),
                    other => {
                        return Err(SystemInfoError::DecodeKey {
                            call,
                            key: ErrorKey::SystemInfo(key),
                            got: describe_term(other),
                        });
                    }
                };
                let function = match &fields[1] {
                    Term::Atom(atom) => atom.clone(),
                    other => {
                        return Err(SystemInfoError::DecodeKey {
                            call,
                            key: ErrorKey::SystemInfo(key),
                            got: describe_term(other),
                        });
                    }
                };
                let arity = expect_nonneg_integer(
                    &fields[2],
                    ErrorKey::SystemInfo(key.clone()),
                    call,
                )?;
                let arity = u32::try_from(arity).map_err(|_| SystemInfoError::DecodeKey {
                    call,
                    key: ErrorKey::SystemInfo(key.clone()),
                    got: describe_term(&fields[2]),
                })?;
                snifs.push(Snif {
                    module,
                    function,
                    arity,
                });
            }
            Ok(SystemInfoValue::Snifs(snifs))
        }

        // sequential_tracer:
        // {sequential_tracer, false | pid() | port() | {module(), term()}}
        SystemInfoKey::SequentialTracer => {
            let fields = expect_tuple_ref(&term, 2, ErrorKey::SystemInfo(key.clone()), call)?;
            let label = expect_atom_str(&fields[0], ErrorKey::SystemInfo(key.clone()), call)?;
            if label != "sequential_tracer" {
                return Err(SystemInfoError::DecodeKey {
                    call,
                    key: ErrorKey::SystemInfo(key),
                    got: describe_term(&fields[0]),
                });
            }
            let tracer = match &fields[1] {
                Term::Atom(atom) if atom.as_str() == "false" => SequentialTracer::Disabled,
                Term::Pid(pid) => SequentialTracer::Pid(pid.clone()),
                Term::Port(port) => SequentialTracer::Port(port.clone()),
                // A loaded tracer module: `{Module, State}` per
                // `seq_trace:set_system_tracer/1`, with the state carried
                // opaquely.
                Term::Tuple(elements)
                    if elements.len() == 2 && matches!(&elements[0], Term::Atom(_)) =>
                {
                    let Term::Atom(module) = &elements[0] else {
                        unreachable!("checked atom above");
                    };
                    SequentialTracer::TracerModule {
                        module: module.clone(),
                        state: elements[1].clone(),
                    }
                }
                other => {
                    return Err(SystemInfoError::DecodeKey {
                        call,
                        key: ErrorKey::SystemInfo(key),
                        got: describe_term(other),
                    });
                }
            };
            Ok(SystemInfoValue::SequentialTracer(tracer))
        }

        // halt_flush_timeout: non_neg_integer() | infinity
        SystemInfoKey::HaltFlushTimeout => match &term {
            Term::Atom(a) if a.as_str() == "infinity" => {
                Ok(SystemInfoValue::HaltFlushTimeout(None))
            }
            _ => {
                let n = expect_nonneg_integer(&term, ErrorKey::SystemInfo(key), call)?;
                Ok(SystemInfoValue::HaltFlushTimeout(Some(n)))
            }
        },

        // multi_scheduling: disabled | blocked | blocked_normal | enabled
        SystemInfoKey::MultiScheduling => {
            let a = expect_system_info_atom_str(&term, &key, call)?;
            let ms = match a {
                "disabled" => MultiSchedulingStatus::Disabled,
                "blocked" => MultiSchedulingStatus::Blocked,
                "blocked_normal" => MultiSchedulingStatus::BlockedNormal,
                "enabled" => MultiSchedulingStatus::Enabled,
                other => {
                    return Err(SystemInfoError::DecodeKey {
                        call,
                        key: ErrorKey::SystemInfo(key),
                        got: TermDescription::Atom(other.to_owned()),
                    });
                }
            };
            Ok(SystemInfoValue::MultiScheduling(ms))
        }

        // outstanding_system_requests_limit / scheduler_id: positive per
        // OTP's declared domains (erlang.erl declares both pos_integer()).
        SystemInfoKey::OutstandingSystemRequestsLimit | SystemInfoKey::SchedulerId => {
            let n = expect_nonneg_integer(&term, ErrorKey::SystemInfo(key.clone()), call)?;
            if n == 0 {
                return Err(SystemInfoError::DecodeKey {
                    call,
                    key: ErrorKey::SystemInfo(key),
                    got: describe_u64(n),
                });
            }
            Ok(SystemInfoValue::UnsignedInteger(n))
        }

        // trace_control_word is a bit word: the whole nonnegative domain
        // is valid.
        SystemInfoKey::TraceControlWord => {
            let n = expect_nonneg_integer(&term, ErrorKey::SystemInfo(key), call)?;
            Ok(SystemInfoValue::UnsignedInteger(n))
        }

        // system_logger: logger | undefined | pid()
        SystemInfoKey::SystemLogger => {
            let sl = match &term {
                Term::Atom(a) if a.as_str() == "logger" => SystemLogger::Logger,
                Term::Atom(a) if a.as_str() == "undefined" => SystemLogger::Undefined,
                Term::Pid(p) => SystemLogger::Pid(p.clone()),
                other => {
                    return Err(SystemInfoError::DecodeKey {
                        call,
                        key: ErrorKey::SystemInfo(key),
                        got: describe_term(other),
                    });
                }
            };
            Ok(SystemInfoValue::SystemLogger(sl))
        }

        // tolerant_timeofday: enabled | disabled
        SystemInfoKey::TolerantTimeofday => {
            let a = expect_system_info_atom_str(&term, &key, call)?;
            let enabled = match a {
                "enabled" => true,
                "disabled" => false,
                other => {
                    return Err(SystemInfoError::DecodeKey {
                        call,
                        key: ErrorKey::SystemInfo(key),
                        got: TermDescription::Atom(other.to_owned()),
                    });
                }
            };
            Ok(SystemInfoValue::TolerantTimeofday(enabled))
        }

        // update_cpu_info: changed | unchanged
        SystemInfoKey::UpdateCpuInfo => {
            let a = expect_system_info_atom_str(&term, &key, call)?;
            let changed = match a {
                "changed" => true,
                "unchanged" => false,
                other => {
                    return Err(SystemInfoError::DecodeKey {
                        call,
                        key: ErrorKey::SystemInfo(key),
                        got: TermDescription::Atom(other.to_owned()),
                    });
                }
            };
            Ok(SystemInfoValue::UpdateCpuInfo(changed))
        }
    }
}

fn decode_build_kind(
    s: &str,
    key: SystemInfoKey,
    call: &'static str,
) -> Result<BuildKind, SystemInfoError> {
    match s {
        "opt" => Ok(BuildKind::Opt),
        "debug" => Ok(BuildKind::Debug),
        "gcov" => Ok(BuildKind::Gcov),
        "valgrind" => Ok(BuildKind::Valgrind),
        "asan" => Ok(BuildKind::Asan),
        "gprof" => Ok(BuildKind::Gprof),
        "lcnt" => Ok(BuildKind::Lcnt),
        "frmptr" => Ok(BuildKind::Frmptr),
        other => Err(SystemInfoError::DecodeKey {
            call,
            key: ErrorKey::SystemInfo(key),
            got: TermDescription::Atom(other.to_owned()),
        }),
    }
}

/// Apply a decoded `SystemInfoValue` to a `SystemInfo` struct.
///
/// Borrows `key` so callers that retain it for batch bookkeeping do not need
/// to clone parameterized key payloads solely to select an accumulator
/// field. Returns whether `key` projects into the aggregate at all:
/// opaque-term keys and the parameterized wordsize variants have no typed
/// field in [`SystemInfo`], so their decoded value is available only from
/// `parse_system_info_reply` directly. A projected key applies its value
/// when the value's variant matches the key's accumulator and reports
/// success regardless, since the variant pairing is guaranteed by the
/// per-key decoders.
pub fn apply_system_info_value(
    info: &mut SystemInfo,
    key: &SystemInfoKey,
    val: SystemInfoValue,
) -> bool {
    match key {
        SystemInfoKey::AllocatedAreas
        | SystemInfoKey::Allocator
        | SystemInfoKey::AllocatorInfo(_)
        | SystemInfoKey::AllocatorSizes(_)
        | SystemInfoKey::AllocUtilAllocators
        | SystemInfoKey::CCompilerUsed
        | SystemInfoKey::CheckIo
        | SystemInfoKey::CpuTopology
        | SystemInfoKey::CpuTopologyVariant(_)
        | SystemInfoKey::Dist
        | SystemInfoKey::DistCtrl
        | SystemInfoKey::Embedded3pps
        | SystemInfoKey::FullsweepAfter
        | SystemInfoKey::GarbageCollection
        | SystemInfoKey::HeapType
        | SystemInfoKey::Info
        | SystemInfoKey::Loaded
        | SystemInfoKey::MaxHeapSize
        | SystemInfoKey::MessageQueueData
        | SystemInfoKey::MinHeapSize
        | SystemInfoKey::MinBinVheapSize
        | SystemInfoKey::ModifiedTimingLevel
        | SystemInfoKey::MultiSchedulingBlockers
        | SystemInfoKey::NormalMultiSchedulingBlockers
        | SystemInfoKey::OsMonotonicTimeSource
        | SystemInfoKey::OsSystemTimeSource
        | SystemInfoKey::Procs
        | SystemInfoKey::SchedulerBindType
        | SystemInfoKey::SchedulerBindings
        // Parameterized wordsize variants are per-call; not projected into SystemInfo.
        | SystemInfoKey::WordsizeInternal
        | SystemInfoKey::WordsizeExternal => false,
        _ => {
            apply_projected_system_info_value(info, key, val);
            true
        }
    }
}

/// Apply a decoded value for a key known to project into the aggregate.
fn apply_projected_system_info_value(
    info: &mut SystemInfo,
    key: &SystemInfoKey,
    val: SystemInfoValue,
) {
    match key {
        SystemInfoKey::SystemVersion => {
            if let SystemInfoValue::String(s) = val {
                info.system_version = Some(s);
            }
        }
        SystemInfoKey::OtpRelease => {
            if let SystemInfoValue::String(s) = val {
                info.otp_release = Some(s);
            }
        }
        SystemInfoKey::Version => {
            if let SystemInfoValue::String(s) = val {
                info.version = Some(s);
            }
        }
        SystemInfoKey::SystemArchitecture => {
            if let SystemInfoValue::String(s) = val {
                info.system_architecture = Some(s);
            }
        }
        SystemInfoKey::Machine => {
            if let SystemInfoValue::String(s) = val {
                info.machine = Some(s);
            }
        }
        SystemInfoKey::DriverVersion => {
            if let SystemInfoValue::String(s) = val {
                info.driver_version = Some(s);
            }
        }
        SystemInfoKey::NifVersion => {
            if let SystemInfoValue::String(s) = val {
                info.nif_version = Some(s);
            }
        }
        SystemInfoKey::EmuFlavor => {
            if let SystemInfoValue::EmuFlavor(f) = val {
                info.emu_flavor = Some(f);
            }
        }
        SystemInfoKey::EmuType => {
            if let SystemInfoValue::BuildKind(bk) = val {
                info.emu_type = Some(bk);
            }
        }
        SystemInfoKey::BuildType => {
            if let SystemInfoValue::BuildKind(bk) = val {
                info.build_type = Some(bk);
            }
        }
        SystemInfoKey::CompatRel => {
            if let SystemInfoValue::UnsignedInteger(n) = val {
                info.compat_rel = Some(n);
            }
        }
        SystemInfoKey::OsType => {
            if let SystemInfoValue::OsType(os_type) = val {
                info.os_type = Some(os_type);
            }
        }
        SystemInfoKey::OsVersion => {
            if let SystemInfoValue::OsVersion(version) = val {
                info.os_version = Some(version);
            }
        }
        SystemInfoKey::Endian => {
            if let SystemInfoValue::Endianness(endian) = val {
                info.endianness = Some(endian);
            }
        }
        SystemInfoKey::BreakIgnored => {
            if let SystemInfoValue::Boolean(ignored) = val {
                info.break_ignored = Some(ignored);
            }
        }
        SystemInfoKey::ProcessCount => {
            if let SystemInfoValue::UnsignedInteger(n) = val {
                info.process_count = Some(n);
            }
        }
        SystemInfoKey::ProcessLimit => {
            if let SystemInfoValue::UnsignedInteger(n) = val {
                info.process_limit = Some(n);
            }
        }
        SystemInfoKey::PortCount => {
            if let SystemInfoValue::UnsignedInteger(n) = val {
                info.port_count = Some(n);
            }
        }
        SystemInfoKey::PortLimit => {
            if let SystemInfoValue::UnsignedInteger(n) = val {
                info.port_limit = Some(n);
            }
        }
        SystemInfoKey::AtomCount => {
            if let SystemInfoValue::UnsignedInteger(n) = val {
                info.atom_count = Some(n);
            }
        }
        SystemInfoKey::AtomLimit => {
            if let SystemInfoValue::UnsignedInteger(n) = val {
                info.atom_limit = Some(n);
            }
        }
        SystemInfoKey::EtsCount => {
            if let SystemInfoValue::UnsignedInteger(n) = val {
                info.ets_count = Some(n);
            }
        }
        SystemInfoKey::EtsLimit => {
            if let SystemInfoValue::UnsignedInteger(n) = val {
                info.ets_limit = Some(n);
            }
        }
        SystemInfoKey::EtsReallocMoves => {
            if let SystemInfoValue::Boolean(b) = val {
                info.ets_realloc_moves = Some(b);
            }
        }
        SystemInfoKey::EtsAlwaysCompress => {
            if let SystemInfoValue::Boolean(b) = val {
                info.ets_always_compress = Some(b);
            }
        }
        SystemInfoKey::Schedulers => {
            if let SystemInfoValue::UnsignedInteger(n) = val {
                info.schedulers = Some(n);
            }
        }
        SystemInfoKey::SchedulersOnline => {
            if let SystemInfoValue::UnsignedInteger(n) = val {
                info.schedulers_online = Some(n);
            }
        }
        SystemInfoKey::LogicalProcessors => {
            if let SystemInfoValue::LogicalProcessors(v) = val {
                info.logical_processors = Some(v);
            }
        }
        SystemInfoKey::LogicalProcessorsOnline => {
            if let SystemInfoValue::LogicalProcessors(v) = val {
                info.logical_processors_online = Some(v);
            }
        }
        SystemInfoKey::LogicalProcessorsAvailable => {
            if let SystemInfoValue::LogicalProcessors(v) = val {
                info.logical_processors_available = Some(v);
            }
        }
        SystemInfoKey::DirtyCpuSchedulers => {
            if let SystemInfoValue::UnsignedInteger(n) = val {
                info.dirty_cpu_schedulers = Some(n);
            }
        }
        SystemInfoKey::DirtyCpuSchedulersOnline => {
            if let SystemInfoValue::UnsignedInteger(n) = val {
                info.dirty_cpu_schedulers_online = Some(n);
            }
        }
        SystemInfoKey::DirtyIoSchedulers => {
            if let SystemInfoValue::UnsignedInteger(n) = val {
                info.dirty_io_schedulers = Some(n);
            }
        }
        SystemInfoKey::SmpSupport => {
            if let SystemInfoValue::Boolean(b) = val {
                info.smp_support = Some(b);
            }
        }
        SystemInfoKey::Wordsize => {
            if let SystemInfoValue::UnsignedInteger(n) = val {
                info.wordsize = Some(n);
            }
        }
        SystemInfoKey::HeapSizes => {
            if let SystemInfoValue::HeapSizes(v) = val {
                info.heap_sizes = Some(v);
            }
        }
        SystemInfoKey::Creation => {
            if let SystemInfoValue::Integer(n) = val {
                info.creation = Some(n);
            }
        }
        SystemInfoKey::StartTime => {
            if let SystemInfoValue::Integer(n) = val {
                info.start_time = Some(n);
            }
        }
        SystemInfoKey::EndTime => {
            if let SystemInfoValue::UnsignedInteger(n) = val {
                info.end_time = Some(n);
            }
        }
        SystemInfoKey::TimeCorrection => {
            if let SystemInfoValue::Boolean(b) = val {
                info.time_correction = Some(b);
            }
        }
        SystemInfoKey::TimeOffset => {
            if let SystemInfoValue::TimeOffset(to) = val {
                info.time_offset = Some(to);
            }
        }
        SystemInfoKey::TimeWarpMode => {
            if let SystemInfoValue::TimeWarpMode(twm) = val {
                info.time_warp_mode = Some(twm);
            }
        }
        SystemInfoKey::AsyncDist => {
            if let SystemInfoValue::Boolean(b) = val {
                info.async_dist = Some(b);
            }
        }
        SystemInfoKey::KernelPoll => {
            if let SystemInfoValue::Boolean(b) = val {
                info.kernel_poll = Some(b);
            }
        }
        SystemInfoKey::DebugCompiled => {
            if let SystemInfoValue::Boolean(b) = val {
                info.debug_compiled = Some(b);
            }
        }
        SystemInfoKey::ThreadPoolSize => {
            if let SystemInfoValue::UnsignedInteger(n) = val {
                info.thread_pool_size = Some(n);
            }
        }

        // Widened keys -- typed fields where possible, ignored if value shape mismatch.
        SystemInfoKey::CpuQuota => {
            if let SystemInfoValue::CpuQuota(v) = val {
                info.cpu_quota = Some(v);
            }
        }
        SystemInfoKey::DelayedNodeTableGc => {
            if let SystemInfoValue::DelayedNodeTableGc(v) = val {
                info.delayed_node_table_gc = Some(v);
            }
        }
        SystemInfoKey::DistBufBusyLimit => {
            if let SystemInfoValue::UnsignedInteger(n) = val {
                info.dist_buf_busy_limit = Some(n);
            }
        }
        SystemInfoKey::DynamicTrace => {
            if let SystemInfoValue::DynamicTrace(dt) = val {
                info.dynamic_trace = Some(dt);
            }
        }
        SystemInfoKey::DynamicTraceProbes => {
            if let SystemInfoValue::Boolean(b) = val {
                info.dynamic_trace_probes = Some(b);
            }
        }
        SystemInfoKey::EagerCheckIo => {
            if let SystemInfoValue::Boolean(b) = val {
                info.eager_check_io = Some(b);
            }
        }
        SystemInfoKey::HaltFlushTimeout => {
            if let SystemInfoValue::HaltFlushTimeout(v) = val {
                info.halt_flush_timeout = Some(v);
            }
        }
        SystemInfoKey::MultiScheduling => {
            if let SystemInfoValue::MultiScheduling(ms) = val {
                info.multi_scheduling = Some(ms);
            }
        }
        SystemInfoKey::OutstandingSystemRequestsLimit => {
            if let SystemInfoValue::UnsignedInteger(n) = val {
                info.outstanding_system_requests_limit = Some(n);
            }
        }
        SystemInfoKey::PortParallelism => {
            if let SystemInfoValue::Boolean(b) = val {
                info.port_parallelism = Some(b);
            }
        }
        SystemInfoKey::SchedulerId => {
            if let SystemInfoValue::UnsignedInteger(n) = val {
                info.scheduler_id = Some(n);
            }
        }
        SystemInfoKey::SequentialTracer => {
            if let SystemInfoValue::SequentialTracer(tracer) = val {
                info.sequential_tracer = Some(tracer);
            }
        }
        SystemInfoKey::Snifs => {
            if let SystemInfoValue::Snifs(snifs) = val {
                info.snifs = Some(snifs);
            }
        }
        SystemInfoKey::SystemLogger => {
            if let SystemInfoValue::SystemLogger(sl) = val {
                info.system_logger = Some(sl);
            }
        }
        SystemInfoKey::Threads => {
            if let SystemInfoValue::Boolean(b) = val {
                info.threads = Some(b);
            }
        }
        SystemInfoKey::TolerantTimeofday => {
            if let SystemInfoValue::TolerantTimeofday(b) = val {
                info.tolerant_timeofday = Some(b);
            }
        }
        SystemInfoKey::TraceControlWord => {
            if let SystemInfoValue::UnsignedInteger(n) = val {
                info.trace_control_word = Some(n);
            }
        }
        SystemInfoKey::UpdateCpuInfo => {
            if let SystemInfoValue::UpdateCpuInfo(b) = val {
                info.update_cpu_info = Some(b);
            }
        }

        // OpaqueTerm keys: no typed field in SystemInfo; value is available
        // from the per-key parse_system_info_reply result directly.
        SystemInfoKey::AllocatedAreas
        | SystemInfoKey::Allocator
        | SystemInfoKey::AllocatorInfo(_)
        | SystemInfoKey::AllocatorSizes(_)
        | SystemInfoKey::AllocUtilAllocators
        | SystemInfoKey::CCompilerUsed
        | SystemInfoKey::CheckIo
        | SystemInfoKey::CpuTopology
        | SystemInfoKey::CpuTopologyVariant(_)
        | SystemInfoKey::Dist
        | SystemInfoKey::DistCtrl
        | SystemInfoKey::Embedded3pps
        | SystemInfoKey::FullsweepAfter
        | SystemInfoKey::GarbageCollection
        | SystemInfoKey::HeapType
        | SystemInfoKey::Info
        | SystemInfoKey::Loaded
        | SystemInfoKey::MaxHeapSize
        | SystemInfoKey::MessageQueueData
        | SystemInfoKey::MinHeapSize
        | SystemInfoKey::MinBinVheapSize
        | SystemInfoKey::ModifiedTimingLevel
        | SystemInfoKey::MultiSchedulingBlockers
        | SystemInfoKey::NormalMultiSchedulingBlockers
        | SystemInfoKey::OsMonotonicTimeSource
        | SystemInfoKey::OsSystemTimeSource
        | SystemInfoKey::Procs
        | SystemInfoKey::SchedulerBindType
        | SystemInfoKey::SchedulerBindings
        | SystemInfoKey::WordsizeInternal
        | SystemInfoKey::WordsizeExternal => {
            // Unreachable through `apply_system_info_value`, which routes
            // these keys to its unprojected arm; retained so this match
            // stays exhaustive over the key enum.
        }
    }
}

// ---------------------------------------------------------------------------
// statistics
// ---------------------------------------------------------------------------

/// Parse the reply term from `erlang:statistics(Key)`.
///
/// Shapes OTP documents are checked, not just counted: the reserved zero in
/// `context_switches` and `garbage_collection`, the `input` and `output`
/// labels of `io`, one-based scheduler ids and `active <= total` in
/// `scheduler_wall_time` (OTP documents that active time never exceeds total
/// time and clamps dirty-scheduler samples), and the
/// list result of `microstate_accounting` are rejected with a decode error
/// when they differ.
pub fn parse_statistics_reply(
    mut term: Term,
    key: StatisticsKey,
    call: &'static str,
) -> Result<StatisticsValue, SystemInfoError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(SystemInfoError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match key {
        // Single integer
        StatisticsKey::RunQueue
        | StatisticsKey::TotalActiveTasks
        | StatisticsKey::TotalActiveTasksAll
        | StatisticsKey::TotalRunQueueLengths
        | StatisticsKey::TotalRunQueueLengthsAll => {
            let n = expect_nonneg_integer(&term, ErrorKey::Statistics(key), call)?;
            Ok(StatisticsValue::Integer(n))
        }

        // context_switches: {ContextSwitches, 0}
        StatisticsKey::ContextSwitches => {
            let elems = expect_tuple_ref(&term, 2, ErrorKey::Statistics(key), call)?;
            let a = expect_nonneg_integer(&elems[0], ErrorKey::Statistics(key), call)?;
            expect_reserved_zero(&elems[1], ErrorKey::Statistics(key), call)?;
            Ok(StatisticsValue::Pair(a, 0))
        }

        // 2-tuple pair
        StatisticsKey::ExactReductions
        | StatisticsKey::Reductions
        | StatisticsKey::Runtime
        | StatisticsKey::WallClock => {
            let elems = expect_tuple_ref(&term, 2, ErrorKey::Statistics(key), call)?;
            let a = expect_nonneg_integer(&elems[0], ErrorKey::Statistics(key), call)?;
            let b = expect_nonneg_integer(&elems[1], ErrorKey::Statistics(key), call)?;
            Ok(StatisticsValue::Pair(a, b))
        }

        // garbage_collection: {NumberGCs, WordsReclaimed, 0}
        StatisticsKey::GarbageCollection => {
            let elems = expect_tuple_ref(&term, 3, ErrorKey::Statistics(key), call)?;
            let ngcs = expect_nonneg_integer(&elems[0], ErrorKey::Statistics(key), call)?;
            let words = expect_nonneg_integer(&elems[1], ErrorKey::Statistics(key), call)?;
            expect_reserved_zero(&elems[2], ErrorKey::Statistics(key), call)?;
            Ok(StatisticsValue::GarbageCollection {
                number_gcs: ngcs,
                words_reclaimed: words,
            })
        }

        // io: {{input, N}, {output, N}}
        StatisticsKey::Io => {
            let elems = expect_tuple_ref(&term, 2, ErrorKey::Statistics(key), call)?;
            let in_tup = expect_tuple_ref(&elems[0], 2, ErrorKey::Statistics(key), call)?;
            let out_tup = expect_tuple_ref(&elems[1], 2, ErrorKey::Statistics(key), call)?;
            expect_label(&in_tup[0], "input", ErrorKey::Statistics(key), call)?;
            expect_label(&out_tup[0], "output", ErrorKey::Statistics(key), call)?;
            let input = expect_nonneg_integer(&in_tup[1], ErrorKey::Statistics(key), call)?;
            let output = expect_nonneg_integer(&out_tup[1], ErrorKey::Statistics(key), call)?;
            Ok(StatisticsValue::Io { input, output })
        }

        // Integer lists: run_queue_lengths, run_queue_lengths_all, active_tasks, active_tasks_all
        StatisticsKey::RunQueueLengths
        | StatisticsKey::RunQueueLengthsAll
        | StatisticsKey::ActiveTasks
        | StatisticsKey::ActiveTasksAll => {
            let elems = expect_list_ref(&term, ErrorKey::Statistics(key), call)?;
            let mut v = Vec::with_capacity(elems.len());
            for e in elems {
                v.push(expect_nonneg_integer(e, ErrorKey::Statistics(key), call)?);
            }
            Ok(StatisticsValue::IntegerList(v))
        }

        // scheduler_wall_time / scheduler_wall_time_all
        StatisticsKey::SchedulerWallTime | StatisticsKey::SchedulerWallTimeAll => match &term {
            Term::Atom(a) if a.as_str() == "undefined" => {
                Ok(StatisticsValue::SchedulerWallTime(None))
            }
            _ => {
                let elems = expect_list_ref(&term, ErrorKey::Statistics(key), call)?;
                let mut v = Vec::with_capacity(elems.len());
                for e in elems {
                    let tup = expect_tuple_ref(e, 3, ErrorKey::Statistics(key), call)?;
                    let id = expect_nonneg_integer(&tup[0], ErrorKey::Statistics(key), call)?;
                    if id == 0 {
                        return Err(SystemInfoError::DecodeKey {
                            call,
                            key: ErrorKey::Statistics(key),
                            got: TermDescription::Integer(0),
                        });
                    }
                    let active = expect_nonneg_integer(&tup[1], ErrorKey::Statistics(key), call)?;
                    let total = expect_nonneg_integer(&tup[2], ErrorKey::Statistics(key), call)?;
                    if active > total {
                        return Err(SystemInfoError::DecodeKey {
                            call,
                            key: ErrorKey::Statistics(key),
                            got: describe_term(&tup[1]),
                        });
                    }
                    v.push(SchedulerWallTime {
                        scheduler_id: id,
                        active_time: active,
                        total_time: total,
                    });
                }
                Ok(StatisticsValue::SchedulerWallTime(Some(v)))
            }
        },

        // microstate_accounting: [#{type => atom(), id => integer(), counters => #{...}}] | undefined
        StatisticsKey::MicrostateAccounting => match &term {
            Term::Atom(a) if a.as_str() == "undefined" => {
                Ok(StatisticsValue::MicrostateAccounting(None))
            }
            _ => {
                expect_list_ref(&term, ErrorKey::Statistics(key), call)?;
                Ok(StatisticsValue::MicrostateAccounting(Some(term)))
            }
        },
    }
}

// ---------------------------------------------------------------------------
// memory
// ---------------------------------------------------------------------------

/// Parse the reply from `erlang:memory/0` -- a proplist of all categories.
///
/// Unknown keys from newer OTP releases are silently ignored. A known
/// category missing from the reply leaves its field `None`: the snapshot
/// type documents partial population as representable. A repeated
/// category resolves first-occurrence-wins (OTP's proplist lookup
/// convention, matching `parse_count_children_reply`); the duplicate's
/// value is skipped before decoding so a later malformed row cannot fail
/// a reply whose category was already decoded.
pub fn parse_memory_reply(
    mut term: Term,
    call: &'static str,
) -> Result<MemorySnapshot, SystemInfoError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(SystemInfoError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    let elems =
        expect_list_ref(&term, ErrorKey::Memory(MemoryType::Total), call).map_err(|_| {
            SystemInfoError::UnexpectedReply {
                call,
                term: Box::new(term.clone()),
            }
        })?;
    let mut snap = MemorySnapshot::default();
    for e in elems {
        let tup =
            expect_tuple_ref(e, 2, ErrorKey::Memory(MemoryType::Total), call).map_err(|_| {
                SystemInfoError::UnexpectedReply {
                    call,
                    term: Box::new(e.clone()),
                }
            })?;
        let key_atom = match &tup[0] {
            Term::Atom(a) => a.as_str(),
            _ => {
                return Err(SystemInfoError::UnexpectedReply {
                    call,
                    term: Box::new(e.clone()),
                });
            }
        };
        let slot = match key_atom {
            "total" => &mut snap.total,
            "processes" => &mut snap.processes,
            "processes_used" => &mut snap.processes_used,
            "system" => &mut snap.system,
            "atom" => &mut snap.atom,
            "atom_used" => &mut snap.atom_used,
            "binary" => &mut snap.binary,
            "code" => &mut snap.code,
            "ets" => &mut snap.ets,
            // Unknown keys from newer OTP releases are ignored unvalidated.
            _ => continue,
        };
        if slot.is_some() {
            // First occurrence wins; skip before decoding the duplicate's
            // value so a later malformed row cannot fail the reply.
            continue;
        }
        *slot = Some(expect_nonneg_integer(
            &tup[1],
            ErrorKey::Memory(MemoryType::Total),
            call,
        )?);
    }
    Ok(snap)
}

/// Parse the reply from `erlang:memory(Type)` -- a single integer.
pub fn parse_memory_one_reply(
    mut term: Term,
    ty: MemoryType,
    call: &'static str,
) -> Result<u64, SystemInfoError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(SystemInfoError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    expect_nonneg_integer(&term, ErrorKey::Memory(ty), call)
}

// ---------------------------------------------------------------------------
// nodes
// ---------------------------------------------------------------------------

/// Parse the reply from `erlang:nodes/0` or `erlang:nodes(Filter)`.
///
/// Returns a list of `NodeName` values. The reply must be a proper
/// list: the pinned OTP producers cons node atoms onto `nil`, so a
/// nonempty terminal tail is a malformed reply and is rejected rather
/// than silently dropped.
pub fn parse_nodes_reply(
    mut term: Term,
    call: &'static str,
) -> Result<Vec<NodeName>, SystemInfoError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(SystemInfoError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match &term {
        Term::Nil => return Ok(Vec::new()),
        Term::List { tail, .. } if matches!(tail.as_ref(), Term::Nil) => {}
        // The pinned OTP producers cons node atoms onto `nil`, so the
        // reply must be a proper list. Report the reply as received,
        // malformed tail included, rather than silently dropping it.
        other => {
            return Err(SystemInfoError::UnexpectedReply {
                call,
                term: Box::new(other.clone()),
            });
        }
    }
    let Term::List { elements, .. } = &mut term else {
        unreachable!("validated proper list above");
    };
    let elements: Vec<Term> = std::mem::take(elements);
    let mut names = Vec::with_capacity(elements.len());
    for e in &elements {
        let a = match e {
            Term::Atom(a) => a.as_str(),
            other => {
                return Err(SystemInfoError::DecodeKey {
                    call,
                    key: ErrorKey::Nodes,
                    got: describe_term(other),
                });
            }
        };
        match NodeName::parse(a) {
            Ok(n) => names.push(n),
            Err(_) => {
                return Err(SystemInfoError::DecodeKey {
                    call,
                    key: ErrorKey::Nodes,
                    got: TermDescription::Atom(a.to_owned()),
                });
            }
        }
    }
    Ok(names)
}

/// Parse the reply from `erlang:nodes(Filters, Opts)` -- a list of
/// `{NodeName, #{connection_id => _, node_type => _}}` pairs.
///
/// Like `parse_nodes_reply`, the reply must be a proper list; a
/// nonempty terminal tail is rejected. OTP builds the metadata slot
/// as a map for every requested (and, for the map-option route, every
/// emitted) row, so the map carrier is validated independently of
/// which fields the caller asked the projection to populate. A
/// requested field that the map omits, or that carries a value of the
/// wrong type, is a decode error: the pinned producers insert every
/// requested key into every row.
pub fn parse_nodes_with_info_reply(
    mut term: Term,
    _filter: &NodeFilter,
    opts: &NodesInfoOptions,
    call: &'static str,
) -> Result<Vec<NodeInfo>, SystemInfoError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(SystemInfoError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    match &term {
        Term::Nil => return Ok(Vec::new()),
        Term::List { tail, .. } if matches!(tail.as_ref(), Term::Nil) => {}
        // Like `parse_nodes_reply`, the reply must be a proper list;
        // report the reply as received rather than dropping its tail.
        other => {
            return Err(SystemInfoError::UnexpectedReply {
                call,
                term: Box::new(other.clone()),
            });
        }
    }
    let Term::List { elements, .. } = &mut term else {
        unreachable!("validated proper list above");
    };
    let elements: Vec<Term> = std::mem::take(elements);
    let mut result = Vec::with_capacity(elements.len());
    for e in elements {
        if !matches!(&e, Term::Tuple(t) if t.len() == 2) {
            return Err(SystemInfoError::UnexpectedReply {
                call,
                term: Box::new(e),
            });
        }
        let Term::Tuple(tup) = &e else {
            unreachable!("validated nodes-with-info tuple");
        };
        let node_atom = match &tup[0] {
            Term::Atom(a) => a.as_str(),
            other => {
                return Err(SystemInfoError::DecodeKey {
                    call,
                    key: ErrorKey::Nodes,
                    got: describe_term(other),
                });
            }
        };
        let name = match NodeName::parse(node_atom) {
            Ok(n) => n,
            Err(_) => {
                return Err(SystemInfoError::DecodeKey {
                    call,
                    key: ErrorKey::Nodes,
                    got: TermDescription::Atom(node_atom.to_owned()),
                });
            }
        };
        let info_map = &tup[1];
        if !matches!(info_map, Term::Map(_)) {
            return Err(SystemInfoError::DecodeKey {
                call,
                key: ErrorKey::Nodes,
                got: describe_term(info_map),
            });
        }
        let missing_key = || SystemInfoError::DecodeKey {
            call,
            key: ErrorKey::Nodes,
            got: describe_term(info_map),
        };
        let connection_id = if opts.connection_id {
            let v = map_get(info_map, "connection_id").ok_or_else(missing_key)?;
            Some(match v {
                Term::Atom(a) if a.as_str() == "undefined" => None,
                t => {
                    let n = expect_integer(t, ErrorKey::Nodes, call)?;
                    Some(n)
                }
            })
        } else {
            None
        };
        let node_type = if opts.node_type {
            let v = map_get(info_map, "node_type").ok_or_else(missing_key)?;
            let Term::Atom(a) = v else {
                return Err(SystemInfoError::DecodeKey {
                    call,
                    key: ErrorKey::Nodes,
                    got: describe_term(v),
                });
            };
            let nt = match a.as_str() {
                "visible" => NodeTypeInfo::Visible,
                "hidden" => NodeTypeInfo::Hidden,
                "this" => NodeTypeInfo::This,
                "known" => NodeTypeInfo::Known,
                other => {
                    return Err(SystemInfoError::DecodeKey {
                        call,
                        key: ErrorKey::Nodes,
                        got: TermDescription::Atom(other.to_owned()),
                    });
                }
            };
            Some(nt)
        } else {
            None
        };
        result.push(NodeInfo {
            name,
            connection_id,
            node_type,
        });
    }
    Ok(result)
}

// ---------------------------------------------------------------------------
// system_flag
// ---------------------------------------------------------------------------

/// Parse the reply from `erlang:system_flag(Flag, Value)`.
///
/// The BIF returns the previous value directly (not wrapped in `{ok, ...}`).
pub fn parse_system_flag_reply(
    mut term: Term,
    flag: &SystemFlag,
    call: &'static str,
) -> Result<SystemFlagPrevious, SystemInfoError> {
    if let Some(reason) = take_badrpc_reason(&mut term) {
        return Err(SystemInfoError::BadRpc {
            call,
            reason: Box::new(reason),
        });
    }
    let flag_name = flag.flag_name();
    match flag {
        SystemFlag::SchedulerWallTime(_) | SystemFlag::MicrostateAccounting(_) => {
            // Previous value is a boolean atom.
            let b = expect_bool(&term, ErrorKey::SystemFlag(flag_name), call)?;
            Ok(SystemFlagPrevious::Boolean(b))
        }
        SystemFlag::MultiScheduling(_) => {
            // Previous value is one of: blocked, blocked_normal, disabled, enabled.
            // The spec at erlang.erl:9944 lists only blocked|disabled|enabled, but
            // bif.c:4980-4986 and :5431 also return am_blocked_normal; the C runtime
            // is authoritative here (OTP doc/runtime drift).
            let a = expect_atom_str(&term, ErrorKey::SystemFlag(flag_name), call)?;
            let state = match a {
                "blocked" => MultiSchedulingState::Blocked,
                "blocked_normal" => MultiSchedulingState::BlockedNormal,
                "disabled" => MultiSchedulingState::Disabled,
                "enabled" => MultiSchedulingState::Enabled,
                other => {
                    return Err(SystemInfoError::DecodeKey {
                        call,
                        key: ErrorKey::SystemFlag(flag_name),
                        got: TermDescription::Atom(other.to_owned()),
                    });
                }
            };
            Ok(SystemFlagPrevious::MultiSchedulingState(state))
        }
        SystemFlag::MaxHeapSize(_) => {
            let settings = parse_max_heap_size_settings(&term, flag_name, call)?;
            Ok(SystemFlagPrevious::MaxHeapSize(settings))
        }
        SystemFlag::TimeOffsetFinalize => {
            let a = expect_atom_str(&term, ErrorKey::SystemFlag(flag_name), call)?;
            let offset = match a {
                "preliminary" => TimeOffset::Preliminary,
                "final" => TimeOffset::Final,
                "volatile" => TimeOffset::Volatile,
                other => {
                    return Err(SystemInfoError::DecodeKey {
                        call,
                        key: ErrorKey::SystemFlag(flag_name),
                        got: TermDescription::Atom(other.to_owned()),
                    });
                }
            };
            Ok(SystemFlagPrevious::TimeOffset(offset))
        }
        SystemFlag::BacktraceDepth(_)
        | SystemFlag::FullsweepAfter(_)
        | SystemFlag::MinHeapSize(_)
        | SystemFlag::MinBinVHeapSize(_)
        | SystemFlag::SchedulersOnline(_)
        | SystemFlag::DirtyCpuSchedulersOnline(_)
        | SystemFlag::OutstandingSystemRequestsLimit(_)
        | SystemFlag::TraceControlWord(_) => {
            // Previous value is an unsigned integer.
            let n = expect_nonneg_integer(&term, ErrorKey::SystemFlag(flag_name), call)?;
            Ok(SystemFlagPrevious::UnsignedInteger(n))
        }
    }
}

fn parse_max_heap_size_settings(
    term: &Term,
    flag_name: &'static str,
    call: &'static str,
) -> Result<MaxHeapSizeSettings, SystemInfoError> {
    if !matches!(term, Term::Map(_)) {
        return Err(SystemInfoError::DecodeKey {
            call,
            key: ErrorKey::SystemFlag(flag_name),
            got: describe_term(term),
        });
    }
    let value = |name| {
        map_get(term, name).ok_or_else(|| SystemInfoError::DecodeKey {
            call,
            key: ErrorKey::SystemFlag(flag_name),
            got: describe_term(term),
        })
    };
    Ok(MaxHeapSizeSettings {
        size: expect_nonneg_integer(value("size")?, ErrorKey::SystemFlag(flag_name), call)?,
        kill: expect_bool(value("kill")?, ErrorKey::SystemFlag(flag_name), call)?,
        error_logger: expect_bool(
            value("error_logger")?,
            ErrorKey::SystemFlag(flag_name),
            call,
        )?,
        include_shared_binaries: expect_bool(
            value("include_shared_binaries")?,
            ErrorKey::SystemFlag(flag_name),
            call,
        )?,
    })
}

// ---------------------------------------------------------------------------
// Primitive helpers
// ---------------------------------------------------------------------------

fn expect_atom_str<'a>(
    t: &'a Term,
    key: ErrorKey,
    call: &'static str,
) -> Result<&'a str, SystemInfoError> {
    // Reimplement on canonical expect_atom: extract atom then return &str.
    // Keeps the crate-specific &str return type that call sites rely on.
    match t {
        Term::Atom(a) => Ok(a.as_str()),
        other => Err(SystemInfoError::DecodeKey {
            call,
            key,
            got: describe_term(other),
        }),
    }
}

fn expect_system_info_atom_str<'a>(
    t: &'a Term,
    key: &SystemInfoKey,
    call: &'static str,
) -> Result<&'a str, SystemInfoError> {
    match t {
        Term::Atom(atom) => Ok(atom.as_str()),
        other => Err(SystemInfoError::DecodeKey {
            call,
            key: ErrorKey::SystemInfo(key.clone()),
            got: describe_term(other),
        }),
    }
}

/// Require a reserved tuple slot that OTP always fills with the integer zero.
fn expect_reserved_zero(
    t: &Term,
    key: ErrorKey,
    call: &'static str,
) -> Result<(), SystemInfoError> {
    match expect_nonneg_integer(t, key.clone(), call)? {
        0 => Ok(()),
        _ => Err(SystemInfoError::DecodeKey {
            call,
            key,
            got: describe_term(t),
        }),
    }
}

/// Require the atom label OTP places at the head of a tagged tuple.
fn expect_label(
    t: &Term,
    label: &str,
    key: ErrorKey,
    call: &'static str,
) -> Result<(), SystemInfoError> {
    if expect_atom_str(t, key.clone(), call)? == label {
        Ok(())
    } else {
        Err(SystemInfoError::DecodeKey {
            call,
            key,
            got: describe_term(t),
        })
    }
}

fn expect_bool(t: &Term, key: ErrorKey, call: &'static str) -> Result<bool, SystemInfoError> {
    etf_expect_bool(t).map_err(|got| SystemInfoError::DecodeKey { call, key, got })
}

/// Describe a decoded `u64` in a decode-error diagnostic without ever
/// rendering a wrong-sign value: magnitudes above `i64::MAX` fall to
/// [`TermDescription::OtherShape`], the same convention `erly-etf` uses for
/// `BigInt` values it cannot fit in the integer descriptor.
pub(crate) fn describe_u64(n: u64) -> TermDescription {
    match i64::try_from(n) {
        Ok(v) => TermDescription::Integer(v),
        Err(_) => TermDescription::OtherShape,
    }
}

fn expect_system_info_nonneg_integer(
    t: &Term,
    key: &SystemInfoKey,
    call: &'static str,
) -> Result<u64, SystemInfoError> {
    etf_expect_nonneg_integer(t).map_err(|got| SystemInfoError::DecodeKey {
        call,
        key: ErrorKey::SystemInfo(key.clone()),
        got,
    })
}

pub(crate) fn expect_nonneg_integer(
    t: &Term,
    key: ErrorKey,
    call: &'static str,
) -> Result<u64, SystemInfoError> {
    etf_expect_nonneg_integer(t).map_err(|got| SystemInfoError::DecodeKey { call, key, got })
}

fn expect_integer(t: &Term, key: ErrorKey, call: &'static str) -> Result<i64, SystemInfoError> {
    match t {
        Term::SmallInteger(n) => Ok(*n as i64),
        Term::Integer(n) => Ok(*n as i64),
        // ETF integers wider than i32 arrive as BigInt. Accept anything
        // that fits i64; surface as DecodeKey if the value is too large.
        Term::BigInt(b) => bigint_to_i64(b).ok_or_else(|| SystemInfoError::DecodeKey {
            call,
            key: key.clone(),
            got: describe_term(t),
        }),
        other => Err(SystemInfoError::DecodeKey {
            call,
            key,
            got: describe_term(other),
        }),
    }
}

/// Convert a `BigInt` value to `i64` if it fits; otherwise `None`.
///
/// `BigInt::digits` is little-endian base-256. We accumulate up to 8
/// digits and then apply the sign. Values outside `i64` range return
/// `None`.
fn bigint_to_i64(b: &BigInt) -> Option<i64> {
    if b.digits.len() > 8 {
        return None;
    }
    let mut v: u64 = 0;
    for (i, d) in b.digits.iter().enumerate() {
        v |= (*d as u64) << (i * 8);
    }
    match b.sign {
        Sign::Positive => i64::try_from(v).ok(),
        Sign::Negative => {
            // -v fits in i64 iff v <= 2^63. Use i128 to avoid overflow
            // on the magnitude check.
            if (v as i128) <= -(i64::MIN as i128) {
                Some(-(v as i128) as i64)
            } else {
                None
            }
        }
    }
}

fn expect_list_ref<'a>(
    t: &'a Term,
    key: ErrorKey,
    call: &'static str,
) -> Result<&'a [Term], SystemInfoError> {
    etf_expect_list_ref(t).map_err(|got| SystemInfoError::DecodeKey { call, key, got })
}

fn expect_tuple_ref<'a>(
    t: &'a Term,
    arity: usize,
    key: ErrorKey,
    call: &'static str,
) -> Result<&'a [Term], SystemInfoError> {
    etf_expect_tuple_ref(t, arity).map_err(|got| SystemInfoError::DecodeKey { call, key, got })
}

/// Decode a string from a binary, charlist, or Nil term.
///
/// Delegates to `erly_etf::decode_string`, which is strict: invalid
/// codepoints and improper charlists surface as errors rather than
/// being silently skipped.
fn decode_string(t: &Term, key: ErrorKey, call: &'static str) -> Result<String, SystemInfoError> {
    etf_decode_string(t).map_err(|got| SystemInfoError::DecodeKey { call, key, got })
}

/// Look up a key in an Erlang map term. Returns `None` if the map doesn't
/// contain the key or if the term is not a map.
///
/// Precondition: callers project reply maps whose producers emit each
/// recognized key at most once, and ETF decoding rejects duplicate map
/// keys, so the first match is the only match. For a directly
/// constructed `Term::Map` carrying repeated keys, the first matching
/// entry wins.
fn map_get<'a>(term: &'a Term, key: &str) -> Option<&'a Term> {
    match term {
        Term::Map(pairs) => {
            for (k, v) in pairs {
                if let Term::Atom(a) = k
                    && a.as_str() == key
                {
                    return Some(v);
                }
            }
            None
        }
        _ => None,
    }
}
