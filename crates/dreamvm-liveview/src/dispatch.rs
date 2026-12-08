//! `dreamvm_liveview` BIFs: scoped argument projection, callback dispatch, and
//! bounded Phoenix descriptors.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::OnceLock;

use crate::render::{ContentContext, DynamicValue as D, Prepared, admit_dynamics};
use crate::view::{
    FlashOp, Navigation, Step, StepFn, StepFuture, StreamInsert, StreamOp, admit_stream_name,
    insert_option_nodes,
};
use crate::{
    Assigns, Dynamic, EventOutcome, InternalRoute, LiveEvent, LiveView, LiveViewError, MountCtx,
    Payload, ProjectionBudget, RowKey, Value, ViewCtx, ViewError, ViewReady, ViewStep,
};
use dreamvm::__private::core_bif::dev_abi::{DevLiveViewCallback, LiveViewRouter, liveview_router};
use dreamvm::__private::core_bif::{
    BifErr, BifRet, BifVal, CoreBifEnv, CoreBifFn, CoreBifRegistration, PreparedReentrantBox,
    ReentrantBifEntry, ReentrantBifSchedule, ReentrantStartErr,
};
use dreamvm::__private::core_heap::region::OffHeapBinTable;
use dreamvm::__private::core_word::erly_bridge::local_raw_word_to_erly_pid;
use dreamvm::__private::core_word::{ATOM_FALSE, ATOM_TRUE, AtomTable, RawWord};
use dreamvm::__private::reentrant::{
    AsyncBifStartArgs, BifAsyncCtx, BifCallError, ReentrantLowerCallError as _, TypedBifOut,
    box_async_task, unreachable_reentrant_bif_stub,
};
use dreamvm::__private::{BifCtxSink, CachedAtomKey, TurnByteScratch};
use dreamvm::codec::raw::{TermSink, TurnDecoder};
use dreamvm::codec::{Decode, Encode, EncodeError};
use dreamvm::prelude::{Atom, Pid, atom};

static ATOM_NIL: CachedAtomKey = CachedAtomKey::new("nil");
static ATOM_READY: CachedAtomKey = CachedAtomKey::new("ready");
static ATOM_PATCH: CachedAtomKey = CachedAtomKey::new("patch");
static ATOM_NAVIGATE: CachedAtomKey = CachedAtomKey::new("navigate");
static ATOM_RENDERED: CachedAtomKey = CachedAtomKey::new("rendered");
static ATOM_ROWS: CachedAtomKey = CachedAtomKey::new("rows");
static ATOM_STATIC_ROWS: CachedAtomKey = CachedAtomKey::new("static_rows");
static ATOM_CLEAR: CachedAtomKey = CachedAtomKey::new("clear");
static ATOM_STREAM: CachedAtomKey = CachedAtomKey::new("stream");
static ATOM_INSERT: CachedAtomKey = CachedAtomKey::new("insert");
static ATOM_DELETE: CachedAtomKey = CachedAtomKey::new("delete");
static ATOM_AT: CachedAtomKey = CachedAtomKey::new("at");
static ATOM_LIMIT: CachedAtomKey = CachedAtomKey::new("limit");
static ATOM_UPDATE_ONLY: CachedAtomKey = CachedAtomKey::new("update_only");
static ATOM_RESET: CachedAtomKey = CachedAtomKey::new("reset");

pub const FLASH_PUT_NODES: usize = 4;
pub const FLASH_CLEAR_NODES: usize = 1;
pub const FLASH_CLEAR_KEY_NODES: usize = 2;

pub(crate) const STREAM_NODES: usize = 7;
pub(crate) const STREAM_ROW_NODES: usize = 4;
pub(crate) const STREAM_INSERT_NODES: usize = 8;
pub(crate) const STREAM_DELETE_NODES: usize = 5;

const RESERVED_ASSIGN_KEYS: &[&str] = &["flash", "live_action", "streams"];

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

/// Completed callback, encoded as
/// `{ready, Reply, Assigns, Pushes, Navigation, RenderGen, Flashes, Streams}`.
#[derive(Default)]
struct Action {
    reply: Reply,
    fields: Fields,
    pushes: Pushes,
    flash_ops: Vec<FlashOp>,
    navigation: Option<Navigation>,
    /// Generation of the code that produced `fields`, which alone knows how to
    /// render them. `None` (`nil`) when the callback left the assigns alone.
    render_gen: Option<u64>,
    streams: Vec<StreamOp>,
}

impl Encode for Action {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, EncodeError> {
        encode_action(sink, self)
    }
}

/// Callback after its arguments were projected. Owns everything it needs, so
/// no heap borrow is live while it runs.
struct Started {
    connected: bool,
    live_action: Option<String>,
    render_gen: u64,
    step: StartedStep,
}

enum StartedStep {
    /// The view declares no such message.
    Ignored,
    Ready(Action),
    Async(StepFn<Action>),
}

impl Started {
    async fn finish(self, bif: BifAsyncCtx<'_>) -> Result<Action, BifCallError> {
        let action = match self.step {
            StartedStep::Ignored => return Ok(Action::default()),
            StartedStep::Ready(action) => action,
            StartedStep::Async(step) => {
                let mut ctx = ViewCtx::new(bif, self.connected, self.live_action);
                step(&mut ctx).await.map_err(|err| match err {
                    LiveViewError::View(err) => BifCallError::Bif(view_err_to_bif_err(err)),
                    LiveViewError::Beam(err) => err,
                })?
            }
        };
        Ok(Action {
            render_gen: Some(self.render_gen),
            ..action
        })
    }
}

fn run_async<F>(step: F) -> StartedStep
where
    F: for<'ctx, 'inv> FnOnce(&'ctx mut ViewCtx<'inv>) -> StepFuture<'ctx, Action> + Send + 'static,
{
    StartedStep::Async(Box::new(step))
}

/// The caller's heap and argument words, lent for one synchronous projection.
#[derive(Clone, Copy)]
pub(crate) struct TurnArgs<'a> {
    pub(crate) spaces: [&'a [RawWord]; 4],
    pub(crate) overflow: &'a [RawWord],
    pub(crate) bins: &'a OffHeapBinTable,
    pub(crate) atoms: &'a AtomTable,
    args: &'a [RawWord],
}

impl<'a> TurnArgs<'a> {
    fn from_env(env: &'a CoreBifEnv<'_, '_, '_>, args: &'a [RawWord]) -> Self {
        let heap = &env.ctx.heap;
        let young_limit = heap.young_top.min(heap.young.len());
        Self {
            spaces: [
                heap.young.get(..young_limit).unwrap_or(&[]),
                heap.old,
                heap.effective_lit(),
                &[],
            ],
            overflow: heap
                .overflow
                .as_ref()
                .map_or(&[][..], |ov| ov.words.as_slice()),
            bins: heap.bins,
            atoms: env.atoms,
            args,
        }
    }

    fn arg(&self, index: usize) -> Result<RawWord, ViewError> {
        self.args
            .get(index)
            .copied()
            .ok_or(ViewError::ProjectionRefused)
    }

    #[inline(always)]
    fn payload(
        &self,
        index: usize,
        budget: &'a ProjectionBudget,
    ) -> Result<Payload<'a>, ViewError> {
        Ok(Payload::from_turn(self, self.arg(index)?, budget))
    }

    fn text(&self, index: usize, b: &ProjectionBudget) -> Result<String, ViewError> {
        self.with_text(index, b, |text| {
            let mut out = String::new();
            out.try_reserve(text.len())
                .map_err(|_| ViewError::AllocationRefused)?;
            out.push_str(text);
            Ok(out)
        })
    }

    fn with_text<R>(
        &self,
        index: usize,
        b: &ProjectionBudget,
        read: impl FnOnce(&str) -> Result<R, ViewError>,
    ) -> Result<R, ViewError> {
        b.nodes(1)?;
        Payload::from_turn(self, self.arg(index)?, b)
            .value_ref()
            .with_binary_bytes_bounded(b.limits.binary_bytes.min(b.remaining_bytes()), |bytes| {
                b.bytes(bytes.len())?;
                read(std::str::from_utf8(bytes).map_err(|_| ViewError::InvalidField)?)
            })?
            .ok_or(ViewError::InvalidField)?
    }

    fn boolean(&self, index: usize) -> Result<bool, ViewError> {
        match self.arg(index)?.as_atom() {
            Some(ATOM_TRUE) => Ok(true),
            Some(ATOM_FALSE) => Ok(false),
            _ => Err(ViewError::InvalidField),
        }
    }
}

fn raw_args<const N: usize>(args: &[BifVal<'_>]) -> Result<[RawWord; N], BifErr> {
    let args: &[BifVal<'_>; N] = args.try_into().map_err(|_| BifErr::BadArity)?;
    Ok(args.each_ref().map(|arg| arg.raw()))
}

type Callback = for<'a> fn(TurnArgs<'a>, &MountCtx<'a>) -> Result<StartedStep, ViewError>;

/// Immutable dispatch metadata. It retains compiled functions, never socket state.
#[derive(Clone, Copy)]
pub struct Registration {
    name: &'static str,
    template: fn() -> (&'static [&'static str], u64, bool, ContentContext),
    mount: Callback,
    event: Callback,
    info: Callback,
    params: Callback,
    render: fn(Payload<'_>, bool, &ProjectionBudget) -> Result<Vec<Dynamic>, ViewError>,
}

inventory::collect!(Registration);

impl Registration {
    /// Erase a typed view's immutable callbacks without retaining an instance.
    pub const fn of<V: LiveView>() -> Self {
        Self {
            name: V::NAME,
            template: || {
                let t = V::template();
                (t.statics, t.fingerprint, t.root, t.context)
            },
            mount: |turn, ctx| {
                let params = turn.payload(1, ctx.budget)?;
                let session = turn.payload(2, ctx.budget)?;
                let connect = turn.payload(3, ctx.budget)?;
                let step = V::mount(params, session, connect, ctx)?;
                finish_step(step, ctx.take_flash_ops(), ctx.discarded_flash_cost())
            },
            event: |turn, ctx| {
                let name = turn.text(1, ctx.budget)?;
                let payload = turn.payload(2, ctx.budget)?;
                let source = turn.payload(3, ctx.budget)?;
                let event = V::Event::decode(&name, payload, ctx.budget)?;
                let assigns = V::Assigns::decode(source, ctx.budget)?;
                Ok(run_async(move |ctx| {
                    Box::pin(async move {
                        let mut result = V::handle_event(event, assigns, ctx).await?;
                        let merge_discarded =
                            merge_and_fold_flash(&mut ctx.flash_ops, &mut result.effects.flash_ops);
                        let total = (
                            ctx.discarded_flash_cost.0
                                + merge_discarded.0
                                + result.effects.discarded_flash_cost.0,
                            ctx.discarded_flash_cost.1
                                + merge_discarded.1
                                + result.effects.discarded_flash_cost.1,
                        );
                        Ok(ready(result, true, total)?)
                    })
                }))
            },
            info: |turn, ctx| {
                let message = turn.payload(1, ctx.budget)?;
                let info = match message.assign::<V::Info>("__dreamvm_value__") {
                    Ok(info) => info,
                    Err(ViewError::UnknownEvent) => return Ok(StartedStep::Ignored),
                    Err(e) => return Err(e),
                };
                let assigns = V::Assigns::decode(turn.payload(2, ctx.budget)?, ctx.budget)?;
                Ok(run_async(move |ctx| {
                    Box::pin(async move {
                        let mut result = V::handle_info(info, assigns, ctx).await?;
                        let merge_discarded =
                            merge_and_fold_flash(&mut ctx.flash_ops, &mut result.effects.flash_ops);
                        let total = (
                            ctx.discarded_flash_cost.0
                                + merge_discarded.0
                                + result.effects.discarded_flash_cost.0,
                            ctx.discarded_flash_cost.1
                                + merge_discarded.1
                                + result.effects.discarded_flash_cost.1,
                        );
                        Ok(ready(result, false, total)?)
                    })
                }))
            },
            params: |turn, ctx| {
                let route = InternalRoute::parse(turn.text(2, ctx.budget)?)?;
                let assigns = V::Assigns::decode(turn.payload(3, ctx.budget)?, ctx.budget)?;
                let params = turn.payload(1, ctx.budget)?;
                let step = V::handle_params(params, route, assigns, ctx)?;
                finish_step(step, ctx.take_flash_ops(), ctx.discarded_flash_cost())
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
                        let changed = match (track, slot.stream) {
                            (false, _) => true,
                            (true, Some(_)) => source.stream_field_changed(slot.field)?,
                            (true, None) => source.changed(slot.field)?,
                        };
                        dynamics.push(if !changed {
                            Dynamic::unchanged()
                        } else {
                            match slot.stream {
                                Some(stream) => stream.prepare(slot.field, b)?,
                                None => (slot.project)(source, b)?,
                            }
                        });
                    }
                    Ok(dynamics)
                })
            },
        }
    }
}

pub(crate) fn flash_op_cost(op: &FlashOp) -> (usize, usize) {
    match op {
        FlashOp::Put(kind, msg) => (FLASH_PUT_NODES, kind.len() + msg.len()),
        FlashOp::ClearAll => (FLASH_CLEAR_NODES, 0),
        FlashOp::ClearKey(kind) => (FLASH_CLEAR_KEY_NODES, kind.len()),
    }
}

fn merge_and_fold_flash(
    ctx_flash: &mut Vec<FlashOp>,
    builder_flash: &mut Vec<FlashOp>,
) -> (usize, usize) {
    if !ctx_flash.is_empty() {
        let mut merged = std::mem::take(ctx_flash);
        merged.append(builder_flash);
        *builder_flash = merged;
    }
    let last_clear = builder_flash
        .iter()
        .rposition(|op| matches!(op, FlashOp::ClearAll));
    if let Some(pos) = last_clear {
        let mut discarded_nodes = 0usize;
        let mut discarded_bytes = 0usize;
        for op in &builder_flash[..pos] {
            let (n, b) = flash_op_cost(op);
            discarded_nodes += n;
            discarded_bytes += b;
        }
        let tail: Vec<FlashOp> = builder_flash.drain(pos..).collect();
        *builder_flash = tail;
        (discarded_nodes, discarded_bytes)
    } else {
        (0, 0)
    }
}

fn finish_step<A: Assigns + Send>(
    step: ViewStep<A>,
    mut ctx_flash: Vec<FlashOp>,
    ctx_discarded: (usize, usize),
) -> Result<StartedStep, ViewError> {
    Ok(match step.0 {
        Step::Ready(result) => {
            let mut result = *result;
            let merge_discarded =
                merge_and_fold_flash(&mut ctx_flash, &mut result.effects.flash_ops);
            let total = (
                ctx_discarded.0 + merge_discarded.0 + result.effects.discarded_flash_cost.0,
                ctx_discarded.1 + merge_discarded.1 + result.effects.discarded_flash_cost.1,
            );
            StartedStep::Ready(ready(result, false, total)?)
        }
        Step::Async(step) => run_async(move |ctx| {
            Box::pin(async move {
                ctx.flash_ops = ctx_flash;
                ctx.discarded_flash_cost.0 += ctx_discarded.0;
                ctx.discarded_flash_cost.1 += ctx_discarded.1;
                let mut result = step(ctx).await?;
                let merge_discarded =
                    merge_and_fold_flash(&mut ctx.flash_ops, &mut result.effects.flash_ops);
                let total = (
                    ctx.discarded_flash_cost.0
                        + merge_discarded.0
                        + result.effects.discarded_flash_cost.0,
                    ctx.discarded_flash_cost.1
                        + merge_discarded.1
                        + result.effects.discarded_flash_cost.1,
                );
                Ok(ready(result, false, total)?)
            })
        }),
    })
}

fn ready<A: Assigns>(
    result: ViewReady<A>,
    event: bool,
    discarded_flash: (usize, usize),
) -> Result<Action, ViewError> {
    let b = ProjectionBudget::default();
    if discarded_flash.0 > 0 {
        b.nodes(discarded_flash.0)?;
    }
    if discarded_flash.1 > 0 {
        b.bytes(discarded_flash.1)?;
    }
    b.nodes(8)?;
    let mut fields = result.assigns.fields(&b)?;
    fields.retain(|(key, _)| !RESERVED_ASSIGN_KEYS.contains(key));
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
    for op in &result.effects.flash_ops {
        match op {
            FlashOp::Put(kind, msg) => {
                b.nodes(FLASH_PUT_NODES)?;
                admit_text(kind, &b)?;
                admit_text(msg, &b)?;
            }
            FlashOp::ClearAll => {
                b.nodes(FLASH_CLEAR_NODES)?;
            }
            FlashOp::ClearKey(kind) => {
                b.nodes(FLASH_CLEAR_KEY_NODES)?;
                admit_text(kind, &b)?;
            }
        }
    }
    for op in &result.effects.streams {
        admit_stream_op(op, &b)?;
    }
    if let Some(ref navigation) = result.effects.navigation {
        let route = match navigation {
            Navigation::Patch(route, _) | Navigation::Navigate(route, _) => route,
        };
        admit_text(route.as_str(), &b)?;
        b.nodes(3)?;
    }
    Ok(Action {
        reply,
        fields,
        pushes: result.effects.pushes,
        flash_ops: result.effects.flash_ops,
        navigation: result.effects.navigation,
        render_gen: None,
        streams: result.effects.streams,
    })
}

fn admit_stream_op(op: &StreamOp, b: &ProjectionBudget) -> Result<(), ViewError> {
    match op {
        StreamOp::Stream {
            name,
            rows,
            insert,
            reset,
            ..
        } => {
            b.nodes(STREAM_NODES + insert_option_nodes(*insert, *reset))?;
            admit_stream_name(name, b)?;
            if rows.len() > b.row_limit() {
                return Err(ViewError::LimitExceeded);
            }
            for (dom_id, row) in rows {
                b.nodes(STREAM_ROW_NODES)?;
                admit_text(dom_id, b)?;
                admit_dynamics(row, b)?;
            }
            Ok(())
        }
        StreamOp::Insert {
            name,
            dom_id,
            row,
            insert,
            ..
        } => {
            b.nodes(STREAM_INSERT_NODES + insert_option_nodes(*insert, false))?;
            admit_stream_name(name, b)?;
            admit_text(dom_id, b)?;
            b.nested(|| admit_dynamics(row, b))
        }
        StreamOp::Delete { name, dom_id } => {
            b.nodes(STREAM_DELETE_NODES)?;
            admit_stream_name(name, b)?;
            admit_text(dom_id, b)
        }
    }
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

fn find(turn: &TurnArgs<'_>, b: &ProjectionBudget) -> Result<&'static Registration, ViewError> {
    turn.with_text(0, b, |key| {
        view_index()
            .get(key)
            .copied()
            .flatten()
            .ok_or(ViewError::UnknownView)
    })
}

fn extract_live_action(
    turn: &TurnArgs<'_>,
    assigns_index: usize,
    budget: &ProjectionBudget,
) -> Result<Option<String>, ViewError> {
    let payload = turn.payload(assigns_index, budget)?;
    let val = payload
        .value_ref()
        .with_atom_map_value_budgeted(&atom("live_action"), &budget.lookups, |v| {
            match v.as_atom()? {
                Some(a) if a.as_str() == "nil" => Ok(None),
                Some(a) => {
                    let name = a.as_str();
                    budget.bytes(name.len())?;
                    Ok(Some(name.to_owned()))
                }
                None => Ok(None),
            }
        })?
        .unwrap_or(Ok(None))?;
    Ok(val)
}

/// Projects `callback`'s arguments under one input budget.
fn start_view(
    callback: DevLiveViewCallback,
    render_gen: u64,
    view: &Registration,
    turn: TurnArgs<'_>,
    pid: &Pid,
    budget: &ProjectionBudget,
) -> Result<Started, ViewError> {
    let (run, connected, live_action, host_assigns_index) = match callback {
        DevLiveViewCallback::Mount => {
            let connected = turn.boolean(5)?;
            let live_action = extract_live_action(&turn, 4, budget)?;
            (view.mount, connected, live_action, Some(4usize))
        }
        DevLiveViewCallback::HandleEvent => {
            let live_action = extract_live_action(&turn, 3, budget)?;
            (view.event, true, live_action, None)
        }
        DevLiveViewCallback::HandleInfo => {
            let live_action = extract_live_action(&turn, 2, budget)?;
            (view.info, true, live_action, None)
        }
        DevLiveViewCallback::HandleParams => {
            let connected = turn.boolean(4)?;
            let live_action = extract_live_action(&turn, 3, budget)?;
            (view.params, connected, live_action, Some(3usize))
        }
    };
    let host_assigns = if let Some(idx) = host_assigns_index {
        let raw = turn.arg(idx)?;
        Some(crate::MapValueRef {
            spaces: turn.spaces,
            overflow: turn.overflow,
            bins: turn.bins,
            atoms: turn.atoms,
            raw,
        })
    } else {
        None
    };
    let ctx = MountCtx {
        pid,
        connected,
        live_action: live_action.clone(),
        budget,
        flash_ops: std::cell::RefCell::new(Vec::new()),
        discarded_flash_cost: std::cell::Cell::new((0, 0)),
        host_assigns,
    };
    Ok(Started {
        connected,
        live_action,
        render_gen,
        step: run(turn, &ctx)?,
    })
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

fn encode_value<S: TermSink>(sink: &mut S, v: &Value) -> Result<RawWord, EncodeError> {
    match v {
        Value::Integer(n) => sink.write_i64(*n),
        Value::Unsigned(n) => sink.write_u64(*n),
        Value::Float(n) => sink.write_f64(*n),
        Value::Text(s) => sink.write_binary(s.as_bytes()),
        Value::Bool(b) => Ok(RawWord::atom(if *b { ATOM_TRUE } else { ATOM_FALSE })),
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
            for val in values.iter().rev() {
                let head = encode_value(sink, val)?;
                tail = sink.write_cons(head, tail)?;
            }
            Ok(tail)
        }
    }
}

fn encode_fields<S: TermSink>(
    sink: &mut S,
    fields: &[(&'static str, Value)],
) -> Result<RawWord, EncodeError> {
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
    pairs: &[(String, Value)],
) -> Result<RawWord, EncodeError> {
    let mut tail = RawWord::nil();
    for (key, v) in pairs.iter().rev() {
        let kw = sink.write_binary(key.as_bytes())?;
        let vw = encode_value(sink, v)?;
        let tup = sink.write_tuple(&[kw, vw])?;
        tail = sink.write_cons(tup, tail)?;
    }
    Ok(tail)
}

fn encode_action<S: TermSink>(sink: &mut S, action: &Action) -> Result<RawWord, EncodeError> {
    let tag = sink.intern_cached_atom(&ATOM_READY)?;
    let reply = match &action.reply {
        Some(pairs) => encode_pairs(sink, pairs)?,
        None => sink.intern_cached_atom(&ATOM_NIL)?,
    };
    let fields = encode_fields(sink, &action.fields)?;
    let mut pushes = RawWord::nil();
    for (name, payload) in action.pushes.iter().rev() {
        let name = sink.write_binary(name.as_bytes())?;
        let payload = encode_pairs(sink, payload)?;
        let push = sink.write_tuple(&[name, payload])?;
        pushes = sink.write_cons(push, pushes)?;
    }
    let navigation = match &action.navigation {
        None => sink.intern_cached_atom(&ATOM_NIL)?,
        Some(navigation) => {
            let (kind_key, to, replace) = match navigation {
                Navigation::Patch(to, replace) => (&ATOM_PATCH, to, *replace),
                Navigation::Navigate(to, replace) => (&ATOM_NAVIGATE, to, *replace),
            };
            let kind = sink.intern_cached_atom(kind_key)?;
            let to = sink.write_binary(to.as_str().as_bytes())?;
            let replace = RawWord::atom(if replace { ATOM_TRUE } else { ATOM_FALSE });
            sink.write_tuple(&[kind, to, replace])?
        }
    };
    let render_gen = match action.render_gen {
        Some(render_gen) => sink.write_u64(render_gen)?,
        None => sink.intern_cached_atom(&ATOM_NIL)?,
    };
    let mut flashes = RawWord::nil();
    for op in action.flash_ops.iter().rev() {
        let item = match op {
            FlashOp::Put(kind, msg) => {
                let kw = sink.write_binary(kind.as_bytes())?;
                let mw = sink.write_binary(msg.as_bytes())?;
                sink.write_tuple(&[kw, mw])?
            }
            FlashOp::ClearAll => sink.intern_cached_atom(&ATOM_CLEAR)?,
            FlashOp::ClearKey(kind) => {
                let clear = sink.intern_cached_atom(&ATOM_CLEAR)?;
                let kw = sink.write_binary(kind.as_bytes())?;
                sink.write_tuple(&[clear, kw])?
            }
        };
        flashes = sink.write_cons(item, flashes)?;
    }
    let mut streams = RawWord::nil();
    for op in action.streams.iter().rev() {
        let item = encode_stream_op(sink, op)?;
        streams = sink.write_cons(item, streams)?;
    }
    sink.write_tuple(&[
        tag, reply, fields, pushes, navigation, render_gen, flashes, streams,
    ])
}

fn encode_stream_op<S: TermSink>(sink: &mut S, op: &StreamOp) -> Result<RawWord, EncodeError> {
    match op {
        StreamOp::Stream {
            name,
            fingerprint,
            rows,
            insert,
            reset,
        } => {
            let tag = sink.intern_cached_atom(&ATOM_STREAM)?;
            let name = intern_static_key(sink, name)?;
            let fingerprint = sink.write_i64(*fingerprint as i64)?;
            let mut rows_tail = RawWord::nil();
            for (dom_id, row) in rows.iter().rev() {
                let dom_id = sink.write_binary(dom_id.as_bytes())?;
                let row = encode_dynamics_ref(sink, row)?;
                let pair = sink.write_tuple(&[dom_id, row])?;
                rows_tail = sink.write_cons(pair, rows_tail)?;
            }
            let options = encode_insert_options(sink, *insert, *reset)?;
            sink.write_tuple(&[tag, name, fingerprint, rows_tail, options])
        }
        StreamOp::Insert {
            name,
            fingerprint,
            dom_id,
            row,
            insert,
        } => {
            let tag = sink.intern_cached_atom(&ATOM_INSERT)?;
            let name = intern_static_key(sink, name)?;
            let fingerprint = sink.write_i64(*fingerprint as i64)?;
            let dom_id = sink.write_binary(dom_id.as_bytes())?;
            let row = encode_dynamics_ref(sink, row)?;
            let options = encode_insert_options(sink, *insert, false)?;
            sink.write_tuple(&[tag, name, fingerprint, dom_id, row, options])
        }
        StreamOp::Delete { name, dom_id } => {
            let tag = sink.intern_cached_atom(&ATOM_DELETE)?;
            let name = intern_static_key(sink, name)?;
            let dom_id = sink.write_binary(dom_id.as_bytes())?;
            sink.write_tuple(&[tag, name, dom_id])
        }
    }
}

fn encode_insert_options<S: TermSink>(
    sink: &mut S,
    insert: StreamInsert,
    reset: bool,
) -> Result<RawWord, EncodeError> {
    let mut options = RawWord::nil();
    let mut option = |sink: &mut S, key: &CachedAtomKey, value: RawWord| {
        let key = sink.intern_cached_atom(key)?;
        let pair = sink.write_tuple(&[key, value])?;
        options = sink.write_cons(pair, options)?;
        Ok::<_, EncodeError>(())
    };
    if reset {
        option(sink, &ATOM_RESET, RawWord::atom(ATOM_TRUE))?;
    }
    if insert.update_only {
        option(sink, &ATOM_UPDATE_ONLY, RawWord::atom(ATOM_TRUE))?;
    }
    if let Some(limit) = insert.limit {
        let limit = sink.write_i64(limit)?;
        option(sink, &ATOM_LIMIT, limit)?;
    }
    if insert.at != -1 {
        let at = sink.write_i64(insert.at)?;
        option(sink, &ATOM_AT, at)?;
    }
    Ok(options)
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

fn encode_dynamics_ref<S: TermSink>(
    sink: &mut S,
    values: &[Dynamic],
) -> Result<RawWord, EncodeError> {
    let mut tail = RawWord::nil();
    for v in values.iter().rev() {
        let head = encode_dynamic_ref(sink, v)?;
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
                let snapshot = encode_value(sink, &snapshot)?;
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
        D::Stream(stream) => {
            let tag = sink.intern_cached_atom(&ATOM_STREAM)?;
            let name = intern_static_key(sink, stream.name)?;
            let statics = encode_statics(sink, stream.statics)?;
            let fingerprint = sink.write_i64(stream.fingerprint as i64)?;
            let id_slot = sink.write_i64(stream.id_slot as i64)?;
            sink.write_tuple(&[tag, name, statics, fingerprint, id_slot])
        }
    }
}

fn encode_dynamic_ref<S: TermSink>(sink: &mut S, v: &Dynamic) -> Result<RawWord, EncodeError> {
    match &v.0 {
        D::Unchanged => sink.intern_cached_atom(&ATOM_NIL),
        D::Empty => sink.write_binary(&[]),
        D::InlineAscii { buf, len } => sink.write_binary(&buf[..usize::from(*len)]),
        D::Text(s) => sink.write_binary(s.as_bytes()),
        D::Rendered(p) => {
            let tag = sink.intern_cached_atom(&ATOM_RENDERED)?;
            let statics = encode_statics(sink, p.statics)?;
            let fingerprint = sink.write_i64(p.fingerprint as i64)?;
            let root = RawWord::atom(if p.root { ATOM_TRUE } else { ATOM_FALSE });
            let dynamics = encode_dynamics_ref(sink, &p.dynamics)?;
            sink.write_tuple(&[tag, statics, fingerprint, root, dynamics])
        }
        D::Rows(rows) => {
            let tag = sink.intern_cached_atom(&ATOM_ROWS)?;
            let statics = encode_statics(sink, rows.statics)?;
            let fingerprint = sink.write_i64(rows.fingerprint as i64)?;
            let mut entries_tail = RawWord::nil();
            for (key, snapshot, dyns) in rows.entries.iter().rev() {
                let key = match key {
                    RowKey::Integer(v) => sink.write_i64(*v)?,
                    RowKey::Text(v) => sink.write_binary(v.as_bytes())?,
                };
                let snapshot = encode_value(sink, snapshot)?;
                let dyns = encode_dynamics_ref(sink, dyns)?;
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
            for dyns in rows.rows.iter().rev() {
                let dyns = encode_dynamics_ref(sink, dyns)?;
                rows_tail = sink.write_cons(dyns, rows_tail)?;
            }
            sink.write_tuple(&[tag, statics, fingerprint, rows_tail])
        }
        D::Stream(stream) => {
            let tag = sink.intern_cached_atom(&ATOM_STREAM)?;
            let name = intern_static_key(sink, stream.name)?;
            let statics = encode_statics(sink, stream.statics)?;
            let fingerprint = sink.write_i64(stream.fingerprint as i64)?;
            let id_slot = sink.write_i64(stream.id_slot as i64)?;
            sink.write_tuple(&[tag, name, statics, fingerprint, id_slot])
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
        | EncodeError::MapDuplicateKey
        | EncodeError::JsonEncode => BifErr::BadArg,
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
        | ViewError::MultipleNavigation => BifErr::BadArg,
    }
}

// ============================================================================
// `dreamvm_liveview` BIFs called by the shipped Phoenix adapter
// ============================================================================

/// `RenderGen` of a view compiled into this executable.
const LINKED_RENDER_GEN: u64 = 0;

fn is_linked_gen(render_gen: RawWord) -> bool {
    render_gen == RawWord::small(LINKED_RENDER_GEN as i64)
}

fn template_header<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    view: &Registration,
    budget: &ProjectionBudget,
) -> BifRet<'call> {
    let (segments, fingerprint, root, context) = (view.template)();
    if context != ContentContext::Html {
        return BifRet::err(BifErr::BadArg);
    }
    if let Err(err) = crate::render::metadata(segments, budget) {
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

/// `dreamvm_liveview:template/1` returns the newest code's
/// `{Statics, Fingerprint, Root}`.
///
/// stability: internal
fn cbif_liveview_template<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let raw = match raw_args::<1>(args) {
        Ok(raw) => raw,
        Err(err) => return BifRet::err(err),
    };
    let budget = ProjectionBudget::default();
    match find(&TurnArgs::from_env(env, &raw), &budget) {
        Ok(view) => template_header(env, view, &budget),
        Err(ViewError::UnknownView) => leaf_bif(env, args, |router| router.template),
        Err(err) => BifRet::err(view_err_to_bif_err(err)),
    }
}

/// `dreamvm_liveview:template_paired/2` returns the `{Statics, Fingerprint,
/// Root}` of the code whose callback returned `RenderGen`.
///
/// stability: internal
fn cbif_liveview_template_paired<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let raw = match raw_args::<2>(args) {
        Ok(raw) => raw,
        Err(err) => return BifRet::err(err),
    };
    if !is_linked_gen(raw[1]) {
        return leaf_bif(env, args, |router| router.template_paired);
    }
    let budget = ProjectionBudget::default();
    match find(&TurnArgs::from_env(env, &raw), &budget) {
        Ok(view) => template_header(env, view, &budget),
        Err(err) => BifRet::err(view_err_to_bif_err(err)),
    }
}

/// Calls the host router for a view this executable does not link.
fn leaf_bif<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
    bif: impl FnOnce(&LiveViewRouter) -> CoreBifFn,
) -> BifRet<'call> {
    match liveview_router(env) {
        Some(router) => bif(router)(env, args),
        None => BifRet::err(view_err_to_bif_err(ViewError::UnknownView)),
    }
}

fn render_view<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    view: &Registration,
    raw: &[RawWord],
    budget: &ProjectionBudget,
) -> BifRet<'call> {
    let values = {
        let turn = TurnArgs::from_env(env, raw);
        turn.boolean(2)
            .and_then(|track| (view.render)(turn.payload(1, budget)?, track, budget))
    };
    let values = match values {
        Ok(values) => values,
        Err(err) => return BifRet::err(view_err_to_bif_err(err)),
    };
    let mut sink = BifCtxSink::new(env.ctx, env.atoms);
    match encode_dynamics(&mut sink, values) {
        Ok(raw) => BifRet::ok(BifVal::from_raw_unchecked_call(raw)),
        Err(err) => BifRet::err(encode_err_to_bif_err(err)),
    }
}

/// `dreamvm_liveview:render_dynamics/3` renders with the newest code.
///
/// stability: internal
fn cbif_liveview_render_dynamics<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let raw = match raw_args::<3>(args) {
        Ok(raw) => raw,
        Err(err) => return BifRet::err(err),
    };
    let budget = ProjectionBudget::default();
    match find(&TurnArgs::from_env(env, &raw), &budget) {
        Ok(view) => render_view(env, view, &raw, &budget),
        Err(ViewError::UnknownView) => leaf_bif(env, args, |router| router.render_dynamics),
        Err(err) => BifRet::err(view_err_to_bif_err(err)),
    }
}

/// `dreamvm_liveview:render_dynamics_paired/4` renders with the code whose
/// callback returned `RenderGen`.
///
/// stability: internal
fn cbif_liveview_render_dynamics_paired<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let raw = match raw_args::<4>(args) {
        Ok(raw) => raw,
        Err(err) => return BifRet::err(err),
    };
    if !is_linked_gen(raw[3]) {
        return leaf_bif(env, args, |router| router.render_dynamics_paired);
    }
    let budget = ProjectionBudget::default();
    match find(&TurnArgs::from_env(env, &raw), &budget) {
        Ok(view) => render_view(env, view, &raw[..3], &budget),
        Err(err) => BifRet::err(view_err_to_bif_err(err)),
    }
}

/// Starts `DevLiveViewCallback::ALL[CALLBACK]` on the calling Phoenix process.
///
/// stability: internal
fn start_linked<'ctx, 'call, 'vm, const CALLBACK: usize>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
    caller: RawWord,
    _dylib_gen: u32,
    _dev_entry_id: u64,
) -> Result<PreparedReentrantBox, ReentrantStartErr> {
    let callback = DevLiveViewCallback::ALL[CALLBACK];
    if args.len() != callback.name_arity().1 as usize {
        return Err(ReentrantStartErr::Fast(BifErr::BadArity));
    }
    let mut raw = [RawWord::NIL; 6];
    for (word, arg) in raw.iter_mut().zip(args) {
        *word = arg.raw();
    }
    let budget = ProjectionBudget::default();
    let found = {
        let turn = TurnArgs::from_env(env, &raw[..args.len()]);
        match find(&turn, &budget) {
            Ok(view) => Some(start_view(
                callback,
                LINKED_RENDER_GEN,
                view,
                turn,
                &caller_pid(env),
                &budget,
            )),
            Err(ViewError::UnknownView) => None,
            Err(err) => Some(Err(err)),
        }
    };
    let Some(started) = found else {
        let router = liveview_router(env).ok_or(start_err(ViewError::UnknownView))?;
        return (router.start)(callback, env, args, caller);
    };
    let started = started.map_err(start_err)?;
    Ok(box_async_task(move |start: AsyncBifStartArgs| {
        Box::pin(async move {
            let (atoms, resources) = (start.atoms(), start.resources());
            let result = {
                let mut brand = ();
                started
                    .finish(BifAsyncCtx::new_branded(start, &mut brand))
                    .await
            };
            (&&TypedBifOut::new(result)).lower_reentrant_bif_ret(&atoms, &resources, None)
        })
    }))
}

const fn start_err(err: ViewError) -> ReentrantStartErr {
    ReentrantStartErr::Fast(view_err_to_bif_err(err))
}

/// `register_bif!(kind, implementation, module, function, arity)`, the argument
/// order `cargo xtask surface-inventory` reads. A `callback` runs on the calling
/// process and may await; a `direct` implementation returns immediately.
macro_rules! register_bif {
    (direct, $func:expr, $module:literal, $function:literal, $arity:literal) => {
        register_bif!(@submit $module, $function, $arity, $func, None::<ReentrantBifEntry>);
    };
    (callback, $start:expr, $module:literal, $function:literal, $arity:literal) => {
        register_bif!(
            @submit
            $module,
            $function,
            $arity,
            unreachable_reentrant_bif_stub,
            Some(ReentrantBifEntry {
                schedule: ReentrantBifSchedule::Async,
                start: $start,
                error_info_module: None,
                dev_entry_id: 0,
            })
        );
    };
    (@submit $module:literal, $function:literal, $arity:literal, $func:expr, $start:expr) => {
        inventory::submit! {
            CoreBifRegistration {
                module: $module,
                function: $function,
                arity: $arity,
                base_cost: 1,
                capability: None,
                is_public: true,
                wants_process: $start.is_some(),
                func: $func,
                reentrant: $start,
                native_impl: env!("CARGO_PKG_NAME"),
                origin: module_path!(),
            }
        }
    };
}

register_bif!(
    direct,
    cbif_liveview_template,
    "dreamvm_liveview",
    "template",
    1
);
register_bif!(
    direct,
    cbif_liveview_template_paired,
    "dreamvm_liveview",
    "template_paired",
    2
);
register_bif!(
    direct,
    cbif_liveview_render_dynamics,
    "dreamvm_liveview",
    "render_dynamics",
    3
);
register_bif!(
    direct,
    cbif_liveview_render_dynamics_paired,
    "dreamvm_liveview",
    "render_dynamics_paired",
    4
);
register_bif!(callback, start_linked::<0>, "dreamvm_liveview", "mount", 6);
register_bif!(
    callback,
    start_linked::<1>,
    "dreamvm_liveview",
    "handle_event",
    4
);
register_bif!(
    callback,
    start_linked::<2>,
    "dreamvm_liveview",
    "handle_info",
    3
);
register_bif!(
    callback,
    start_linked::<3>,
    "dreamvm_liveview",
    "handle_params",
    5
);

/// Entry points the host calls when this crate is hot-reloaded as part of a
/// leaf library.
#[allow(unexpected_cfgs)]
mod leaf {
    #[cfg(all(
        unix,
        dreamvm_dev_reload,
        any(debug_assertions, dreamvm_force_dev_reload)
    ))]
    mod entries {

        use super::super::*;
        use dreamvm::__private::core_bif::dev_abi::{
            DevLiveViewProvider, DevLiveViewProviderFactory,
        };
        use dreamvm::__private::host_runtime::dev_reload::{
            DevScopedArgDecoder, DevScopedAsyncEntry, make_scoped_async_reg,
        };
        use dreamvm::__private::reentrant::dev_leaf::{
            DevLeafAsyncFactory, DevLeafAsyncStartArgs, DevLeafBifMeta, box_dev_leaf_async,
            dev_leaf_lower_outcome,
        };

        struct ScopedCallback<const CALLBACK: usize>;

        impl<const CALLBACK: usize> DevScopedAsyncEntry for ScopedCallback<CALLBACK> {
            /// The host appends the `RenderGen` it selected.
            const ARITY: usize = DevLiveViewCallback::ALL[CALLBACK].name_arity().1 as usize + 1;

            fn start(
                dec: &DevScopedArgDecoder<'_>,
            ) -> Result<DevLeafAsyncFactory, ReentrantStartErr> {
                let started = dec
                    .with_turn_args(|lent| {
                        let (args, render_gen) = lent
                            .args
                            .split_last()
                            .and_then(|(last, args)| {
                                Some((args, u64::try_from(last.as_small()?).ok()?))
                            })
                            .ok_or(ViewError::ProjectionRefused)?;
                        let turn = TurnArgs {
                            spaces: lent.spaces,
                            overflow: lent.overflow,
                            bins: lent.bins,
                            atoms: lent.atoms,
                            args,
                        };
                        let budget = ProjectionBudget::default();
                        let view = find(&turn, &budget)?;
                        let callback = DevLiveViewCallback::ALL[CALLBACK];
                        start_view(callback, render_gen, view, turn, dec.caller_pid(), &budget)
                    })
                    .map_err(start_err)?;
                Ok(box_dev_leaf_async(move |start: DevLeafAsyncStartArgs| {
                    Box::pin(async move {
                        let result = {
                            let mut brand = ();
                            started
                                .finish(BifAsyncCtx::new_dev_leaf_branded(start, &mut brand))
                                .await
                        };
                        dev_leaf_lower_outcome(move |atoms, resources| {
                            (&&TypedBifOut::new(result))
                                .lower_reentrant_bif_ret(atoms, resources, None)
                        })
                    })
                }))
            }
        }

        const fn meta(callback: DevLiveViewCallback) -> DevLeafBifMeta {
            let (function, arity) = callback.name_arity();
            DevLeafBifMeta {
                module: "dreamvm_liveview",
                function,
                arity,
                base_cost: 1,
                is_public: true,
                error_info_module: None,
                native_impl: env!("CARGO_PKG_NAME"),
                origin: module_path!(),
            }
        }

        inventory::submit! {
            DevLiveViewProviderFactory {
                build: || {
                    let [mount, event, info, params] = DevLiveViewCallback::ALL.map(meta);
                    DevLiveViewProvider {
                        template: cbif_liveview_template,
                        render_dynamics: cbif_liveview_render_dynamics,
                        lifecycle: [
                            make_scoped_async_reg::<ScopedCallback<0>>(mount),
                            make_scoped_async_reg::<ScopedCallback<1>>(event),
                            make_scoped_async_reg::<ScopedCallback<2>>(info),
                            make_scoped_async_reg::<ScopedCallback<3>>(params),
                        ],
                    }
                },
            }
        }
    }
}

#[cfg(test)]
#[path = "../tests/streams/budget.rs"]
mod stream_budget_tests;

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
                let err = encode_value(&mut sink, &Value::Atom(OVERLONG_ATOM))
                    .expect_err("256-character atom name must fail encoding");
                assert_eq!(err, EncodeError::AtomTooLong);
                assert_eq!(encode_err_to_bif_err(err), BifErr::BadArg);

                let nan_err = encode_value(&mut sink, &Value::Float(f64::NAN))
                    .expect_err("NaN float must fail encoding");
                assert_eq!(nan_err, EncodeError::NonFiniteFloat);
                assert_eq!(encode_err_to_bif_err(nan_err), BifErr::BadArg);
            })
            .expect("with_bif_ctx");
    }
}
