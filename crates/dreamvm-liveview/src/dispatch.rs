//! Immutable view dispatch through the public lexical BIF surface.
use crate::{Assigns, EventOutcome, LiveEvent, LiveView, Payload, Value, ViewCtx, ViewError};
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
/// Immutable, erased callback table. Register through `register_live_view!`.
pub struct Registration {
    name: &'static str,
    template: fn() -> (&'static [&'static str], u64),
    mount: for<'a> fn(Payload<'a>, Payload<'a>, &mut ViewCtx<'_>) -> Result<Fields, ViewError>,
    event: EventCallback,
    info: for<'a> fn(&str, Payload<'a>, Payload<'a>, &mut ViewCtx<'_>) -> Result<Fields, ViewError>,
    render: RenderCallback,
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
        }
    }
}
fn updates(before: Fields, after: Fields) -> Fields {
    after
        .into_iter()
        .filter(|(key, value)| {
            !before
                .iter()
                .any(|(old_key, old_value)| key == old_key && value == old_value)
        })
        .collect()
}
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
