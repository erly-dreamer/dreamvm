//! The `sctp_*` option family for `inet:setopts/2` and `inet:getopts/2`.
//!
//! Each option is an Erlang record (a tuple whose head is the record name)
//! mirroring an `IPPROTO_SCTP` structure. `inet_sctp.hrl` defines the record
//! shapes; `prim_inet:type_opt_1/1` defines the per-field defaults an
//! `undefined` field takes on the way to the kernel.
//!
//! ## What is hosted and what is not
//!
//! The scalar and fixed-layout record options round-trip exactly. The
//! *address-bearing* options -- `sctp_primary_addr`,
//! `sctp_set_peer_primary_addr`, `sctp_peer_addr_params`, `sctp_status`, and
//! `sctp_get_peer_addr_info` -- are **not** hosted: their kernel structures
//! embed a `sockaddr_storage` under a `packed, aligned(4)` attribute whose
//! field offsets DREAM does not reproduce, and a mis-encoded value would be
//! accepted by the kernel while meaning something else. They answer
//! `{error, einval}` so the gap is loud rather than a plausible wrong number.
//! The crate scope document records the boundary.

use crate::sctp_sys as sys;

/// Source-free SCTP socket option prepared under one lexical process borrow.
/// The kernel write receives no process term or owner coordinate.
pub(crate) enum SelectedOpenOption {
    Int(i32, i32),
    InitMsg(sys::InitMsg),
    Events(sys::EventSubscribe),
    RtoInfo(sys::RtoInfo),
    AssocParams(sys::AssocParams),
    Adaptation(sys::SetAdaptation),
    DefaultSend(sys::SndRcvInfo),
    DelayedAck(sys::AssocValue),
}

fn selected_projection<T>(
    value: Result<T, dreamvm_term::RegionSetTermProjectionRejection>,
) -> Result<T, dreamvm_bif_traits::ExceptionSpec> {
    value.map_err(|error| match error {
        dreamvm_term::RegionSetTermProjectionRejection::Allocation => {
            dreamvm_bif_traits::ExceptionSpec::SystemLimit
        }
        _ => dreamvm_bif_traits::ExceptionSpec::RustPanic,
    })
}

fn selected_record_field<T>(
    record: dreamvm_bif_traits::TermRef<'_>,
    index: usize,
    read: impl for<'field> FnOnce(
        dreamvm_bif_traits::TermRef<'field>,
    ) -> Result<T, dreamvm_bif_traits::ExceptionSpec>,
) -> Result<T, dreamvm_bif_traits::ExceptionSpec> {
    selected_projection(record.with_tuple_element(index, read))?
        .ok_or(dreamvm_bif_traits::ExceptionSpec::Badarg)?
}

fn selected_record(
    value: dreamvm_bif_traits::TermRef<'_>,
    tag: &str,
    arity: usize,
) -> Result<(), dreamvm_bif_traits::ExceptionSpec> {
    use dreamvm_bif_traits::ExceptionSpec;
    if selected_projection(value.tuple_arity())? != Some(arity) {
        return Err(ExceptionSpec::Badarg);
    }
    let name = selected_record_field(value, 0, |field| selected_projection(field.as_atom()))?;
    if name.as_ref().is_some_and(|name| name.as_str() == tag) {
        Ok(())
    } else {
        Err(ExceptionSpec::Badarg)
    }
}

fn selected_integer(
    value: dreamvm_bif_traits::TermRef<'_>,
    undefined: bool,
) -> Result<i64, dreamvm_bif_traits::ExceptionSpec> {
    if let Some(number) = value.as_small() {
        return Ok(number);
    }
    if undefined
        && selected_projection(value.as_atom())?
            .as_ref()
            .is_some_and(|name| name.as_str() == "undefined")
    {
        return Ok(0);
    }
    Err(dreamvm_bif_traits::ExceptionSpec::Badarg)
}

fn selected_unsigned(
    value: dreamvm_bif_traits::TermRef<'_>,
) -> Result<u64, dreamvm_bif_traits::ExceptionSpec> {
    u64::try_from(selected_integer(value, true)?)
        .map_err(|_| dreamvm_bif_traits::ExceptionSpec::Badarg)
}

fn selected_bool(
    value: dreamvm_bif_traits::TermRef<'_>,
) -> Result<bool, dreamvm_bif_traits::ExceptionSpec> {
    match selected_projection(value.as_atom())?
        .as_ref()
        .map(|name| name.as_str())
    {
        Some("true") => Ok(true),
        Some("false" | "undefined") => Ok(false),
        _ => Err(dreamvm_bif_traits::ExceptionSpec::Badarg),
    }
}

fn selected_u16_field(
    value: dreamvm_bif_traits::TermRef<'_>,
    index: usize,
) -> Result<u16, dreamvm_bif_traits::ExceptionSpec> {
    u16::try_from(selected_record_field(value, index, selected_unsigned)?)
        .map_err(|_| dreamvm_bif_traits::ExceptionSpec::Badarg)
}

fn selected_u32_field(
    value: dreamvm_bif_traits::TermRef<'_>,
    index: usize,
) -> Result<u32, dreamvm_bif_traits::ExceptionSpec> {
    u32::try_from(selected_record_field(value, index, selected_unsigned)?)
        .map_err(|_| dreamvm_bif_traits::ExceptionSpec::Badarg)
}

fn selected_assoc_field(
    value: dreamvm_bif_traits::TermRef<'_>,
    index: usize,
) -> Result<i32, dreamvm_bif_traits::ExceptionSpec> {
    i32::try_from(selected_record_field(value, index, |field| {
        selected_integer(field, true)
    })?)
    .map_err(|_| dreamvm_bif_traits::ExceptionSpec::Badarg)
}

fn selected_bool_field(
    value: dreamvm_bif_traits::TermRef<'_>,
    index: usize,
) -> Result<u8, dreamvm_bif_traits::ExceptionSpec> {
    Ok(u8::from(selected_record_field(
        value,
        index,
        selected_bool,
    )?))
}

pub(crate) fn selected_open_option(
    name: &str,
    value: dreamvm_bif_traits::TermRef<'_>,
) -> Result<SelectedOpenOption, dreamvm_bif_traits::ExceptionSpec> {
    use dreamvm_bif_traits::ExceptionSpec;
    let option = match name {
        "sctp_nodelay" | "sctp_disable_fragments" | "sctp_i_want_mapped_v4_addr" => {
            let code = match name {
                "sctp_nodelay" => sys::SCTP_NODELAY,
                "sctp_disable_fragments" => sys::SCTP_DISABLE_FRAGMENTS,
                _ => sys::SCTP_I_WANT_MAPPED_V4_ADDR,
            };
            SelectedOpenOption::Int(code, i32::from(selected_bool(value)?))
        }
        "sctp_autoclose" | "sctp_maxseg" => {
            let code = if name == "sctp_autoclose" {
                sys::SCTP_AUTOCLOSE
            } else {
                sys::SCTP_MAXSEG
            };
            SelectedOpenOption::Int(
                code,
                i32::try_from(selected_unsigned(value)?).map_err(|_| ExceptionSpec::Badarg)?,
            )
        }
        "sctp_initmsg" => {
            selected_record(value, "sctp_initmsg", 5)?;
            SelectedOpenOption::InitMsg(sys::InitMsg {
                num_ostreams: selected_u16_field(value, 1)?,
                max_instreams: selected_u16_field(value, 2)?,
                max_attempts: selected_u16_field(value, 3)?,
                max_init_timeo: selected_u16_field(value, 4)?,
            })
        }
        "sctp_events" => {
            selected_record(value, "sctp_event_subscribe", 10)?;
            SelectedOpenOption::Events(sys::EventSubscribe {
                data_io: selected_bool_field(value, 1)?,
                association: selected_bool_field(value, 2)?,
                address: selected_bool_field(value, 3)?,
                send_failure: selected_bool_field(value, 4)?,
                peer_error: selected_bool_field(value, 5)?,
                shutdown: selected_bool_field(value, 6)?,
                partial_delivery: selected_bool_field(value, 7)?,
                adaptation_layer: selected_bool_field(value, 8)?,
            })
        }
        "sctp_rtoinfo" => {
            selected_record(value, "sctp_rtoinfo", 5)?;
            SelectedOpenOption::RtoInfo(sys::RtoInfo {
                assoc_id: selected_assoc_field(value, 1)?,
                initial: selected_u32_field(value, 2)?,
                max: selected_u32_field(value, 3)?,
                min: selected_u32_field(value, 4)?,
            })
        }
        "sctp_associnfo" => {
            selected_record(value, "sctp_assocparams", 7)?;
            SelectedOpenOption::AssocParams(sys::AssocParams {
                assoc_id: selected_assoc_field(value, 1)?,
                asocmaxrxt: selected_u16_field(value, 2)?,
                number_peer_destinations: selected_u16_field(value, 3)?,
                peer_rwnd: selected_u32_field(value, 4)?,
                local_rwnd: selected_u32_field(value, 5)?,
                cookie_life: selected_u32_field(value, 6)?,
            })
        }
        "sctp_adaptation_layer" => {
            selected_record(value, "sctp_setadaptation", 2)?;
            SelectedOpenOption::Adaptation(sys::SetAdaptation {
                adaptation_ind: selected_u32_field(value, 1)?.to_be(),
            })
        }
        "sctp_default_send_param" => {
            SelectedOpenOption::DefaultSend(crate::sctp::selected_sndrcvinfo(value)?)
        }
        "sctp_delayed_ack_time" => {
            selected_record(value, "sctp_assoc_value", 3)?;
            SelectedOpenOption::DelayedAck(sys::AssocValue {
                assoc_id: selected_assoc_field(value, 1)?,
                assoc_value: selected_u32_field(value, 2)?,
            })
        }
        _ => return Err(ExceptionSpec::Badarg),
    };
    Ok(option)
}

pub(crate) fn apply_selected_open_option(
    socket: &socket2::Socket,
    option: &SelectedOpenOption,
) -> std::io::Result<()> {
    match option {
        SelectedOpenOption::Int(name, value) => sys::set_int(socket, *name, *value),
        SelectedOpenOption::InitMsg(value) => sys::set_opt(socket, sys::SCTP_INITMSG, value),
        SelectedOpenOption::Events(value) => sys::set_opt(socket, sys::SCTP_EVENTS, value),
        SelectedOpenOption::RtoInfo(value) => sys::set_opt(socket, sys::SCTP_RTOINFO, value),
        SelectedOpenOption::AssocParams(value) => sys::set_opt(socket, sys::SCTP_ASSOCINFO, value),
        SelectedOpenOption::Adaptation(value) => {
            sys::set_opt(socket, sys::SCTP_ADAPTATION_LAYER, value)
        }
        SelectedOpenOption::DefaultSend(value) => {
            sys::set_opt(socket, sys::SCTP_DEFAULT_SEND_PARAM, value)
        }
        SelectedOpenOption::DelayedAck(value) => {
            sys::set_opt(socket, sys::SCTP_DELAYED_ACK_TIME, value)
        }
    }
}

// ---------------------------------------------------------------------------
// setopts
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// getopts
// ---------------------------------------------------------------------------

/// Read one validated fixed-layout SCTP query from the canonical descriptor.
/// Kernel-unavailable values are omitted, as in sctp_get_opts.
pub(crate) fn read_selected_getopt(
    socket: &socket2::Socket,
    name: &str,
    assoc: i32,
) -> Result<Option<crate::inet_getopts::Value>, dreamvm_error::YieldingResumeFailure> {
    use crate::inet_getopts::Value;
    let named = |name: &str| {
        Value::Atom(
            erly_symbols::Atom::from_utf8(name.as_bytes()).expect("static SCTP record atom"),
        )
    };
    let pair = Some;
    Ok(match name {
        "sctp_nodelay" => selected_flag(socket, sys::SCTP_NODELAY, pair),
        "sctp_disable_fragments" => selected_flag(socket, sys::SCTP_DISABLE_FRAGMENTS, pair),
        "sctp_i_want_mapped_v4_addr" => {
            selected_flag(socket, sys::SCTP_I_WANT_MAPPED_V4_ADDR, pair)
        }
        "sctp_autoclose" => selected_uint(socket, sys::SCTP_AUTOCLOSE, pair),
        "sctp_maxseg" => selected_uint(socket, sys::SCTP_MAXSEG, pair),
        "sctp_initmsg" => {
            match sys::get_opt::<sys::InitMsg>(socket, sys::SCTP_INITMSG, &sys::InitMsg::default())
            {
                Ok(v) => pair(Value::tuple(vec![
                    named("sctp_initmsg"),
                    Value::from(v.num_ostreams as i64),
                    Value::from(v.max_instreams as i64),
                    Value::from(v.max_attempts as i64),
                    Value::from(v.max_init_timeo as i64),
                ])),
                Err(_) => None,
            }
        }
        "sctp_events" => match sys::get_opt::<sys::EventSubscribe>(
            socket,
            sys::SCTP_EVENTS,
            &sys::EventSubscribe::default(),
        ) {
            Ok(v) => pair(Value::tuple(vec![
                named("sctp_event_subscribe"),
                Value::boolean(v.data_io != 0),
                Value::boolean(v.association != 0),
                Value::boolean(v.address != 0),
                Value::boolean(v.send_failure != 0),
                Value::boolean(v.peer_error != 0),
                Value::boolean(v.shutdown != 0),
                Value::boolean(v.partial_delivery != 0),
                Value::boolean(v.adaptation_layer != 0),
                // OTP always reports `authentication_event` as false: the
                // Linux kernel does not implement it.
                Value::boolean(false),
            ])),
            Err(_) => None,
        },
        "sctp_rtoinfo" => {
            let request = sys::RtoInfo {
                assoc_id: assoc,
                ..Default::default()
            };
            match sys::get_opt::<sys::RtoInfo>(socket, sys::SCTP_RTOINFO, &request) {
                Ok(v) => pair(Value::tuple(vec![
                    named("sctp_rtoinfo"),
                    Value::from(i64::from(v.assoc_id as u32)),
                    Value::from(v.initial as i64),
                    Value::from(v.max as i64),
                    Value::from(v.min as i64),
                ])),
                Err(_) => None,
            }
        }
        "sctp_associnfo" => {
            let request = sys::AssocParams {
                assoc_id: assoc,
                ..Default::default()
            };
            match sys::get_opt::<sys::AssocParams>(socket, sys::SCTP_ASSOCINFO, &request) {
                Ok(v) => pair(Value::tuple(vec![
                    named("sctp_assocparams"),
                    Value::from(i64::from(v.assoc_id as u32)),
                    Value::from(v.asocmaxrxt as i64),
                    Value::from(v.number_peer_destinations as i64),
                    Value::from(v.peer_rwnd as i64),
                    Value::from(v.local_rwnd as i64),
                    Value::from(v.cookie_life as i64),
                ])),
                Err(_) => None,
            }
        }
        "sctp_adaptation_layer" => match sys::get_opt::<sys::SetAdaptation>(
            socket,
            sys::SCTP_ADAPTATION_LAYER,
            &sys::SetAdaptation::default(),
        ) {
            Ok(v) => pair(Value::tuple(vec![
                named("sctp_setadaptation"),
                Value::from(u32::from_be(v.adaptation_ind) as i64),
            ])),
            Err(_) => None,
        },
        "sctp_default_send_param" => {
            let request = sys::SndRcvInfo {
                assoc_id: assoc,
                ..Default::default()
            };
            match sys::get_opt::<sys::SndRcvInfo>(socket, sys::SCTP_DEFAULT_SEND_PARAM, &request) {
                Ok(v) => {
                    let mut flags = Vec::new();
                    flags
                        .try_reserve_exact(4)
                        .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
                    for (bit, name) in [
                        (sys::SCTP_UNORDERED, "unordered"),
                        (sys::SCTP_ADDR_OVER, "addr_over"),
                        (sys::SCTP_ABORT, "abort"),
                        (sys::SCTP_EOF, "eof"),
                    ] {
                        if v.flags & bit != 0 {
                            flags.push(named(name));
                        }
                    }
                    pair(Value::tuple(vec![
                        named("sctp_sndrcvinfo"),
                        Value::from(i64::from(v.stream)),
                        Value::from(i64::from(v.ssn)),
                        Value::List(flags),
                        Value::from(i64::from(u32::from_be(v.ppid))),
                        Value::from(i64::from(v.context)),
                        Value::from(i64::from(v.timetolive)),
                        Value::from(i64::from(v.tsn)),
                        Value::from(i64::from(v.cumtsn)),
                        Value::from(i64::from(v.assoc_id as u32)),
                    ]))
                }
                Err(_) => None,
            }
        }
        "sctp_delayed_ack_time" => {
            let request = sys::AssocValue {
                assoc_id: assoc,
                ..Default::default()
            };
            match sys::get_opt::<sys::AssocValue>(socket, sys::SCTP_DELAYED_ACK_TIME, &request) {
                Ok(v) => pair(Value::tuple(vec![
                    named("sctp_assoc_value"),
                    Value::from(i64::from(v.assoc_id as u32)),
                    Value::from(v.assoc_value as i64),
                ])),
                Err(_) => None,
            }
        }
        _ => None,
    })
}

fn selected_flag(
    socket: &socket2::Socket,
    name: i32,
    pair: impl FnOnce(crate::inet_getopts::Value) -> Option<crate::inet_getopts::Value>,
) -> Option<crate::inet_getopts::Value> {
    sys::get_opt::<i32>(socket, name, &0)
        .ok()
        .and_then(|value| pair(crate::inet_getopts::Value::boolean(value != 0)))
}
fn selected_uint(
    socket: &socket2::Socket,
    name: i32,
    pair: impl FnOnce(crate::inet_getopts::Value) -> Option<crate::inet_getopts::Value>,
) -> Option<crate::inet_getopts::Value> {
    sys::get_opt::<i32>(socket, name, &0)
        .ok()
        .and_then(|value| pair(crate::inet_getopts::Value::from(i64::from(value))))
}
