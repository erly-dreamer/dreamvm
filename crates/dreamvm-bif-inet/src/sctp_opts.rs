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

#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{ReprView, Term};

use crate::sctp_sys as sys;

/// Source-free SCTP socket option prepared under one lexical process borrow.
/// The kernel write receives no process term or owner coordinate.
#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_unsigned(
    value: dreamvm_bif_traits::TermRef<'_>,
) -> Result<u64, dreamvm_bif_traits::ExceptionSpec> {
    u64::try_from(selected_integer(value, true)?)
        .map_err(|_| dreamvm_bif_traits::ExceptionSpec::Badarg)
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_u16_field(
    value: dreamvm_bif_traits::TermRef<'_>,
    index: usize,
) -> Result<u16, dreamvm_bif_traits::ExceptionSpec> {
    u16::try_from(selected_record_field(value, index, selected_unsigned)?)
        .map_err(|_| dreamvm_bif_traits::ExceptionSpec::Badarg)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_u32_field(
    value: dreamvm_bif_traits::TermRef<'_>,
    index: usize,
) -> Result<u32, dreamvm_bif_traits::ExceptionSpec> {
    u32::try_from(selected_record_field(value, index, selected_unsigned)?)
        .map_err(|_| dreamvm_bif_traits::ExceptionSpec::Badarg)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_assoc_field(
    value: dreamvm_bif_traits::TermRef<'_>,
    index: usize,
) -> Result<i32, dreamvm_bif_traits::ExceptionSpec> {
    i32::try_from(selected_record_field(value, index, |field| {
        selected_integer(field, true)
    })?)
    .map_err(|_| dreamvm_bif_traits::ExceptionSpec::Badarg)
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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

/// The outcome of writing one `sctp_*` option.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) enum SetOutcome {
    /// Written to the kernel.
    Applied,
    /// A recognised name DREAM does not host (see the module note).
    Unsupported,
    /// The name is not an `sctp_*` option, or its value has the wrong shape.
    Invalid,
    /// The kernel rejected the value.
    Failed(std::io::Error),
}

/// The outcome of reading one `sctp_*` option.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) enum GetOutcome {
    /// The `{Name, Value}` pair to place in the reply.
    Value(Term),
    /// A recognised name DREAM does not host (see the module note).
    Unsupported,
    /// The name is not an `sctp_*` option, or its request shape is wrong.
    Invalid,
    /// The kernel rejected the read.
    Failed,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn atom(name: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).expect("static atom is valid UTF-8"))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn bool_atom(value: bool) -> Term {
    atom(if value { "true" } else { "false" })
}

/// The `sctp_*` names whose kernel structure embeds a packed `sockaddr_storage`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
const ADDRESS_BEARING: &[&str] = &[
    "sctp_primary_addr",
    "sctp_set_peer_primary_addr",
    "sctp_peer_addr_params",
    "sctp_status",
    "sctp_get_peer_addr_info",
];

/// Read an unsigned record field, treating `undefined` as the type's default.
///
/// OTP: `prim_inet:type_opt_1/1` pairs each field with `[Type, Default]`; a
/// record built with `#rec{}` leaves unset fields `undefined`, and the encoder
/// substitutes that default.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn field_u64(term: &Term) -> Option<u64> {
    match term.view() {
        ReprView::Int(n) if n >= 0 => Some(n as u64),
        ReprView::Atom(a) if a.atom().as_str() == "undefined" => Some(0),
        _ => None,
    }
}

/// Read a boolean record field, treating `undefined` as `false`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn field_bool(term: &Term) -> Option<bool> {
    match term.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "true" => Some(true),
            "false" | "undefined" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

/// Read an association id, treating `undefined` as the endpoint default (`0`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn field_assoc(term: &Term) -> Option<i32> {
    match term.view() {
        ReprView::Int(n) => i32::try_from(n).ok(),
        ReprView::Atom(a) if a.atom().as_str() == "undefined" => Some(0),
        _ => None,
    }
}

/// Destructure a record term of the given name and arity (name plus fields).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn record(term: &Term, name: &str, arity: usize) -> Option<Vec<Term>> {
    let ReprView::Tuple(elems) = term.view() else {
        return None;
    };
    if elems.len() != arity {
        return None;
    }
    match elems[0].view() {
        ReprView::Atom(a) if a.atom().as_str() == name => Some(elems.to_vec()),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// setopts
// ---------------------------------------------------------------------------

/// Apply one `{sctp_..., Value}` option to a live descriptor.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn apply_setopt(socket: &socket2::Socket, opt: &Term) -> SetOutcome {
    let ReprView::Tuple(elems) = opt.view() else {
        return SetOutcome::Invalid;
    };
    if elems.len() != 2 {
        return SetOutcome::Invalid;
    }
    let ReprView::Atom(key) = elems[0].view() else {
        return SetOutcome::Invalid;
    };
    let name = key.atom().as_str().to_string();
    let value = &elems[1];
    if ADDRESS_BEARING.contains(&name.as_str()) {
        return SetOutcome::Unsupported;
    }
    let result = match name.as_str() {
        "sctp_nodelay" => set_flag(socket, sys::SCTP_NODELAY, value),
        "sctp_disable_fragments" => set_flag(socket, sys::SCTP_DISABLE_FRAGMENTS, value),
        "sctp_i_want_mapped_v4_addr" => set_flag(socket, sys::SCTP_I_WANT_MAPPED_V4_ADDR, value),
        "sctp_autoclose" => set_uint(socket, sys::SCTP_AUTOCLOSE, value),
        "sctp_maxseg" => set_uint(socket, sys::SCTP_MAXSEG, value),
        "sctp_initmsg" => match initmsg_from_term(value) {
            Some(v) => Ok(sys::set_opt(socket, sys::SCTP_INITMSG, &v)),
            None => return SetOutcome::Invalid,
        },
        "sctp_events" => match events_from_term(value) {
            Some(v) => Ok(sys::set_opt(socket, sys::SCTP_EVENTS, &v)),
            None => return SetOutcome::Invalid,
        },
        "sctp_rtoinfo" => match rtoinfo_from_term(value) {
            Some(v) => Ok(sys::set_opt(socket, sys::SCTP_RTOINFO, &v)),
            None => return SetOutcome::Invalid,
        },
        "sctp_associnfo" => match assocparams_from_term(value) {
            Some(v) => Ok(sys::set_opt(socket, sys::SCTP_ASSOCINFO, &v)),
            None => return SetOutcome::Invalid,
        },
        "sctp_adaptation_layer" => match adaptation_from_term(value) {
            Some(v) => Ok(sys::set_opt(socket, sys::SCTP_ADAPTATION_LAYER, &v)),
            None => return SetOutcome::Invalid,
        },
        "sctp_default_send_param" => match crate::sctp::sndrcvinfo_from_term(value) {
            Some(v) => Ok(sys::set_opt(socket, sys::SCTP_DEFAULT_SEND_PARAM, &v)),
            None => return SetOutcome::Invalid,
        },
        "sctp_delayed_ack_time" => match assoc_value_from_term(value) {
            Some(v) => Ok(sys::set_opt(socket, sys::SCTP_DELAYED_ACK_TIME, &v)),
            None => return SetOutcome::Invalid,
        },
        _ => return SetOutcome::Invalid,
    };
    match result {
        Ok(Ok(())) => SetOutcome::Applied,
        Ok(Err(error)) => SetOutcome::Failed(error),
        Err(outcome) => outcome,
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
type SetResult = Result<std::io::Result<()>, SetOutcome>;

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn set_flag(socket: &socket2::Socket, name: i32, value: &Term) -> SetResult {
    match field_bool(value) {
        Some(flag) => Ok(sys::set_int(socket, name, i32::from(flag))),
        None => Err(SetOutcome::Invalid),
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn set_uint(socket: &socket2::Socket, name: i32, value: &Term) -> SetResult {
    match field_u64(value).and_then(|v| i32::try_from(v).ok()) {
        Some(v) => Ok(sys::set_int(socket, name, v)),
        None => Err(SetOutcome::Invalid),
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn initmsg_from_term(term: &Term) -> Option<sys::InitMsg> {
    let f = record(term, "sctp_initmsg", 5)?;
    Some(sys::InitMsg {
        num_ostreams: u16::try_from(field_u64(&f[1])?).ok()?,
        max_instreams: u16::try_from(field_u64(&f[2])?).ok()?,
        max_attempts: u16::try_from(field_u64(&f[3])?).ok()?,
        max_init_timeo: u16::try_from(field_u64(&f[4])?).ok()?,
    })
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn events_from_term(term: &Term) -> Option<sys::EventSubscribe> {
    let f = record(term, "sctp_event_subscribe", 10)?;
    // The tenth field is `authentication_event`, which the Linux kernel does
    // not implement and OTP's encoder always writes as a skipped byte.
    Some(sys::EventSubscribe {
        data_io: u8::from(field_bool(&f[1])?),
        association: u8::from(field_bool(&f[2])?),
        address: u8::from(field_bool(&f[3])?),
        send_failure: u8::from(field_bool(&f[4])?),
        peer_error: u8::from(field_bool(&f[5])?),
        shutdown: u8::from(field_bool(&f[6])?),
        partial_delivery: u8::from(field_bool(&f[7])?),
        adaptation_layer: u8::from(field_bool(&f[8])?),
    })
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn rtoinfo_from_term(term: &Term) -> Option<sys::RtoInfo> {
    let f = record(term, "sctp_rtoinfo", 5)?;
    Some(sys::RtoInfo {
        assoc_id: field_assoc(&f[1])?,
        initial: u32::try_from(field_u64(&f[2])?).ok()?,
        max: u32::try_from(field_u64(&f[3])?).ok()?,
        min: u32::try_from(field_u64(&f[4])?).ok()?,
    })
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn assocparams_from_term(term: &Term) -> Option<sys::AssocParams> {
    let f = record(term, "sctp_assocparams", 7)?;
    Some(sys::AssocParams {
        assoc_id: field_assoc(&f[1])?,
        asocmaxrxt: u16::try_from(field_u64(&f[2])?).ok()?,
        number_peer_destinations: u16::try_from(field_u64(&f[3])?).ok()?,
        peer_rwnd: u32::try_from(field_u64(&f[4])?).ok()?,
        local_rwnd: u32::try_from(field_u64(&f[5])?).ok()?,
        cookie_life: u32::try_from(field_u64(&f[6])?).ok()?,
    })
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn adaptation_from_term(term: &Term) -> Option<sys::SetAdaptation> {
    let f = record(term, "sctp_setadaptation", 2)?;
    Some(sys::SetAdaptation {
        // The driver writes `sock_htonl(adaptation_ind)`.
        adaptation_ind: u32::try_from(field_u64(&f[1])?).ok()?.to_be(),
    })
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn assoc_value_from_term(term: &Term) -> Option<sys::AssocValue> {
    let f = record(term, "sctp_assoc_value", 3)?;
    Some(sys::AssocValue {
        assoc_id: field_assoc(&f[1])?,
        assoc_value: u32::try_from(field_u64(&f[2])?).ok()?,
    })
}

// ---------------------------------------------------------------------------
// getopts
// ---------------------------------------------------------------------------

/// Read one `sctp_*` option.
///
/// `entry` is either the bare option name or the `{Name, Request}` pair the
/// association-scoped options need, where `Request` is a record whose
/// `assoc_id` selects the association.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn read_getopt(socket: &socket2::Socket, entry: &Term) -> GetOutcome {
    let (name, request) = match entry.view() {
        ReprView::Atom(a) => (a.atom().as_str().to_string(), None),
        ReprView::Tuple(elems) if elems.len() == 2 => match elems[0].view() {
            ReprView::Atom(a) => (a.atom().as_str().to_string(), Some(elems[1].clone())),
            _ => return GetOutcome::Invalid,
        },
        _ => return GetOutcome::Invalid,
    };
    if !name.starts_with("sctp_") {
        return GetOutcome::Invalid;
    }
    if ADDRESS_BEARING.contains(&name.as_str()) {
        return GetOutcome::Unsupported;
    }
    let assoc = request
        .as_ref()
        .and_then(|r| match r.view() {
            ReprView::Tuple(elems) if elems.len() >= 2 => field_assoc(&elems[1]),
            _ => None,
        })
        .unwrap_or(0);

    let pair = |value: Term| GetOutcome::Value(Term::tuple(vec![atom(&name), value]));
    match name.as_str() {
        "sctp_nodelay" => flag_pair(socket, sys::SCTP_NODELAY, pair),
        "sctp_disable_fragments" => flag_pair(socket, sys::SCTP_DISABLE_FRAGMENTS, pair),
        "sctp_i_want_mapped_v4_addr" => flag_pair(socket, sys::SCTP_I_WANT_MAPPED_V4_ADDR, pair),
        "sctp_autoclose" => uint_pair(socket, sys::SCTP_AUTOCLOSE, pair),
        "sctp_maxseg" => uint_pair(socket, sys::SCTP_MAXSEG, pair),
        "sctp_initmsg" => {
            match sys::get_opt::<sys::InitMsg>(socket, sys::SCTP_INITMSG, &sys::InitMsg::default())
            {
                Ok(v) => pair(Term::tuple(vec![
                    atom("sctp_initmsg"),
                    Term::int(v.num_ostreams as i64),
                    Term::int(v.max_instreams as i64),
                    Term::int(v.max_attempts as i64),
                    Term::int(v.max_init_timeo as i64),
                ])),
                Err(_) => GetOutcome::Failed,
            }
        }
        "sctp_events" => match sys::get_opt::<sys::EventSubscribe>(
            socket,
            sys::SCTP_EVENTS,
            &sys::EventSubscribe::default(),
        ) {
            Ok(v) => pair(Term::tuple(vec![
                atom("sctp_event_subscribe"),
                bool_atom(v.data_io != 0),
                bool_atom(v.association != 0),
                bool_atom(v.address != 0),
                bool_atom(v.send_failure != 0),
                bool_atom(v.peer_error != 0),
                bool_atom(v.shutdown != 0),
                bool_atom(v.partial_delivery != 0),
                bool_atom(v.adaptation_layer != 0),
                // OTP always reports `authentication_event` as false: the
                // Linux kernel does not implement it.
                bool_atom(false),
            ])),
            Err(_) => GetOutcome::Failed,
        },
        "sctp_rtoinfo" => {
            let request = sys::RtoInfo {
                assoc_id: assoc,
                ..Default::default()
            };
            match sys::get_opt::<sys::RtoInfo>(socket, sys::SCTP_RTOINFO, &request) {
                Ok(v) => pair(Term::tuple(vec![
                    atom("sctp_rtoinfo"),
                    Term::int(v.assoc_id as i64),
                    Term::int(v.initial as i64),
                    Term::int(v.max as i64),
                    Term::int(v.min as i64),
                ])),
                Err(_) => GetOutcome::Failed,
            }
        }
        "sctp_associnfo" => {
            let request = sys::AssocParams {
                assoc_id: assoc,
                ..Default::default()
            };
            match sys::get_opt::<sys::AssocParams>(socket, sys::SCTP_ASSOCINFO, &request) {
                Ok(v) => pair(Term::tuple(vec![
                    atom("sctp_assocparams"),
                    Term::int(v.assoc_id as i64),
                    Term::int(v.asocmaxrxt as i64),
                    Term::int(v.number_peer_destinations as i64),
                    Term::int(v.peer_rwnd as i64),
                    Term::int(v.local_rwnd as i64),
                    Term::int(v.cookie_life as i64),
                ])),
                Err(_) => GetOutcome::Failed,
            }
        }
        "sctp_adaptation_layer" => match sys::get_opt::<sys::SetAdaptation>(
            socket,
            sys::SCTP_ADAPTATION_LAYER,
            &sys::SetAdaptation::default(),
        ) {
            Ok(v) => pair(Term::tuple(vec![
                atom("sctp_setadaptation"),
                Term::int(u32::from_be(v.adaptation_ind) as i64),
            ])),
            Err(_) => GetOutcome::Failed,
        },
        "sctp_default_send_param" => {
            let request = sys::SndRcvInfo {
                assoc_id: assoc,
                ..Default::default()
            };
            match sys::get_opt::<sys::SndRcvInfo>(socket, sys::SCTP_DEFAULT_SEND_PARAM, &request) {
                Ok(v) => {
                    let model = crate::sctp::sndrcvinfo_model(&v);
                    let mut atom_fn = atom;
                    pair(dreamvm_resources::socket_delivery::sctp_sndrcvinfo_term(
                        &model,
                        &mut atom_fn,
                    ))
                }
                Err(_) => GetOutcome::Failed,
            }
        }
        "sctp_delayed_ack_time" => {
            let request = sys::AssocValue {
                assoc_id: assoc,
                ..Default::default()
            };
            match sys::get_opt::<sys::AssocValue>(socket, sys::SCTP_DELAYED_ACK_TIME, &request) {
                Ok(v) => pair(Term::tuple(vec![
                    atom("sctp_assoc_value"),
                    Term::int(v.assoc_id as i64),
                    Term::int(v.assoc_value as i64),
                ])),
                Err(_) => GetOutcome::Failed,
            }
        }
        _ => GetOutcome::Invalid,
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn flag_pair(
    socket: &socket2::Socket,
    name: i32,
    pair: impl FnOnce(Term) -> GetOutcome,
) -> GetOutcome {
    match sys::get_int(socket, name) {
        Ok(v) => pair(bool_atom(v != 0)),
        Err(_) => GetOutcome::Failed,
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn uint_pair(
    socket: &socket2::Socket,
    name: i32,
    pair: impl FnOnce(Term) -> GetOutcome,
) -> GetOutcome {
    match sys::get_int(socket, name) {
        Ok(v) => pair(Term::int(v as i64)),
        Err(_) => GetOutcome::Failed,
    }
}
