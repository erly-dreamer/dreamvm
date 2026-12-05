//! Scoped linked callbacks and bounded prepared Phoenix descriptors over `CoreBifEnv`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::OnceLock;

use crate::render::{ContentContext, DynamicValue as D, Prepared};
use crate::view::Navigation;
use crate::{
    Assigns, Dynamic, EventOutcome, Field, HostError, HostProtocol, InternalRoute, LiveEvent,
    LiveView, Payload, ProjectionBudget, RowKey, Value, ViewAction, ViewCtx, ViewError, ViewReady,
};
use dreamvm::__private::core_bif::{
    BifErr, BifRet, BifVal, CoreBifEnv, CoreBifFn, CoreBifRegistration,
};
use dreamvm::__private::core_word::erly_bridge::local_raw_word_to_erly_pid;
use dreamvm::__private::core_word::{ATOM_FALSE, ATOM_TRUE, RawWord};
use dreamvm::__private::{BifCtxSink, CachedAtomKey, TurnByteScratch};
use dreamvm::codec::raw::{TermSink, TurnDecoder};
use dreamvm::codec::{Decode, EncodeError};
use dreamvm::prelude::{Atom, Pid, atom};

static ATOM_NIL: CachedAtomKey = CachedAtomKey::new("nil");
static ATOM_HOST: CachedAtomKey = CachedAtomKey::new("host");
static ATOM_READY: CachedAtomKey = CachedAtomKey::new("ready");
static ATOM_PATCH: CachedAtomKey = CachedAtomKey::new("patch");
static ATOM_NAVIGATE: CachedAtomKey = CachedAtomKey::new("navigate");
static ATOM_RENDERED: CachedAtomKey = CachedAtomKey::new("rendered");
static ATOM_ROWS: CachedAtomKey = CachedAtomKey::new("rows");
static ATOM_STATIC_ROWS: CachedAtomKey = CachedAtomKey::new("static_rows");

static VIEW_INDEX: OnceLock<HashMap<&'static str, Option<&'static Registration>>> = OnceLock::new();

thread_local! {
    static STATIC_ATOM_CACHE: RefCell<HashMap<(usize, usize, u64), u32>> =
        RefCell::new(HashMap::new());
}

#[inline]
fn intern_static_key<S: TermSink>(
    sink: &mut S,
    name: &'static str,
) -> Result<RawWord, EncodeError> {
    let tid = sink.atoms().table_id();
    let cache_key = (name.as_ptr() as usize, name.len(), tid);
    if let Some(id) = STATIC_ATOM_CACHE.with(|c| c.borrow().get(&cache_key).copied()) {
        return Ok(RawWord::atom(id));
    }
    let raw = sink.intern_atom_str(name)?;
    if let Some(id) = raw.as_atom() {
        STATIC_ATOM_CACHE.with(|c| {
            let mut map = c.borrow_mut();
            if map.len() >= 4096 {
                map.clear();
            }
            map.insert(cache_key, id);
        });
    }
    Ok(raw)
}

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
                let params = make_payload(env, args, 1, ctx.budget())?;
                let session = make_payload(env, args, 2, ctx.budget())?;
                let connect = make_payload(env, args, 3, ctx.budget())?;
                finish::<V>(V::mount(params, session, connect, ctx)?, false)
            },
            event: |env, args, ctx| {
                let name = text(env, args, 1, ctx.budget())?;
                let payload = make_payload(env, args, 2, ctx.budget())?;
                let source = make_payload(env, args, 3, ctx.budget())?;
                let event = V::Event::decode(&name, payload, ctx.budget())?;
                let assigns = V::Assigns::decode(source, ctx.budget())?;
                finish::<V>(V::handle_event(event, assigns, ctx)?, true)
            },
            info: |env, args, ctx| {
                let msg_payload = make_payload(env, args, 1, ctx.budget())?;
                let info = match msg_payload.assign::<V::Info>("__dreamvm_value__") {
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
                let assigns =
                    V::Assigns::decode(make_payload(env, args, 2, ctx.budget())?, ctx.budget())?;
                finish::<V>(V::handle_info(info, assigns, ctx)?, false)
            },
            params: |env, args, ctx| {
                let route = InternalRoute::parse(text(env, args, 2, ctx.budget())?)?;
                let assigns =
                    V::Assigns::decode(make_payload(env, args, 3, ctx.budget())?, ctx.budget())?;
                let params = make_payload(env, args, 1, ctx.budget())?;
                finish::<V>(V::handle_params(params, route, assigns, ctx)?, false)
            },
            resume: |env, args, ctx| {
                let allow_reply = boolean(args, 5)?;
                let cont =
                    make_payload(env, args, 1, ctx.budget())?
                        .assign::<<V::Host as HostProtocol>::Continuation>("__dreamvm_value__")?;
                let original = if nil(env, args, 3, ctx.budget())? {
                    None
                } else {
                    Some(V::Assigns::decode(
                        make_payload(env, args, 3, ctx.budget())?,
                        ctx.budget(),
                    )?)
                };
                let result_payload = make_payload(env, args, 2, ctx.budget())?;
                let error = result_payload.assign::<Option<HostError>>("__dreamvm_error__")?;
                let reply = match error {
                    Some(e) => Err(e),
                    None => result_payload
                        .assign::<<V::Host as HostProtocol>::Reply>("__dreamvm_value__")
                        .map_err(|_| HostError::InvalidReply),
                };
                ready(V::resume_host(cont, reply, original, ctx)?, allow_reply)
            },
            render: |source, track, b| {
                let template = V::template();
                if template.context != ContentContext::Html
                    || template.statics.len() != template.slots.len() + 1
                {
                    return Err(ViewError::InvalidContext);
                }
                source.ensure_map()?;
                let ssr_static = !track && source.connected_flag()? == Some(false);
                b.with_ssr_static(ssr_static, || {
                    b.nodes(template.slots.len())?;
                    let mut dynamics = Vec::new();
                    dynamics
                        .try_reserve(template.slots.len())
                        .map_err(|_| ViewError::AllocationRefused)?;
                    for slot in template.slots {
                        dynamics.push(if track && !source.changed(slot.field)? {
                            Dynamic::unchanged()
                        } else {
                            (slot.project)(source, b)?
                        });
                    }
                    Ok(dynamics)
                })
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
        Value::Integer(_) | Value::Unsigned(_) | Value::Bool(_) | Value::Nil => b.nodes(1),
        Value::Float(n) => {
            if !n.is_finite() {
                return Err(ViewError::InvalidField);
            }
            b.nodes(1)
        }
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
    budget: &'a ProjectionBudget,
) -> Result<Payload<'a>, ViewError> {
    let raw = args.get(index).ok_or(ViewError::ProjectionRefused)?.raw();
    Ok(Payload::from_env(env, raw, budget))
}

fn text(
    env: &CoreBifEnv<'_, '_, '_>,
    args: &[BifVal<'_>],
    index: usize,
    b: &ProjectionBudget,
) -> Result<String, ViewError> {
    b.nodes(1)?;
    let raw = args.get(index).ok_or(ViewError::ProjectionRefused)?.raw();
    let v = Payload::from_env(env, raw, b).value_ref();
    v.with_binary_bytes_bounded(b.limits.binary_bytes.min(b.remaining_bytes()), |bytes| {
        b.bytes(bytes.len())?;
        let text = std::str::from_utf8(bytes).map_err(|_| ViewError::InvalidField)?;
        let mut out = String::new();
        out.try_reserve(text.len())
            .map_err(|_| ViewError::AllocationRefused)?;
        out.push_str(text);
        Ok(out)
    })?
    .ok_or(ViewError::InvalidField)?
}

fn nil(
    env: &CoreBifEnv<'_, '_, '_>,
    args: &[BifVal<'_>],
    index: usize,
    b: &ProjectionBudget,
) -> Result<bool, ViewError> {
    let raw = args.get(index).ok_or(ViewError::ProjectionRefused)?.raw();
    Payload::from_env(env, raw, b)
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

fn view_index() -> &'static HashMap<&'static str, Option<&'static Registration>> {
    VIEW_INDEX.get_or_init(|| {
        let mut map: HashMap<&'static str, Option<&'static Registration>> = HashMap::new();
        for entry in inventory::iter::<Registration> {
            map.entry(entry.name)
                .and_modify(|slot| *slot = None)
                .or_insert(Some(entry));
        }
        map
    })
}

fn find(
    env: &CoreBifEnv<'_, '_, '_>,
    args: &[BifVal<'_>],
    b: &ProjectionBudget,
) -> Result<&'static Registration, ViewError> {
    b.nodes(1)?;
    let raw = args.first().ok_or(ViewError::ProjectionRefused)?.raw();
    let v = Payload::from_env(env, raw, b).value_ref();
    v.with_binary_bytes_bounded(b.limits.binary_bytes.min(b.remaining_bytes()), |bytes| {
        b.bytes(bytes.len())?;
        let key = std::str::from_utf8(bytes).map_err(|_| ViewError::InvalidField)?;
        if HAS_DEV_LIVEVIEWS.load(core::sync::atomic::Ordering::Acquire)
            && let Some(&dev_entry) = DEV_LIVEVIEWS
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .get(key)
        {
            return Ok(dev_entry);
        }
        view_index()
            .get(key)
            .copied()
            .flatten()
            .ok_or(ViewError::UnknownView)
    })?
    .ok_or(ViewError::InvalidField)?
}

fn caller_pid(env: &CoreBifEnv<'_, '_, '_>) -> Pid {
    let local_info = env
        .atoms
        .node_table()
        .and_then(|nodes| nodes.local())
        .and_then(|(name, creation)| Atom::from_utf8(name.as_bytes()).ok().map(|a| (a, creation)));
    if let Some((ref local_atom, creation)) = local_info
        && let Ok(pid) = local_raw_word_to_erly_pid(env.self_pid, local_atom, creation)
    {
        return pid;
    }
    if env.self_pid.as_pid().is_none() {
        let read = env.turn_read();
        let scratch = TurnByteScratch::new();
        let mut dec = TurnDecoder::new(&read, env.atoms, &scratch);
        if let Some(nodes) = env.atoms.node_table() {
            dec = dec.with_node_table(nodes);
        }
        if let Some((ref local_atom, creation)) = local_info {
            dec = dec.with_local_node(local_atom, creation);
        }
        if let Ok(pid) = Pid::decode_beam(&dec, read.brand(env.self_pid)) {
            return pid;
        }
    }
    let fallback = atom("nonode@nohost");
    local_raw_word_to_erly_pid(env.self_pid, &fallback, 0)
        .unwrap_or_else(|_| Pid::new(fallback, 0, 0, 0))
}

fn encode_value<S: TermSink>(sink: &mut S, v: Value) -> Result<RawWord, EncodeError> {
    match v {
        Value::Integer(n) => sink.write_i64(n),
        Value::Unsigned(n) => sink.write_u64(n),
        Value::Float(n) => sink.write_f64(n),
        Value::Text(s) => sink.write_binary(s.as_bytes()),
        Value::Bool(b) => Ok(RawWord::atom(if b { ATOM_TRUE } else { ATOM_FALSE })),
        Value::Atom(name) => intern_static_key(sink, name),
        Value::Nil => sink.intern_cached_atom(&ATOM_NIL),
        Value::Record(fields) => encode_fields(sink, fields),
        Value::Tuple(values) => {
            if values.len() <= 16 {
                let mut words = [RawWord::NIL; 16];
                let mut len = 0usize;
                for val in values {
                    words[len] = encode_value(sink, val)?;
                    len += 1;
                }
                sink.write_tuple(&words[..len])
            } else {
                let mut words = Vec::new();
                words
                    .try_reserve(values.len())
                    .map_err(|_| EncodeError::SystemLimit)?;
                for val in values {
                    words.push(encode_value(sink, val)?);
                }
                sink.write_tuple(&words)
            }
        }
        Value::List(values) => {
            let mut tail = RawWord::nil();
            for val in values.into_iter().rev() {
                let head = encode_value(sink, val)?;
                tail = sink.write_cons(head, tail)?;
            }
            Ok(tail)
        }
    }
}

fn encode_fields<S: TermSink>(sink: &mut S, fields: Fields) -> Result<RawWord, EncodeError> {
    if fields.len() <= 32 {
        let mut pairs = [(RawWord::NIL, RawWord::NIL); 32];
        let mut len = 0usize;
        for (key, v) in fields {
            let kw = intern_static_key(sink, key)?;
            let vw = encode_value(sink, v)?;
            pairs[len] = (kw, vw);
            len += 1;
        }
        sink.write_map_pairs(&pairs[..len])
    } else {
        let mut pairs = Vec::new();
        pairs
            .try_reserve(fields.len())
            .map_err(|_| EncodeError::SystemLimit)?;
        for (key, v) in fields {
            let kw = intern_static_key(sink, key)?;
            let vw = encode_value(sink, v)?;
            pairs.push((kw, vw));
        }
        sink.write_map_pairs(&pairs)
    }
}

fn encode_pairs<S: TermSink>(
    sink: &mut S,
    pairs: Vec<(String, Value)>,
) -> Result<RawWord, EncodeError> {
    let mut tail = RawWord::nil();
    for (key, v) in pairs.into_iter().rev() {
        let kw = sink.write_binary(key.as_bytes())?;
        let vw = encode_value(sink, v)?;
        let tup = sink.write_tuple(&[kw, vw])?;
        tail = sink.write_cons(tup, tail)?;
    }
    Ok(tail)
}

fn encode_action<S: TermSink>(sink: &mut S, action: Action) -> Result<RawWord, EncodeError> {
    match action {
        Action::Host {
            service,
            timeout,
            request,
            continuation,
        } => {
            let tag = sink.intern_cached_atom(&ATOM_HOST)?;
            let service = intern_static_key(sink, service)?;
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
            let tag = sink.intern_cached_atom(&ATOM_READY)?;
            let reply = match reply {
                Some(v) => encode_pairs(sink, v)?,
                None => sink.intern_cached_atom(&ATOM_NIL)?,
            };
            let fields = encode_fields(sink, fields)?;
            let mut pushes_tail = RawWord::nil();
            for (name, payload) in pushes.into_iter().rev() {
                let nw = sink.write_binary(name.as_bytes())?;
                let pw = encode_pairs(sink, payload)?;
                let tup = sink.write_tuple(&[nw, pw])?;
                pushes_tail = sink.write_cons(tup, pushes_tail)?;
            }
            let navigation = match navigation {
                None => sink.intern_cached_atom(&ATOM_NIL)?,
                Some(navigation) => {
                    let (kind_key, to, replace) = match navigation {
                        Navigation::Patch(to, replace) => (&ATOM_PATCH, to, replace),
                        Navigation::Navigate(to, replace) => (&ATOM_NAVIGATE, to, replace),
                    };
                    let kind = sink.intern_cached_atom(kind_key)?;
                    let to = sink.write_binary(to.as_str().as_bytes())?;
                    let replace = RawWord::atom(if replace { ATOM_TRUE } else { ATOM_FALSE });
                    sink.write_tuple(&[kind, to, replace])?
                }
            };
            sink.write_tuple(&[tag, reply, fields, pushes_tail, navigation])
        }
    }
}

fn encode_statics<S: TermSink>(sink: &mut S, segments: &[&str]) -> Result<RawWord, EncodeError> {
    let mut tail = RawWord::nil();
    for seg in segments.iter().rev() {
        let bin = sink.write_binary(seg.as_bytes())?;
        tail = sink.write_cons(bin, tail)?;
    }
    Ok(tail)
}

fn encode_dynamics<S: TermSink>(
    sink: &mut S,
    values: Vec<Dynamic>,
) -> Result<RawWord, EncodeError> {
    let mut tail = RawWord::nil();
    for v in values.into_iter().rev() {
        let head = encode_dynamic(sink, v)?;
        tail = sink.write_cons(head, tail)?;
    }
    Ok(tail)
}

fn encode_prepared<S: TermSink>(sink: &mut S, p: Prepared) -> Result<RawWord, EncodeError> {
    let tag = sink.intern_cached_atom(&ATOM_RENDERED)?;
    let statics = encode_statics(sink, p.statics)?;
    let fingerprint = sink.write_i64(p.fingerprint as i64)?;
    let root = RawWord::atom(if p.root { ATOM_TRUE } else { ATOM_FALSE });
    let dynamics = encode_dynamics(sink, p.dynamics)?;
    sink.write_tuple(&[tag, statics, fingerprint, root, dynamics])
}

fn encode_dynamic<S: TermSink>(sink: &mut S, v: Dynamic) -> Result<RawWord, EncodeError> {
    match v.0 {
        D::Unchanged => sink.intern_cached_atom(&ATOM_NIL),
        D::Empty => sink.write_binary(&[]),
        D::InlineAscii { buf, len } => sink.write_binary(&buf[..usize::from(len)]),
        D::Text(s) => sink.write_binary(s.as_bytes()),
        D::Rendered(p) => encode_prepared(sink, p),
        D::Rows(rows) => {
            let tag = sink.intern_cached_atom(&ATOM_ROWS)?;
            let statics = encode_statics(sink, rows.statics)?;
            let fingerprint = sink.write_i64(rows.fingerprint as i64)?;
            let mut entries_tail = RawWord::nil();
            for (key, snapshot, dyns) in rows.entries.into_iter().rev() {
                let key = match key {
                    RowKey::Integer(v) => sink.write_i64(v)?,
                    RowKey::Text(v) => sink.write_binary(v.as_bytes())?,
                };
                let snapshot = encode_value(sink, snapshot)?;
                let dyns = encode_dynamics(sink, dyns)?;
                let tup = sink.write_tuple(&[key, snapshot, dyns])?;
                entries_tail = sink.write_cons(tup, entries_tail)?;
            }
            sink.write_tuple(&[tag, statics, fingerprint, entries_tail])
        }
        D::StaticRows(rows) => {
            let tag = sink.intern_cached_atom(&ATOM_STATIC_ROWS)?;
            let statics = encode_statics(sink, rows.statics)?;
            let fingerprint = sink.write_i64(rows.fingerprint as i64)?;
            let mut rows_tail = RawWord::nil();
            for dyns in rows.rows.into_iter().rev() {
                let dyns = encode_dynamics(sink, dyns)?;
                rows_tail = sink.write_cons(dyns, rows_tail)?;
            }
            sink.write_tuple(&[tag, statics, fingerprint, rows_tail])
        }
    }
}

#[inline]
const fn encode_err_to_bif_err(err: EncodeError) -> BifErr {
    match err {
        EncodeError::SystemLimit | EncodeError::InlineCapacityExceeded => BifErr::SystemLimit,
        EncodeError::AtomTooLong
        | EncodeError::NonFiniteFloat
        | EncodeError::MissingResourceTable
        | EncodeError::MapDuplicateKey => BifErr::BadArg,
    }
}

#[inline]
const fn view_err_to_bif_err(err: ViewError) -> BifErr {
    match err {
        ViewError::LimitExceeded | ViewError::AllocationRefused => BifErr::SystemLimit,
        ViewError::UnknownView
        | ViewError::UnknownEvent
        | ViewError::ProjectionRefused
        | ViewError::InvalidField
        | ViewError::InvalidContext
        | ViewError::DuplicateKey
        | ViewError::InvalidRoute
        | ViewError::MultipleNavigation
        | ViewError::HostUnavailable => BifErr::BadArg,
    }
}

fn invoke<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
    which: fn(&Registration) -> Callback,
    connected: bool,
) -> BifRet<'call> {
    let budget = ProjectionBudget::default();
    let view = match find(env, args, &budget) {
        Ok(view) => view,
        Err(err) => return BifRet::err(view_err_to_bif_err(err)),
    };
    let pid = caller_pid(env);
    let ctx = ViewCtx {
        pid: &pid,
        connected,
        budget: &budget,
    };
    let result = match which(view)(env, args, &ctx) {
        Ok(result) => result,
        Err(err) => return BifRet::err(view_err_to_bif_err(err)),
    };
    let mut sink = BifCtxSink::new(env.ctx, env.atoms);
    match encode_action(&mut sink, result) {
        Ok(raw) => BifRet::ok(BifVal::from_raw_unchecked_call(raw)),
        Err(err) => BifRet::err(encode_err_to_bif_err(err)),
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
    let view = match find(env, args, &budget) {
        Ok(view) => view,
        Err(err) => return BifRet::err(view_err_to_bif_err(err)),
    };
    let (segments, fingerprint, root, context) = (view.template)();
    if context != ContentContext::Html {
        return BifRet::err(BifErr::BadArg);
    }
    if let Err(err) = crate::render::metadata(segments, &budget) {
        return BifRet::err(view_err_to_bif_err(err));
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
        Err(err) => BifRet::err(encode_err_to_bif_err(err)),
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
    let track = match boolean(args, 2) {
        Ok(track) => track,
        Err(err) => return BifRet::err(view_err_to_bif_err(err)),
    };
    let view = match find(env, args, &budget) {
        Ok(view) => view,
        Err(err) => return BifRet::err(view_err_to_bif_err(err)),
    };
    let values = {
        let source = match make_payload(env, args, 1, &budget) {
            Ok(source) => source,
            Err(err) => return BifRet::err(view_err_to_bif_err(err)),
        };
        match (view.render)(source, track, &budget) {
            Ok(values) => values,
            Err(err) => return BifRet::err(view_err_to_bif_err(err)),
        }
    };
    let mut sink = BifCtxSink::new(env.ctx, env.atoms);
    match encode_dynamics(&mut sink, values) {
        Ok(raw) => BifRet::ok(BifVal::from_raw_unchecked_call(raw)),
        Err(err) => BifRet::err(encode_err_to_bif_err(err)),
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
        reentrant: None,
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
        reentrant: None,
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
        reentrant: None,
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
        reentrant: None,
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
        reentrant: None,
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
        reentrant: None,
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
        reentrant: None,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: module_path!(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_error_maps_to_accurate_bif_error_reasons() {
        assert_eq!(
            encode_err_to_bif_err(EncodeError::AtomTooLong),
            BifErr::BadArg
        );
        assert_eq!(
            encode_err_to_bif_err(EncodeError::NonFiniteFloat),
            BifErr::BadArg
        );
        assert_eq!(
            encode_err_to_bif_err(EncodeError::MapDuplicateKey),
            BifErr::BadArg
        );
        assert_eq!(
            encode_err_to_bif_err(EncodeError::MissingResourceTable),
            BifErr::BadArg
        );
        assert_eq!(
            encode_err_to_bif_err(EncodeError::SystemLimit),
            BifErr::SystemLimit
        );
        assert_eq!(
            encode_err_to_bif_err(EncodeError::InlineCapacityExceeded),
            BifErr::SystemLimit
        );
    }

    #[test]
    fn encode_value_rejects_overlong_atom_name_as_badarg() {
        use dreamvm::__private::core_bif::RegionOwnerBifExt;
        use dreamvm::__private::core_heap::region::RegionOwner;
        use dreamvm::__private::core_word::AtomTable;

        const OVERLONG_BYTES: [u8; 256] = [b'a'; 256];
        const OVERLONG_ATOM: &str = match std::str::from_utf8(&OVERLONG_BYTES) {
            Ok(s) => s,
            Err(_) => unreachable!(),
        };

        let atoms = AtomTable::with_bootstrap();
        let mut owner = RegionOwner::with_capacity(64, 16);
        owner
            .with_bif_ctx(|ctx| {
                let mut sink = BifCtxSink::new(ctx, &atoms);
                let err = encode_value(&mut sink, Value::Atom(OVERLONG_ATOM))
                    .expect_err("256-character atom name must fail encoding");
                assert_eq!(err, EncodeError::AtomTooLong);
                assert_eq!(encode_err_to_bif_err(err), BifErr::BadArg);

                let nan_err = encode_value(&mut sink, Value::Float(f64::NAN))
                    .expect_err("NaN float must fail encoding");
                assert_eq!(nan_err, EncodeError::NonFiniteFloat);
                assert_eq!(encode_err_to_bif_err(nan_err), BifErr::BadArg);
            })
            .expect("with_bif_ctx");
    }
}
