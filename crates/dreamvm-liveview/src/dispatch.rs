//! Scoped linked callbacks and bounded prepared Phoenix descriptors over `CoreBifEnv`.

use crate::render::{DynamicValue as D, Prepared};
use crate::view::Navigation;
use crate::{
    Assigns, ContentContext, Dynamic, EventOutcome, Field, HostError, HostProtocol, InternalRoute,
    LiveEvent, LiveView, Payload, ProjectionBudget, RowKey, Value, ViewAction, ViewCtx, ViewError,
    ViewReady,
};
use dreamvm_native::__private::core_bif::{
    BifErr, BifRet, BifVal, CoreBifEnv, CoreBifFn, CoreBifRegistration,
};
use dreamvm_native::__private::core_word::erly_bridge::local_raw_word_to_erly_pid;
use dreamvm_native::__private::core_word::{ATOM_FALSE, ATOM_TRUE, RawWord};
use dreamvm_native::codec::{BifCtxSink, EncodeError, TermSink};
use dreamvm_native::prelude::{Pid, atom};

type Fields = Vec<(&'static str, Value)>;
type Pushes = Vec<(String, Vec<(String, Value)>)>;
type Reply = Option<Vec<(String, Value)>>;

enum Action {
    Ready {
        reply: Reply,
        fields: Fields,
        pushes: Pushes,
        navigation: Option<Navigation>,
    },
    Host {
        service: &'static str,
        timeout: i64,
        request: Value,
        continuation: Value,
    },
}

type Callback = for<'ctx, 'call, 'vm> fn(
    &CoreBifEnv<'ctx, 'call, 'vm>,
    &[BifVal<'call>],
    &ViewCtx<'_>,
) -> Result<Action, ViewError>;

/// Immutable dispatch metadata. It retains compiled functions, never socket state.
#[derive(Clone, Copy)]
pub struct Registration {
    name: &'static str,
    template: fn() -> (&'static [&'static str], u64, bool, ContentContext),
    mount: Callback,
    event: Callback,
    info: Callback,
    params: Callback,
    resume: Callback,
    render: fn(Payload<'_>, bool, &ProjectionBudget) -> Result<Vec<Dynamic>, ViewError>,
}

inventory::collect!(Registration);

static HAS_DEV_LIVEVIEWS: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);
static DEV_LIVEVIEWS: std::sync::LazyLock<
    std::sync::RwLock<std::collections::HashMap<&'static str, &'static Registration>>,
> = std::sync::LazyLock::new(|| std::sync::RwLock::new(std::collections::HashMap::new()));

/// Atomically installs or updates a hot-reloaded `LiveView` registration (`ADR 0066`).
#[doc(hidden)]
pub fn upsert_dev_liveview(registration: &'static Registration) {
    DEV_LIVEVIEWS
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .insert(registration.name, registration);
    HAS_DEV_LIVEVIEWS.store(true, core::sync::atomic::Ordering::Release);
}

impl Registration {
    /// Returns `(view_name, static_template_fingerprint)`.
    #[must_use]
    pub fn fingerprint(&self) -> (&'static str, u64) {
        let (_, fp, _, _) = (self.template)();
        (self.name, fp)
    }
    /// Erase a typed view's immutable callbacks without retaining an instance.
    pub const fn of<V: LiveView>() -> Self {
        Self {
            name: V::NAME,
            template: || {
                let t = V::template();
                (t.statics, t.fingerprint, t.root, t.context)
            },
            mount: |env, args, ctx| {
                let params = make_payload(env, args, 1)?;
                let session = make_payload(env, args, 2)?;
                let connect = make_payload(env, args, 3)?;
                finish::<V>(V::mount(params, session, connect, ctx)?, false)
            },
            event: |env, args, ctx| {
                let name = text(env, args, 1, ctx.budget())?;
                let payload = make_payload(env, args, 2)?;
                let source = make_payload(env, args, 3)?;
                let event = V::Event::decode(&name, payload, ctx.budget())?;
                let assigns = V::Assigns::decode(source, ctx.budget())?;
                finish::<V>(V::handle_event(event, assigns, ctx)?, true)
            },
            info: |env, args, ctx| {
                let msg_payload = make_payload(env, args, 1)?;
                let info = match msg_payload.assign::<V::Info>("__dreamvm_value__", ctx.budget()) {
                    Ok(info) => info,
                    Err(ViewError::UnknownEvent) => {
                        return Ok(Action::Ready {
                            reply: None,
                            fields: Vec::new(),
                            pushes: Vec::new(),
                            navigation: None,
                        });
                    }
                    Err(e) => return Err(e),
                };
                let assigns = V::Assigns::decode(make_payload(env, args, 2)?, ctx.budget())?;
                finish::<V>(V::handle_info(info, assigns, ctx)?, false)
            },
            params: |env, args, ctx| {
                let route = InternalRoute::parse(text(env, args, 2, ctx.budget())?)?;
                let assigns = V::Assigns::decode(make_payload(env, args, 3)?, ctx.budget())?;
                let params = make_payload(env, args, 1)?;
                finish::<V>(V::handle_params(params, route, assigns, ctx)?, false)
            },
            resume: |env, args, ctx| {
                let cont = make_payload(env, args, 1)?
                    .assign::<<V::Host as HostProtocol>::Continuation>(
                        "__dreamvm_value__",
                        ctx.budget(),
                    )?;
                let original = if nil(env, args, 3)? {
                    None
                } else {
                    Some(V::Assigns::decode(
                        make_payload(env, args, 3)?,
                        ctx.budget(),
                    )?)
                };
                let result_payload = make_payload(env, args, 2)?;
                let error = result_payload
                    .assign::<Option<HostError>>("__dreamvm_error__", ctx.budget())?;
                let reply = match error {
                    Some(e) => Err(e),
                    None => result_payload
                        .assign::<<V::Host as HostProtocol>::Reply>(
                            "__dreamvm_value__",
                            ctx.budget(),
                        )
                        .map_err(|_| HostError::InvalidReply),
                };
                ready(
                    V::resume_host(cont, reply, original, ctx)?,
                    boolean(args, 5)?,
                )
            },
            render: |source, track, b| {
                let template = V::template();
                if template.context != ContentContext::Html {
                    return Err(ViewError::InvalidContext);
                }
                b.nodes(template.slots.len())?;
                let mut dynamics = Vec::new();
                dynamics
                    .try_reserve(template.slots.len())
                    .map_err(|_| ViewError::AllocationRefused)?;
                for slot in template.slots {
                    dynamics.push(if track && !source.changed(slot.field, b)? {
                        Dynamic::unchanged()
                    } else {
                        (slot.project)(source, b)?
                    });
                }
                Ok(dynamics)
            },
        }
    }
}

fn finish<V: LiveView>(action: ViewAction<V>, event: bool) -> Result<Action, ViewError> {
    match action {
        ViewAction::Ready(result) => ready(result, event),
        ViewAction::Host {
            request,
            continuation,
        } => {
            let services = V::Host::SERVICES;
            if services.len() > 8 {
                return Err(ViewError::HostUnavailable);
            }
            let selected = services
                .get(V::Host::service_index(&request))
                .ok_or(ViewError::HostUnavailable)?;
            for service in services {
                if service.name.is_empty()
                    || service.name.chars().count() > 255
                    || service.timeout.is_zero()
                    || service.timeout.subsec_nanos() % 1_000_000 != 0
                    // OTP receive-after accepts at most 2^32-1 milliseconds.
                    || u32::try_from(service.timeout.as_millis()).is_err()
                {
                    return Err(ViewError::HostUnavailable);
                }
            }
            let service = selected.name;
            let timeout = i64::try_from(selected.timeout.as_millis())
                .map_err(|_| ViewError::HostUnavailable)?;
            let b = ProjectionBudget::default();
            b.nodes(6)?;
            b.bytes(service.len())?;
            Ok(Action::Host {
                service,
                timeout,
                request: request.write(&b)?,
                continuation: continuation.write(&b)?,
            })
        }
    }
}

fn ready<A: Assigns>(result: ViewReady<A>, event: bool) -> Result<Action, ViewError> {
    let b = ProjectionBudget::default();
    b.nodes(6)?;
    let fields = result.assigns.fields(&b)?;
    let reply = match result.event_reply {
        EventOutcome::NoReply => None,
        EventOutcome::Reply(pairs) if event => {
            admit_pairs(&pairs, &b)?;
            Some(pairs)
        }
        _ => return Err(ViewError::InvalidField),
    };
    for (name, payload) in &result.effects.pushes {
        b.nodes(2)?;
        admit_text(name, &b)?;
        admit_pairs(payload, &b)?;
    }
    if let Some(ref navigation) = result.effects.navigation {
        let route = match navigation {
            Navigation::Patch(route, _) | Navigation::Navigate(route, _) => route,
        };
        admit_text(route.as_str(), &b)?;
        b.nodes(3)?;
    }
    Ok(Action::Ready {
        reply,
        fields,
        pushes: result.effects.pushes,
        navigation: result.effects.navigation,
    })
}

pub(crate) fn admit_text(text: &str, b: &ProjectionBudget) -> Result<(), ViewError> {
    if text.len() > b.limits.binary_bytes {
        return Err(ViewError::LimitExceeded);
    }
    b.bytes(text.len())
}

fn admit_pairs(pairs: &[(String, Value)], b: &ProjectionBudget) -> Result<(), ViewError> {
    b.nested(|| {
        for (key, v) in pairs {
            b.nodes(3)?;
            admit_text(key, b)?;
            admit_value(v, b)?;
        }
        Ok(())
    })
}

pub(crate) fn admit_value(v: &Value, b: &ProjectionBudget) -> Result<(), ViewError> {
    match v {
        Value::Integer(_) | Value::Bool(_) | Value::Nil => b.nodes(1),
        Value::Text(text) => {
            b.nodes(1)?;
            admit_text(text, b)
        }
        Value::Atom(name) => {
            b.nodes(1)?;
            b.bytes(name.len())
        }
        Value::Record(fields) => b.nested(|| {
            for (key, v) in fields {
                b.nodes(1)?;
                b.bytes(key.len())?;
                admit_value(v, b)?;
            }
            Ok(())
        }),
        Value::Tuple(values) => b.nested(|| {
            for v in values {
                admit_value(v, b)?;
            }
            Ok(())
        }),
        Value::List(values) => b.nested(|| {
            if values.len() > b.row_limit() {
                return Err(ViewError::LimitExceeded);
            }
            for v in values {
                b.nodes(1)?;
                admit_value(v, b)?;
            }
            Ok(())
        }),
    }
}

#[inline(always)]
fn make_payload<'a>(
    env: &'a CoreBifEnv<'_, '_, '_>,
    args: &[BifVal<'_>],
    index: usize,
) -> Result<Payload<'a>, ViewError> {
    let raw = args.get(index).ok_or(ViewError::ProjectionRefused)?.raw();
    Ok(Payload::from_env(env, raw))
}

fn text(
    env: &CoreBifEnv<'_, '_, '_>,
    args: &[BifVal<'_>],
    index: usize,
    b: &ProjectionBudget,
) -> Result<String, ViewError> {
    b.nodes(1)?;
    let raw = args.get(index).ok_or(ViewError::ProjectionRefused)?.raw();
    let v = Payload::from_env(env, raw).value_ref();
    v.with_binary_bytes_bounded(b.limits.binary_bytes.min(b.remaining_bytes()), |bytes| {
        b.bytes(bytes.len())?;
        std::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|_| ViewError::InvalidField)
    })?
    .ok_or(ViewError::InvalidField)?
}

fn nil(env: &CoreBifEnv<'_, '_, '_>, args: &[BifVal<'_>], index: usize) -> Result<bool, ViewError> {
    let raw = args.get(index).ok_or(ViewError::ProjectionRefused)?.raw();
    Payload::from_env(env, raw)
        .value_ref()
        .as_atom()
        .map(|v| v.is_some_and(|a| a.as_str() == "nil"))
}

fn boolean(args: &[BifVal<'_>], index: usize) -> Result<bool, ViewError> {
    let raw = args.get(index).ok_or(ViewError::ProjectionRefused)?.raw();
    match raw.as_atom() {
        Some(ATOM_TRUE) => Ok(true),
        Some(ATOM_FALSE) => Ok(false),
        _ => Err(ViewError::InvalidField),
    }
}

fn find(
    env: &CoreBifEnv<'_, '_, '_>,
    args: &[BifVal<'_>],
    b: &ProjectionBudget,
) -> Result<&'static Registration, ViewError> {
    let key = text(env, args, 0, b)?;
    if HAS_DEV_LIVEVIEWS.load(core::sync::atomic::Ordering::Acquire)
        && let Some(&dev_entry) = DEV_LIVEVIEWS
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(key.as_str())
    {
        return Ok(dev_entry);
    }
    let mut entries = inventory::iter::<Registration>
        .into_iter()
        .filter(|entry| entry.name == key);
    let entry = entries.next().ok_or(ViewError::UnknownView)?;
    if entries.next().is_some() {
        return Err(ViewError::UnknownView);
    }
    Ok(entry)
}

fn caller_pid(raw_pid: RawWord) -> Pid {
    local_raw_word_to_erly_pid(raw_pid, &atom("nonode@nohost"), 0)
        .unwrap_or_else(|_| Pid::new(atom("nonode@nohost"), 0, 0, 0))
}

fn encode_list<S: TermSink>(sink: &mut S, values: &[RawWord]) -> Result<RawWord, EncodeError> {
    let mut tail = RawWord::nil();
    for &head in values.iter().rev() {
        tail = sink.write_cons(head, tail)?;
    }
    Ok(tail)
}

fn encode_value<S: TermSink>(sink: &mut S, v: Value) -> Result<RawWord, EncodeError> {
    match v {
        Value::Integer(n) => sink.write_i64(n),
        Value::Text(s) => sink.write_binary(s.as_bytes()),
        Value::Bool(b) => Ok(RawWord::atom(if b { ATOM_TRUE } else { ATOM_FALSE })),
        Value::Atom(name) => sink.intern_atom_str(name),
        Value::Nil => sink.intern_atom_str("nil"),
        Value::Record(fields) => encode_fields(sink, fields),
        Value::Tuple(values) => {
            let mut words = Vec::with_capacity(values.len());
            for val in values {
                words.push(encode_value(sink, val)?);
            }
            sink.write_tuple(&words)
        }
        Value::List(values) => {
            let mut words = Vec::with_capacity(values.len());
            for val in values {
                words.push(encode_value(sink, val)?);
            }
            encode_list(sink, &words)
        }
    }
}

fn encode_fields<S: TermSink>(sink: &mut S, fields: Fields) -> Result<RawWord, EncodeError> {
    let mut pairs = Vec::with_capacity(fields.len());
    for (key, v) in fields {
        let kw = sink.intern_atom_str(key)?;
        let vw = encode_value(sink, v)?;
        pairs.push((kw, vw));
    }
    sink.write_map_pairs(&pairs)
}

fn encode_pairs<S: TermSink>(
    sink: &mut S,
    pairs: Vec<(String, Value)>,
) -> Result<RawWord, EncodeError> {
    let mut values = Vec::with_capacity(pairs.len());
    for (key, v) in pairs {
        let kw = sink.write_binary(key.as_bytes())?;
        let vw = encode_value(sink, v)?;
        values.push(sink.write_tuple(&[kw, vw])?);
    }
    encode_list(sink, &values)
}

fn encode_action<S: TermSink>(sink: &mut S, action: Action) -> Result<RawWord, EncodeError> {
    match action {
        Action::Host {
            service,
            timeout,
            request,
            continuation,
        } => {
            let tag = sink.intern_atom_str("host")?;
            let service = sink.intern_atom_str(service)?;
            let timeout = sink.write_i64(timeout)?;
            let request = encode_value(sink, request)?;
            let cont = encode_value(sink, continuation)?;
            sink.write_tuple(&[tag, service, timeout, request, cont])
        }
        Action::Ready {
            reply,
            fields,
            pushes,
            navigation,
        } => {
            let tag = sink.intern_atom_str("ready")?;
            let reply = match reply {
                Some(v) => encode_pairs(sink, v)?,
                None => sink.intern_atom_str("nil")?,
            };
            let fields = encode_fields(sink, fields)?;
            let mut events = Vec::with_capacity(pushes.len());
            for (name, payload) in pushes {
                let nw = sink.write_binary(name.as_bytes())?;
                let pw = encode_pairs(sink, payload)?;
                events.push(sink.write_tuple(&[nw, pw])?);
            }
            let pushes = encode_list(sink, &events)?;
            let navigation = match navigation {
                None => sink.intern_atom_str("nil")?,
                Some(navigation) => {
                    let (kind, to, replace) = match navigation {
                        Navigation::Patch(to, replace) => ("patch", to, replace),
                        Navigation::Navigate(to, replace) => ("navigate", to, replace),
                    };
                    let kind = sink.intern_atom_str(kind)?;
                    let to = sink.write_binary(to.as_str().as_bytes())?;
                    let replace = RawWord::atom(if replace { ATOM_TRUE } else { ATOM_FALSE });
                    sink.write_tuple(&[kind, to, replace])?
                }
            };
            sink.write_tuple(&[tag, reply, fields, pushes, navigation])
        }
    }
}

fn encode_statics<S: TermSink>(sink: &mut S, segments: &[&str]) -> Result<RawWord, EncodeError> {
    let mut values = Vec::with_capacity(segments.len());
    for seg in segments {
        values.push(sink.write_binary(seg.as_bytes())?);
    }
    encode_list(sink, &values)
}

fn encode_dynamics<S: TermSink>(
    sink: &mut S,
    values: Vec<Dynamic>,
) -> Result<RawWord, EncodeError> {
    let mut words = Vec::with_capacity(values.len());
    for v in values {
        words.push(encode_dynamic(sink, v)?);
    }
    encode_list(sink, &words)
}

fn encode_prepared<S: TermSink>(sink: &mut S, p: Prepared) -> Result<RawWord, EncodeError> {
    let tag = sink.intern_atom_str("rendered")?;
    let statics = encode_statics(sink, p.statics)?;
    let fingerprint = sink.write_i64(p.fingerprint as i64)?;
    let root = RawWord::atom(if p.root { ATOM_TRUE } else { ATOM_FALSE });
    let dynamics = encode_dynamics(sink, p.dynamics)?;
    sink.write_tuple(&[tag, statics, fingerprint, root, dynamics])
}

fn encode_dynamic<S: TermSink>(sink: &mut S, v: Dynamic) -> Result<RawWord, EncodeError> {
    match v.0 {
        D::Unchanged => sink.intern_atom_str("nil"),
        D::Empty => sink.write_binary(&[]),
        D::Text(s) => sink.write_binary(s.as_bytes()),
        D::Rendered(p) => encode_prepared(sink, p),
        D::Rows(rows) => {
            let tag = sink.intern_atom_str("rows")?;
            let statics = encode_statics(sink, rows.statics)?;
            let fingerprint = sink.write_i64(rows.fingerprint as i64)?;
            let mut entries = Vec::with_capacity(rows.entries.len());
            for (key, snapshot, dyns) in rows.entries {
                let key = match key {
                    RowKey::Integer(v) => sink.write_i64(v)?,
                    RowKey::Text(v) => sink.write_binary(v.as_bytes())?,
                };
                let snapshot = encode_value(sink, snapshot)?;
                let dyns = encode_dynamics(sink, dyns)?;
                entries.push(sink.write_tuple(&[key, snapshot, dyns])?);
            }
            let entries = encode_list(sink, &entries)?;
            sink.write_tuple(&[tag, statics, fingerprint, entries])
        }
    }
}

fn invoke<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
    which: fn(&Registration) -> Callback,
    connected: bool,
) -> BifRet<'call> {
    let budget = ProjectionBudget::default();
    let Ok(view) = find(env, args, &budget) else {
        return BifRet::err(BifErr::BadArg);
    };
    let pid = caller_pid(env.self_pid);
    let ctx = ViewCtx {
        pid: &pid,
        connected,
        budget: &budget,
    };
    let Ok(result) = which(view)(env, args, &ctx) else {
        return BifRet::err(BifErr::BadArg);
    };
    let mut sink = BifCtxSink::new(env.ctx, env.atoms);
    match encode_action(&mut sink, result) {
        Ok(raw) => BifRet::ok(BifVal::from_raw_unchecked_call(raw)),
        Err(_) => BifRet::err(BifErr::SystemLimit),
    }
}

// ============================================================================
// Direct `CoreBifRegistration` Entry Points (`8 B` `BifRet<'call>` in `%rax`)
// ============================================================================

/// `dreamvm_liveview:template/1`, called by the shipped Phoenix adapter.
///
/// stability: internal
fn cbif_liveview_template<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    if args.len() != 1 {
        return BifRet::err(BifErr::BadArity);
    }
    let budget = ProjectionBudget::default();
    let Ok(view) = find(env, args, &budget) else {
        return BifRet::err(BifErr::BadArg);
    };
    let (segments, fingerprint, root, context) = (view.template)();
    if context != ContentContext::Html || crate::render::metadata(segments, &budget).is_err() {
        return BifRet::err(BifErr::BadArg);
    }
    let mut sink = BifCtxSink::new(env.ctx, env.atoms);
    let built = (|| -> Result<RawWord, EncodeError> {
        let segments = encode_statics(&mut sink, segments)?;
        let fingerprint = sink.write_i64(fingerprint as i64)?;
        let root = RawWord::atom(if root { ATOM_TRUE } else { ATOM_FALSE });
        sink.write_tuple(&[segments, fingerprint, root])
    })();
    match built {
        Ok(raw) => BifRet::ok(BifVal::from_raw_unchecked_call(raw)),
        Err(_) => BifRet::err(BifErr::SystemLimit),
    }
}

/// `dreamvm_liveview:mount/5`, called by the shipped Phoenix adapter.
///
/// stability: internal
fn cbif_liveview_mount<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    if args.len() != 5 {
        return BifRet::err(BifErr::BadArity);
    }
    let Ok(connected) = boolean(args, 4) else {
        return BifRet::err(BifErr::BadArg);
    };
    invoke(env, args, |v| v.mount, connected)
}

/// `dreamvm_liveview:handle_event/4`, called by the shipped Phoenix adapter.
///
/// stability: internal
fn cbif_liveview_handle_event<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    if args.len() != 4 {
        return BifRet::err(BifErr::BadArity);
    }
    invoke(env, args, |v| v.event, true)
}

/// `dreamvm_liveview:handle_info/3`, called by the shipped Phoenix adapter.
///
/// stability: internal
fn cbif_liveview_handle_info<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    if args.len() != 3 {
        return BifRet::err(BifErr::BadArity);
    }
    invoke(env, args, |v| v.info, true)
}

/// `dreamvm_liveview:handle_params/5`, called by the shipped Phoenix adapter.
///
/// stability: internal
fn cbif_liveview_handle_params<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    if args.len() != 5 {
        return BifRet::err(BifErr::BadArity);
    }
    let Ok(connected) = boolean(args, 4) else {
        return BifRet::err(BifErr::BadArg);
    };
    invoke(env, args, |v| v.params, connected)
}

/// `dreamvm_liveview:resume_host/6`, called by the shipped Phoenix adapter.
///
/// stability: internal
fn cbif_liveview_resume_host<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    if args.len() != 6 {
        return BifRet::err(BifErr::BadArity);
    }
    let Ok(connected) = boolean(args, 4) else {
        return BifRet::err(BifErr::BadArg);
    };
    invoke(env, args, |v| v.resume, connected)
}

/// `dreamvm_liveview:render_dynamics/3`, called by the shipped Phoenix adapter.
///
/// stability: internal
fn cbif_liveview_render_dynamics<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    if args.len() != 3 {
        return BifRet::err(BifErr::BadArity);
    }
    let budget = ProjectionBudget::default();
    let (Ok(view), Ok(track)) = (find(env, args, &budget), boolean(args, 2)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let values = {
        let Ok(source) = make_payload(env, args, 1) else {
            return BifRet::err(BifErr::BadArg);
        };
        match (view.render)(source, track, &budget) {
            Ok(values) => values,
            Err(_) => return BifRet::err(BifErr::BadArg),
        }
    };
    let mut sink = BifCtxSink::new(env.ctx, env.atoms);
    match encode_dynamics(&mut sink, values) {
        Ok(raw) => BifRet::ok(BifVal::from_raw_unchecked_call(raw)),
        Err(_) => BifRet::err(BifErr::SystemLimit),
    }
}

/// Non-generic `--emit=asm` probe entry point for `dreamvm_liveview:handle_event/4`
/// returning single-register `BifRet<'call>` (`8 B` in `%rax`).
#[inline(never)]
pub fn core_liveview_handle_event_probe<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    cbif_liveview_handle_event(env, args)
}

/// Resolves one of the `dreamvm_liveview` `CoreBifRegistration` entry points by `(function, arity)`.
#[must_use]
pub fn lookup_core_liveview_bif(function: &str, arity: u32) -> Option<CoreBifFn> {
    inventory::iter::<CoreBifRegistration>
        .into_iter()
        .find(|reg| {
            reg.module == "dreamvm_liveview" && reg.function == function && reg.arity == arity
        })
        .map(|reg| reg.func)
}

inventory::submit! {
    CoreBifRegistration {
        module: "dreamvm_liveview",
        function: "template",
        arity: 1,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: false,
        func: cbif_liveview_template,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: module_path!(),
    }
}

inventory::submit! {
    CoreBifRegistration {
        module: "dreamvm_liveview",
        function: "mount",
        arity: 5,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: true,
        func: cbif_liveview_mount,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: module_path!(),
    }
}

inventory::submit! {
    CoreBifRegistration {
        module: "dreamvm_liveview",
        function: "handle_event",
        arity: 4,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: true,
        func: cbif_liveview_handle_event,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: module_path!(),
    }
}

inventory::submit! {
    CoreBifRegistration {
        module: "dreamvm_liveview",
        function: "handle_info",
        arity: 3,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: true,
        func: cbif_liveview_handle_info,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: module_path!(),
    }
}

inventory::submit! {
    CoreBifRegistration {
        module: "dreamvm_liveview",
        function: "handle_params",
        arity: 5,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: true,
        func: cbif_liveview_handle_params,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: module_path!(),
    }
}

inventory::submit! {
    CoreBifRegistration {
        module: "dreamvm_liveview",
        function: "resume_host",
        arity: 6,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: true,
        func: cbif_liveview_resume_host,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: module_path!(),
    }
}

inventory::submit! {
    CoreBifRegistration {
        module: "dreamvm_liveview",
        function: "render_dynamics",
        arity: 3,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: false,
        func: cbif_liveview_render_dynamics,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: module_path!(),
    }
}
