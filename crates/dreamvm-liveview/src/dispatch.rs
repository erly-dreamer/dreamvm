//! Immutable view dispatch through both the legacy lexical `#[bif]` surface and
//! direct v2 `CoreBifRegistration` (`CoreBifEnv -> BifRet<'call>` in `%rax`).

use crate::{
    Assigns, CorePayload, EventOutcome, Field, LiveEvent, LiveView, Payload, Value, ViewCtx,
    ViewError,
};
use dreamvm_native::__private::core_bif::{
    BifErr, BifRet, BifVal, CoreBifEnv, CoreBifFn, CoreBifRegistration,
};
use dreamvm_native::__private::core_heap::binary::alloc_binary_raw;
use dreamvm_native::__private::core_heap::region::TurnRead;
use dreamvm_native::__private::core_word::{
    ATOM_FALSE, ATOM_TRUE, RawWord, SPACE_YOUNG, TAG_CONS, TAG_MASK, TAG_OVERFLOW, TAG_TUPLE,
};
use dreamvm_native::bif::{
    BifArgs, ExceptionSpec, NativeBuild, NativeBuilt, NativeCall, NativeOutcome, ProcessBifContext,
    bif,
};
use dreamvm_native::codec::RegionSetTermBuildRejection;
use dreamvm_native::prelude::{Pid, atom};

type Fields = Vec<(&'static str, Value)>;
type Pushes = Vec<(String, Vec<(String, Value)>)>;
type ClientReply = Option<Vec<(String, Value)>>;
type EventCallback = for<'a> fn(
    &str,
    Payload<'a>,
    Payload<'a>,
    &mut ViewCtx<'_>,
) -> Result<(ClientReply, Fields), ViewError>;
type RenderCallback = fn(Payload<'_>, bool) -> Result<Vec<Option<String>>, ViewError>;
type CoreMountCallback = for<'ctx, 'call, 'vm> fn(
    RawWord,
    RawWord,
    &mut ViewCtx<'_>,
    &mut CoreBifEnv<'ctx, 'call, 'vm>,
) -> Result<RawWord, ViewError>;
type CoreEventCallback = for<'ctx, 'call, 'vm> fn(
    &str,
    RawWord,
    RawWord,
    &mut ViewCtx<'_>,
    &mut CoreBifEnv<'ctx, 'call, 'vm>,
) -> Result<(ClientReply, RawWord), ViewError>;
type CoreInfoCallback = for<'ctx, 'call, 'vm> fn(
    &str,
    RawWord,
    RawWord,
    &mut ViewCtx<'_>,
    &mut CoreBifEnv<'ctx, 'call, 'vm>,
) -> Result<RawWord, ViewError>;

/// Immutable, erased callback table. Register through `register_live_view!`.
pub struct Registration {
    name: &'static str,
    template: fn() -> (&'static [&'static str], u64),
    mount: for<'a> fn(Payload<'a>, Payload<'a>, &mut ViewCtx<'_>) -> Result<Fields, ViewError>,
    event: EventCallback,
    info: for<'a> fn(&str, Payload<'a>, Payload<'a>, &mut ViewCtx<'_>) -> Result<Fields, ViewError>,
    render: RenderCallback,
    mount_core: CoreMountCallback,
    event_core: CoreEventCallback,
    info_core: CoreInfoCallback,
}
inventory::collect!(Registration);

impl Registration {
    /// Build a table of monomorphized callbacks without retaining view state.
    pub const fn of<V: LiveView>() -> Self {
        Self {
            name: V::NAME,
            template: || {
                let t = V::template();
                (t.statics, t.fingerprint)
            },
            mount: |params, session, ctx| V::mount(params, session, ctx).map(|a| a.fields()),
            event: |name, payload, source, ctx| {
                let event = V::Event::decode(name, payload)?;
                let mut assigns = V::Assigns::decode(source)?;
                let before = assigns.fields();
                let reply = match V::handle_event(event, &mut assigns, ctx)? {
                    EventOutcome::NoReply => None,
                    EventOutcome::Reply(pairs) => Some(pairs),
                };
                Ok((reply, updates(before, assigns.fields())))
            },
            info: |name, payload, source, ctx| {
                let info = match V::Info::decode(name, payload) {
                    Ok(info) => info,
                    Err(ViewError::UnknownEvent) => return Ok(Vec::new()),
                    Err(error) => return Err(error),
                };
                let mut assigns = V::Assigns::decode(source)?;
                let before = assigns.fields();
                V::handle_info(info, &mut assigns, ctx)?;
                Ok(updates(before, assigns.fields()))
            },
            render: |source, track| {
                let assigns = V::Assigns::decode(source)?;
                V::template()
                    .slots
                    .iter()
                    .map(|slot| {
                        if track && !source.changed(slot.field)? {
                            Ok(None)
                        } else {
                            Ok(Some((slot.render)(&assigns)))
                        }
                    })
                    .collect()
            },
            mount_core: |params_w, session_w, ctx, env| {
                let assigns = {
                    let params = make_core_payload(env, params_w);
                    let session = make_core_payload(env, session_w);
                    V::mount(params, session, ctx)?
                };
                assigns.__encode_all_core(env)
            },
            event_core: |name, payload_w, source_w, ctx, env| {
                let (event, assigns) = {
                    let payload = make_core_payload(env, payload_w);
                    let source = make_core_payload(env, source_w);
                    (
                        V::Event::decode(name, payload)?,
                        V::Assigns::decode(source)?,
                    )
                };
                let (outcome, diff_w) =
                    V::Assigns::__handle_event_core::<V>(event, assigns, ctx, env)?;
                let reply = match outcome {
                    EventOutcome::NoReply => None,
                    EventOutcome::Reply(pairs) => Some(pairs),
                };
                Ok((reply, diff_w))
            },
            info_core: |name, payload_w, source_w, ctx, env| {
                let decoded = {
                    let payload = make_core_payload(env, payload_w);
                    match V::Info::decode(name, payload) {
                        Ok(info) => {
                            let source = make_core_payload(env, source_w);
                            Some((info, V::Assigns::decode(source)?))
                        }
                        Err(ViewError::UnknownEvent) => None,
                        Err(err) => return Err(err),
                    }
                };
                match decoded {
                    Some((info, assigns)) => {
                        V::Assigns::__handle_info_core::<V>(info, assigns, ctx, env)
                    }
                    None => crate::__private::alloc_presorted_atom_map(env, &[], &[]),
                }
            },
        }
    }
}

pub(crate) fn updates(before: Fields, after: Fields) -> Fields {
    after
        .into_iter()
        .filter(|(key, value)| {
            !before
                .iter()
                .any(|(old_key, old_value)| key == old_key && value == old_value)
        })
        .collect()
}

pub(crate) fn encode_fields_fallback_core<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    fields: Fields,
) -> Result<RawWord, ViewError> {
    let mut pairs = Vec::with_capacity(fields.len());
    for (k, v) in fields {
        let key_w = RawWord::atom(env.atoms.intern(k));
        let val_w = encode_value_core(env, v)?;
        pairs.push((key_w, val_w));
    }
    crate::__private::encode_unsorted_atom_pairs(env, &pairs)
}

#[inline(always)]
fn make_core_payload<'a>(env: &'a CoreBifEnv<'_, '_, '_>, root: RawWord) -> Payload<'a> {
    let young_limit = env.ctx.heap.young_top.min(env.ctx.heap.young.len());
    let young_ro = env.ctx.heap.young.get(..young_limit).unwrap_or(&[]);
    let old_ro = &*env.ctx.heap.old;
    let lit_ro = env.ctx.heap.lit;
    let ovf_ro = env
        .ctx
        .heap
        .overflow
        .as_ref()
        .map_or(&[][..], |ov| ov.words.as_slice());
    Payload::from_core(CorePayload::with_overflow(
        [young_ro, old_ro, lit_ro, &[]],
        ovf_ro,
        env.ctx.heap.bins,
        env.atoms,
        root,
    ))
}

fn core_pid_to_legacy(raw_pid: RawWord) -> Pid {
    let (id, serial) = match raw_pid.as_pid() {
        Some((sched, generation, slot_idx)) => (
            ((u32::from(sched) & 0x3FF) << 18) | (slot_idx & 0x3FFFF),
            u32::from(generation),
        ),
        None => (0, 0),
    };
    dreamvm_native::__private::term::Pid::external(dreamvm_native::__private::symbols::Pid::new(
        atom("nonode@nohost"),
        id,
        serial,
        0,
    ))
}

fn read_utf8_core(env: &CoreBifEnv<'_, '_, '_>, word: RawWord) -> Result<String, ViewError> {
    let young_limit = env.ctx.heap.young_top.min(env.ctx.heap.young.len());
    let young_ro = env.ctx.heap.young.get(..young_limit).unwrap_or(&[]);
    let ovf_ro = env
        .ctx
        .heap
        .overflow
        .as_ref()
        .map_or(&[][..], |ov| ov.words.as_slice());
    let read = TurnRead::new(
        [young_ro, &*env.ctx.heap.old, env.ctx.heap.lit, &[]],
        env.ctx.heap.bins,
    );
    let view = crate::read_binary_ov(&read, ovf_ro, word).ok_or(ViewError::InvalidField)?;
    std::str::from_utf8(view.as_slice())
        .map(str::to_owned)
        .map_err(|_| ViewError::InvalidField)
}

fn find_core(
    env: &CoreBifEnv<'_, '_, '_>,
    key_word: RawWord,
) -> Result<&'static Registration, ViewError> {
    let name = read_utf8_core(env, key_word)?;
    inventory::iter::<Registration>
        .into_iter()
        .find(|entry| entry.name == name)
        .ok_or(ViewError::UnknownView)
}

fn read_bool_core(word: RawWord) -> Result<bool, ViewError> {
    match word.as_atom() {
        Some(ATOM_TRUE) => Ok(true),
        Some(ATOM_FALSE) => Ok(false),
        _ => Err(ViewError::InvalidField),
    }
}

fn encode_value_core<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    val: Value,
) -> Result<RawWord, ViewError> {
    match val {
        Value::Integer(n) => n.encode_core(env),
        Value::Text(s) => Ok(alloc_binary_raw(&mut env.ctx.heap, s.as_bytes())),
        Value::Bool(b) => b.encode_core(env),
    }
}

fn alloc_cons_core(env: &mut CoreBifEnv<'_, '_, '_>, head: RawWord, tail: RawWord) -> RawWord {
    let any_ov = ((head.0 | tail.0) & TAG_MASK) == TAG_OVERFLOW;
    let top = env.ctx.heap.young_top;
    if !any_ov
        && let Some(end) = top.checked_add(2)
        && let Some([d0, d1]) = env
            .ctx
            .heap
            .young
            .get_mut(top..end)
            .and_then(|s| s.first_chunk_mut::<2>())
    {
        *d0 = head;
        *d1 = tail;
        env.ctx.heap.young_top = end;
        return RawWord::direct(TAG_CONS, SPACE_YOUNG, top);
    }
    env.ctx.heap.overflow_mut().alloc_cons(head, tail)
}

fn alloc_tuple_core(env: &mut CoreBifEnv<'_, '_, '_>, elems: &[RawWord]) -> RawWord {
    let any_ov = elems.iter().any(|w| (w.0 & TAG_MASK) == TAG_OVERFLOW);
    let total = 1 + elems.len();
    let top = env.ctx.heap.young_top;
    if !any_ov
        && let Some(end) = top.checked_add(total)
        && let Some(dst) = env.ctx.heap.young.get_mut(top..end)
        && let Some((hdr_slot, elem_slots)) = dst.split_first_mut()
    {
        *hdr_slot = RawWord::tuple_header(elems.len());
        for (slot, &e) in elem_slots.iter_mut().zip(elems.iter()) {
            *slot = e;
        }
        env.ctx.heap.young_top = end;
        return RawWord::direct(TAG_TUPLE, SPACE_YOUNG, top);
    }
    env.ctx.heap.overflow_mut().alloc_tuple(elems)
}

fn alloc_list_core(env: &mut CoreBifEnv<'_, '_, '_>, items: &[RawWord]) -> RawWord {
    let mut tail = RawWord::nil();
    for &head in items.iter().rev() {
        tail = alloc_cons_core(env, head, tail);
    }
    tail
}

fn encode_pairs_core<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    pairs: Vec<(String, Value)>,
) -> Result<RawWord, ViewError> {
    let mut built = Vec::with_capacity(pairs.len());
    for (k, v) in pairs {
        let kw = alloc_binary_raw(&mut env.ctx.heap, k.as_bytes());
        let vw = encode_value_core(env, v)?;
        built.push(alloc_tuple_core(env, &[kw, vw]));
    }
    Ok(alloc_list_core(env, &built))
}

fn encode_pushes_core<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    pushes: Pushes,
) -> Result<RawWord, ViewError> {
    if pushes.is_empty() {
        return Ok(RawWord::nil());
    }
    let mut built = Vec::with_capacity(pushes.len());
    for (name, payload) in pushes {
        let nw = alloc_binary_raw(&mut env.ctx.heap, name.as_bytes());
        let pw = encode_pairs_core(env, payload)?;
        built.push(alloc_tuple_core(env, &[nw, pw]));
    }
    Ok(alloc_list_core(env, &built))
}

// ============================================================================
// Direct v2 `CoreBifRegistration` Entry Points (`8 B` `BifRet<'call>` in `%rax`)
// ============================================================================

fn cbif_liveview_template<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(&key_val) = args.first() else {
        return BifRet::err(BifErr::BadArity);
    };
    let Ok(view) = find_core(env, key_val.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let (statics, fingerprint) = (view.template)();
    let mut seg_words = Vec::with_capacity(statics.len());
    for seg in statics {
        seg_words.push(alloc_binary_raw(&mut env.ctx.heap, seg.as_bytes()));
    }
    let statics_list = alloc_list_core(env, &seg_words);
    let Ok(fp_word) = (fingerprint as i64).encode_core(env) else {
        return BifRet::err(BifErr::SystemLimit);
    };
    let root_word = RawWord::atom(ATOM_FALSE);
    let tup = alloc_tuple_core(env, &[statics_list, fp_word, root_word]);
    BifRet::ok(BifVal::from_raw_unchecked_call(tup))
}

fn cbif_liveview_mount<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(&[key_v, params_v, session_v, conn_v]) = args.first_chunk::<4>() else {
        return BifRet::err(BifErr::BadArity);
    };
    let (Ok(view), Ok(connected)) = (find_core(env, key_v.raw()), read_bool_core(conn_v.raw()))
    else {
        return BifRet::err(BifErr::BadArg);
    };
    let legacy_pid = core_pid_to_legacy(env.self_pid);
    let mut ctx = ViewCtx {
        pid: &legacy_pid,
        connected,
        pushes: Vec::new(),
    };
    let Ok(updates_w) = (view.mount_core)(params_v.raw(), session_v.raw(), &mut ctx, env) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Ok(pushes_w) = encode_pushes_core(env, ctx.pushes) else {
        return BifRet::err(BifErr::SystemLimit);
    };
    let tup = alloc_tuple_core(env, &[updates_w, pushes_w]);
    BifRet::ok(BifVal::from_raw_unchecked_call(tup))
}

fn cbif_liveview_handle_event<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(&[key_v, event_v, payload_v, assigns_v]) = args.first_chunk::<4>() else {
        return BifRet::err(BifErr::BadArity);
    };
    let (Ok(view), Ok(event_name)) = (
        find_core(env, key_v.raw()),
        read_utf8_core(env, event_v.raw()),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let legacy_pid = core_pid_to_legacy(env.self_pid);
    let mut ctx = ViewCtx {
        pid: &legacy_pid,
        connected: true,
        pushes: Vec::new(),
    };
    let Ok((reply, updates_w)) =
        (view.event_core)(&event_name, payload_v.raw(), assigns_v.raw(), &mut ctx, env)
    else {
        return BifRet::err(BifErr::BadArg);
    };
    let reply_w = match reply {
        Some(pairs) => {
            let Ok(w) = encode_pairs_core(env, pairs) else {
                return BifRet::err(BifErr::SystemLimit);
            };
            w
        }
        None => RawWord::atom(env.atoms.intern("nil")),
    };
    let Ok(pushes_w) = encode_pushes_core(env, ctx.pushes) else {
        return BifRet::err(BifErr::SystemLimit);
    };
    let tup = alloc_tuple_core(env, &[reply_w, updates_w, pushes_w]);
    BifRet::ok(BifVal::from_raw_unchecked_call(tup))
}

fn cbif_liveview_handle_info<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(&[key_v, msg_v, assigns_v]) = args.first_chunk::<3>() else {
        return BifRet::err(BifErr::BadArity);
    };
    let Ok(view) = find_core(env, key_v.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let legacy_pid = core_pid_to_legacy(env.self_pid);
    let mut ctx = ViewCtx {
        pid: &legacy_pid,
        connected: true,
        pushes: Vec::new(),
    };
    let atom_name = msg_v
        .raw()
        .as_atom()
        .and_then(|id| env.atoms.with_read_slice(|s| s.get(id as usize).cloned()));
    let updates_w = match atom_name {
        Some(name) => match (view.info_core)(&name, msg_v.raw(), assigns_v.raw(), &mut ctx, env) {
            Ok(w) => w,
            Err(_) => return BifRet::err(BifErr::BadArg),
        },
        None => match crate::__private::alloc_presorted_atom_map(env, &[], &[]) {
            Ok(w) => w,
            Err(_) => return BifRet::err(BifErr::SystemLimit),
        },
    };
    let Ok(pushes_w) = encode_pushes_core(env, ctx.pushes) else {
        return BifRet::err(BifErr::SystemLimit);
    };
    let tup = alloc_tuple_core(env, &[updates_w, pushes_w]);
    BifRet::ok(BifVal::from_raw_unchecked_call(tup))
}

fn cbif_liveview_render_dynamics<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(&[key_v, assigns_v, track_v]) = args.first_chunk::<3>() else {
        return BifRet::err(BifErr::BadArity);
    };
    let (Ok(view), Ok(track)) = (find_core(env, key_v.raw()), read_bool_core(track_v.raw())) else {
        return BifRet::err(BifErr::BadArg);
    };
    let dynamics = {
        let source = make_core_payload(env, assigns_v.raw());
        match (view.render)(source, track) {
            Ok(d) => d,
            Err(_) => return BifRet::err(BifErr::BadArg),
        }
    };
    let nil_atom = env.atoms.intern("nil");
    let mut item_words = Vec::with_capacity(dynamics.len());
    for slot_out in dynamics {
        match slot_out {
            Some(escaped) => {
                item_words.push(alloc_binary_raw(&mut env.ctx.heap, escaped.as_bytes()));
            }
            None => item_words.push(RawWord::atom(nil_atom)),
        }
    }
    let list_w = alloc_list_core(env, &item_words);
    BifRet::ok(BifVal::from_raw_unchecked_call(list_w))
}

/// Non-generic `--emit=asm` probe entry point for `dreamvm_liveview:handle_event/4`
/// returning single-register `BifRet<'call>` (`8 B` in `%rax`, `0` `sret` spills,
/// `0` `panic_bounds_check`).
#[inline(never)]
pub fn core_liveview_handle_event_probe<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    cbif_liveview_handle_event(env, args)
}

/// Resolves one of the 5 `dreamvm_liveview` `CoreBifRegistration` entry points by `(function, arity)`.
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
        arity: 4,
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

// ============================================================================
// Legacy v1 `#[bif]` Entry Points (Retained Until Wave 6 Cutover)
// ============================================================================

fn text(args: BifArgs<'_>, index: usize) -> Result<String, ViewError> {
    args.with_term_ref(index, |term| {
        term.with_binary_bytes(|bytes| {
            std::str::from_utf8(bytes)
                .map(str::to_owned)
                .map_err(|_| ViewError::InvalidField)
        })
        .map_err(|_| ViewError::InvalidField)?
        .ok_or(ViewError::InvalidField)?
    })
    .map_err(|_| ViewError::InvalidField)?
}
fn find(args: BifArgs<'_>) -> Result<&'static Registration, ViewError> {
    let name = text(args, 0)?;
    inventory::iter::<Registration>
        .into_iter()
        .find(|entry| entry.name == name)
        .ok_or(ViewError::UnknownView)
}
fn value<'b>(
    builder: &mut NativeBuild<'_, 'b>,
    value: Value,
) -> Result<NativeBuilt<'b>, RegionSetTermBuildRejection> {
    match value {
        Value::Integer(number) => builder.signed_integer(number),
        Value::Text(text) => builder.binary(text.into_bytes()),
        Value::Bool(value) => builder.atom(atom(if value { "true" } else { "false" })),
    }
}
fn list<'b>(
    builder: &mut NativeBuild<'_, 'b>,
    values: Vec<NativeBuilt<'b>>,
) -> Result<NativeBuilt<'b>, RegionSetTermBuildRejection> {
    let mut tail = builder.nil()?;
    for head in values.into_iter().rev() {
        tail = builder.cons(head, tail)?;
    }
    Ok(tail)
}
fn fields<'b>(
    builder: &mut NativeBuild<'_, 'b>,
    fields: Fields,
) -> Result<NativeBuilt<'b>, RegionSetTermBuildRejection> {
    let mut pairs = fields
        .into_iter()
        .map(|(key, item)| value(builder, item).map(|value| (atom(key), value)))
        .collect::<Result<Vec<_>, _>>()?;
    pairs.sort_by(|(left, _), (right, _)| left.cmp(right));
    builder.ordered_atom_map(&pairs)
}
fn pairs<'b>(
    builder: &mut NativeBuild<'_, 'b>,
    pairs: Vec<(String, Value)>,
) -> Result<NativeBuilt<'b>, RegionSetTermBuildRejection> {
    let mut built = Vec::new();
    for (key, item) in pairs {
        let key = builder.binary(key.into_bytes())?;
        let item = value(builder, item)?;
        built.push(builder.tuple(&[key, item])?);
    }
    list(builder, built)
}
fn pushes<'b>(
    builder: &mut NativeBuild<'_, 'b>,
    pushes: Pushes,
) -> Result<NativeBuilt<'b>, RegionSetTermBuildRejection> {
    let mut built = Vec::new();
    for (name, payload) in pushes {
        let name = builder.binary(name.into_bytes())?;
        let payload = pairs(builder, payload)?;
        built.push(builder.tuple(&[name, payload])?);
    }
    list(builder, built)
}
fn reject<'call>(call: &mut NativeCall<'call>) -> NativeOutcome<'call> {
    call.raise(ExceptionSpec::Badarg)
        .expect("one callback terminal")
}

#[bif(arity = 1)]
fn template<'call>(call: &mut NativeCall<'call>, args: BifArgs<'call>) -> NativeOutcome<'call> {
    let Ok(view) = find(args) else {
        return reject(call);
    };
    let (statics, fingerprint) = (view.template)();
    call.return_built(args, &[], |builder| {
        let segments = statics
            .iter()
            .map(|text| builder.binary(text.as_bytes().to_vec()))
            .collect::<Result<Vec<_>, _>>()?;
        let statics = list(builder, segments)?;
        let fingerprint = builder.signed_integer(fingerprint as i64)?;
        // Multiple top-level nodes are legal; do not assert a single-root tree.
        let root = builder.atom(atom("false"))?;
        let result = builder.tuple(&[statics, fingerprint, root])?;
        builder.select(result)
    })
    .expect("install template metadata")
}

#[bif(arity = 4, wants_process = true)]
fn mount<'call>(
    pid: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    _: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    let Ok(view) = find(args) else {
        return reject(call);
    };
    let connected = args
        .with_term_ref(3, |term| {
            term.as_atom()
                .map_err(|_| ViewError::InvalidField)?
                .and_then(|a| match a.as_str() {
                    "true" => Some(true),
                    "false" => Some(false),
                    _ => None,
                })
                .ok_or(ViewError::InvalidField)
        })
        .ok()
        .and_then(Result::ok);
    let Some(connected) = connected else {
        return reject(call);
    };
    let mut ctx = ViewCtx {
        pid,
        connected,
        pushes: Vec::new(),
    };
    let Ok(updates) = (view.mount)(Payload::new(args, 1), Payload::new(args, 2), &mut ctx) else {
        return reject(call);
    };
    call.return_built(args, &[], |builder| {
        let updates = fields(builder, updates)?;
        let pushes = pushes(builder, ctx.pushes)?;
        let result = builder.tuple(&[updates, pushes])?;
        builder.select(result)
    })
    .expect("install mounted assigns")
}

#[bif(arity = 4, wants_process = true)]
fn handle_event<'call>(
    pid: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    _: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    let (Ok(view), Ok(name)) = (find(args), text(args, 1)) else {
        return reject(call);
    };
    let mut ctx = ViewCtx {
        pid,
        connected: true,
        pushes: Vec::new(),
    };
    let Ok((reply, updates)) = (view.event)(
        &name,
        Payload::new(args, 2),
        Payload::new(args, 3),
        &mut ctx,
    ) else {
        return reject(call);
    };
    call.return_built(args, &[], |builder| {
        let reply = match reply {
            Some(reply) => pairs(builder, reply)?,
            None => builder.atom(atom("nil"))?,
        };
        let updates = fields(builder, updates)?;
        let pushes = pushes(builder, ctx.pushes)?;
        let result = builder.tuple(&[reply, updates, pushes])?;
        builder.select(result)
    })
    .expect("install event outcome")
}

#[bif(arity = 3, wants_process = true)]
fn handle_info<'call>(
    pid: &Pid,
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    _: &mut ProcessBifContext<'_>,
) -> NativeOutcome<'call> {
    let Ok(view) = find(args) else {
        return reject(call);
    };
    let name = args
        .with_term_ref(1, |term| term.as_atom())
        .ok()
        .and_then(Result::ok)
        .flatten();
    let mut ctx = ViewCtx {
        pid,
        connected: true,
        pushes: Vec::new(),
    };
    let updates = match name {
        Some(name) => match (view.info)(
            name.as_str(),
            Payload::new(args, 1),
            Payload::new(args, 2),
            &mut ctx,
        ) {
            Ok(fields) => fields,
            Err(_) => return reject(call),
        },
        None => Vec::new(),
    };
    call.return_built(args, &[], |builder| {
        let updates = fields(builder, updates)?;
        let pushes = pushes(builder, ctx.pushes)?;
        let result = builder.tuple(&[updates, pushes])?;
        builder.select(result)
    })
    .expect("install info outcome")
}

#[bif(arity = 3)]
fn render_dynamics<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let Ok(view) = find(args) else {
        return reject(call);
    };
    let Ok(track) = args
        .with_term_ref(2, |term| {
            term.as_atom()
                .map_err(|_| ViewError::InvalidField)?
                .and_then(|a| match a.as_str() {
                    "true" => Some(true),
                    "false" => Some(false),
                    _ => None,
                })
                .ok_or(ViewError::InvalidField)
        })
        .unwrap_or(Err(ViewError::InvalidField))
    else {
        return reject(call);
    };
    let Ok(dynamics) = (view.render)(Payload::new(args, 1), track) else {
        return reject(call);
    };
    call.return_built(args, &[], |builder| {
        let values = dynamics
            .into_iter()
            .map(|text| match text {
                Some(text) => builder.binary(text.into_bytes()),
                None => builder.atom(atom("nil")),
            })
            .collect::<Result<Vec<_>, _>>()?;
        let result = list(builder, values)?;
        builder.select(result)
    })
    .expect("install rendered dynamics")
}
