//! Structural Phoenix consumer with a genuine same-pid typed host exchange.
use dreamvm_liveview::prelude::*;
use dreamvm_native::prelude::*;
use dreamvm_native::process::ServiceStart;
use std::sync::Arc;
use std::time::Duration;

#[derive(Assigns, Encode, Decode, Clone)]
struct Detail {
    label: String,
}
impl ComponentAssigns for Detail {
    fn template() -> &'static Template<Self> {
        heex!(Detail, "<aside id=\"detail\">{@label}</aside>")
    }
}
#[derive(Assigns, Encode, Decode, Clone)]
struct Row {
    id: String,
    label: String,
    input_id: String,
    draft: String,
}
impl ComponentAssigns for Row {
    fn template() -> &'static Template<Self> {
        heex!(
            Row,
            "<li id={@id}><span>{@label}</span><input id={@input_id} name=\"row\" value={@draft}></li>"
        )
    }
}
#[derive(Assigns, Encode, Decode, Clone)]
struct Shape {
    x: SvgNumber,
    translation: Translate,
}
impl ComponentAssigns for Shape {
    fn template() -> &'static Template<Self> {
        heex_svg!(
            Self,
            "<g transform={@translation}><rect x={@x} y=\"0\" width=\"10\" height=\"10\"></rect></g>"
        )
    }
}
#[derive(Assigns, Encode, Decode, Clone)]
struct SvgRow {
    id: String,
    label: String,
    destination: InternalRoute,
}
impl ComponentAssigns for SvgRow {
    fn template() -> &'static Template<Self> {
        heex_svg!(
            Self,
            "<g id={@id}><a href={@destination}><title>{@label}</title><circle r=\"4\"></circle><text>{@label}</text></a></g>"
        )
    }
}
fn svg_rows(rows: &KeyedRows<Row>, label: &str) -> Result<KeyedRows<SvgRow>, ViewError> {
    KeyedRows::new(
        rows.rows()
            .iter()
            .map(|(key, row)| {
                Ok((
                    key.clone(),
                    SvgRow {
                        id: format!("svg-{}", row.id),
                        label: format!("{label}: {}", row.label),
                        destination: InternalRoute::parse("/structure?selected=diagram")?,
                    },
                ))
            })
            .collect::<Result<_, ViewError>>()?,
    )
}
#[derive(Assigns)]
struct FormLimits {
    count: String,
}
#[derive(Assigns)]
struct FormDraft {
    label: String,
    limits: FormLimits,
    note: Option<String>,
}
#[derive(Assigns)]
struct State {
    owner: String,
    disabled: bool,
    label: String,
    draft: String,
    route: String,
    opaque_destination: InternalRoute,
    opaque_value: String,
    opaque_fragment: String,
    detail: Option<Component<Detail>>,
    rows: KeyedRows<Row>,
    notice: i64,
    shape: Component<Shape>,
    svg_rows: KeyedRows<SvgRow>,
    view_box: ViewBox,
    nested_label: String,
    nested_count: i64,
    nested_note: String,
}
#[derive(LiveEvent)]
enum Event {
    Nested { draft: FormDraft },
    Toggle,
    Detail,
    Reorder,
    Insert,
    Delete,
    Edit { value: String },
    Host { value: String },
    Patch,
    Navigate,
    OpaquePatch { destination: String },
    OpaqueNavigate { destination: String },
}
#[derive(LiveEvent)]
enum Info {
    Tick,
}
#[derive(LiveEvent, Encode, Decode, Request)]
#[reply(HostReply)]
enum RequestMessage {
    Echo { label: String, owner: String },
}
#[derive(Assigns, Encode, Decode)]
struct HostReply {
    label: String,
}
#[derive(LiveEvent)]
enum Continue {
    Echoed,
}
struct Host;
impl HostProtocol for Host {
    type Request = RequestMessage;
    type Reply = HostReply;
    type Continuation = Continue;
    const SERVICES: &'static [HostService] = &[HostService::new(
        "tokenboard_structural_host",
        Duration::from_millis(500),
    )];
}
struct Service {
    prefix: Arc<str>,
}
impl TypedGenServer for Service {
    type Calls = HostEnvelope<RequestMessage>;
    type Cast = NoMessage;
    type Info = NoMessage;
}
impl HandleCall<HostEnvelope<RequestMessage>> for Service {
    fn handle_call(
        &mut self,
        request: HostEnvelope<RequestMessage>,
        _: &mut ServiceContext<'_>,
    ) -> TypedCallReply<HostReply, Self> {
        let RequestMessage::Echo { label, owner } = request.request;
        let label = if owner == request.subscriber.to_string() && label.len() <= 256 {
            format!("{}{}", self.prefix, label)
        } else {
            "invalid caller or label".into()
        };
        let reply = HostReply { label };
        // The producer admits native reply bytes before the service encodes them.
        if reply.write(&ProjectionBudget::default()).is_err() {
            return TypedCallReply::Reply(HostReply {
                label: "unavailable".into(),
            });
        }
        TypedCallReply::Reply(reply)
    }
}
pub(super) fn start(node: &Node) -> Result<(), Box<dyn std::error::Error>> {
    node.spawn_service_once_blocking(
        ServiceStart::typed(Service {
            prefix: Arc::from("host: "),
        })
        .registered(atom("tokenboard_structural_host")),
    )?;
    Ok(())
}
fn row(n: i64) -> (RowKey, Row) {
    (
        n.into(),
        Row {
            id: format!("row-{n}"),
            label: format!("row {n}"),
            input_id: format!("input-{n}"),
            draft: format!("draft {n}"),
        },
    )
}
struct Structural;
impl LiveView for Structural {
    const NAME: &'static str = "structural";
    type Assigns = State;
    type Event = Event;
    type Info = Info;
    type Host = Host;
    fn template() -> &'static Template<State> {
        heex!(
            State,
            r#"<section id="structure"><div id="structure-owner">{@owner}</div><button id="toggle" disabled={@disabled} phx-click="toggle">Toggle</button><button id="availability" phx-click="toggle">Availability</button><div id="label">{@label}</div><form id="form" phx-change="edit" phx-submit="host"><input id="draft" name="value" value={@draft}><button>Submit</button></form><div id="route">{@route}</div><a id="opaque-link" href={@opaque_destination}>Selected identity</a><form id="opaque-action" action={@opaque_destination}></form><pre id="opaque-value">{@opaque_value}</pre><span id="opaque-fragment">{@opaque_fragment}</span><form id="opaque-patch" phx-submit="opaque_patch"><input name="destination"><button>Patch identity</button></form><form id="opaque-navigate" phx-submit="opaque_navigate"><input name="destination"><button>Navigate identity</button></form>{@detail}<ul id="rows">{@rows}</ul><div id="notice">{@notice}</div><svg viewBox={@view_box}><title>{@label}</title>{@shape}<g id="svg-rows">{@svg_rows}</g></svg><form id="nested-form" phx-submit="nested"><label>Nested label <input id="nested-label" name="draft[label]" required="required" maxlength="256"></label><label>Nested count <input id="nested-count" name="draft[limits][count]" type="number" min="1" max="10" value="2" required="required"></label><label><input id="nested-note" type="checkbox" name="draft[note]" value="remember">Remember</label><button>Submit nested form</button></form><span id="nested-result">{@nested_label}</span><span id="nested-result-count">{@nested_count}</span><span id="nested-result-note">{@nested_note}</span><button phx-click="detail">Detail</button><button phx-click="reorder">Reorder</button><button phx-click="insert">Insert</button><button phx-click="delete">Delete</button><button phx-click="patch">Patch</button><button phx-click="navigate">Navigate</button></section>"#
        )
    }
    fn mount(
        _: Payload<'_>,
        _: Payload<'_>,
        connect: Payload<'_>,
        ctx: &ViewCtx<'_>,
    ) -> Result<ViewAction<Self>, ViewError> {
        let _replay = connect.get::<Option<String>>("replay", ctx.budget())?;
        if ctx.connected()
            && let Some(observer) = super::CONNECTED.get()
        {
            let _ = observer.try_send(ctx.pid().clone());
        }
        Ok(ViewAction::ready(State {
            owner: ctx.pid().to_string(),
            disabled: false,
            label: "<Rust & Phoenix>".into(),
            draft: "initial".into(),
            route: "/".into(),
            opaque_destination: InternalRoute::parse("/")?,
            opaque_value: String::new(),
            opaque_fragment: String::new(),
            detail: Some(Component::new(Detail {
                label: "detail & safe".into(),
            })),
            rows: KeyedRows::new(vec![row(1), row(2)])?,
            notice: 0,
            nested_label: String::new(),
            nested_count: 0,
            nested_note: "absent".into(),
            shape: Component::new(Shape {
                x: SvgNumber::new(3.5)?,
                translation: Translate {
                    x: SvgNumber::new(2.0)?,
                    y: SvgNumber::new(4.0)?,
                },
            }),
            svg_rows: svg_rows(&KeyedRows::new(vec![row(1), row(2)])?, "<Rust & Phoenix>")?,
            view_box: ViewBox {
                x: SvgNumber::new(0.0)?,
                y: SvgNumber::new(0.0)?,
                width: SvgNumber::new(100.0)?,
                height: SvgNumber::new(50.0)?,
            },
        }))
    }
    fn handle_event(
        event: Event,
        mut state: State,
        ctx: &ViewCtx<'_>,
    ) -> Result<ViewAction<Self>, ViewError> {
        if state.owner != ctx.pid().to_string() {
            return Err(ViewError::InvalidField);
        }
        match event {
            Event::Nested { draft } => {
                let count: i64 = draft
                    .limits
                    .count
                    .parse()
                    .map_err(|_| ViewError::InvalidField)?;
                if draft.label.len() > 256 || !(1..=10).contains(&count) {
                    return Err(ViewError::InvalidField);
                }
                state.nested_label = draft.label;
                state.nested_count = count;
                state.nested_note = draft.note.unwrap_or_else(|| "absent".into());
            }
            Event::Toggle => state.disabled = !state.disabled,
            Event::Detail => {
                state.detail = if state.detail.is_some() {
                    None
                } else {
                    Some(Component::new(Detail {
                        label: "detail & safe".into(),
                    }))
                }
            }
            Event::Reorder => {
                state.rows = KeyedRows::new(state.rows.rows().iter().cloned().rev().collect())?
            }
            Event::Insert => {
                let mut rows = state.rows.rows().to_vec();
                rows.insert(0, row(3));
                state.rows = KeyedRows::new(rows)?;
            }
            Event::Delete => {
                state.rows = KeyedRows::new(
                    state
                        .rows
                        .rows()
                        .iter()
                        .filter(|(key, _)| *key != RowKey::from(1))
                        .cloned()
                        .collect(),
                )?
            }
            Event::Edit { value } => {
                if value.len() > 256 {
                    return Err(ViewError::InvalidField);
                }
                state.draft = value;
            }
            Event::Host { value } => {
                if value.len() > 256 {
                    return Err(ViewError::InvalidField);
                }
                return Ok(ViewAction::host(
                    RequestMessage::Echo {
                        label: value,
                        owner: state.owner,
                    },
                    Continue::Echoed,
                ));
            }
            Event::Patch => {
                return Ok(ViewAction::Ready(ViewReady::new(state).push_patch(
                    InternalRoute::parse("/structure?tab=details")?,
                    false,
                )?));
            }
            Event::OpaquePatch { destination } => {
                return Ok(ViewAction::Ready(
                    ViewReady::new(state).push_patch(InternalRoute::parse(destination)?, false)?,
                ));
            }
            Event::OpaqueNavigate { destination } => {
                return Ok(ViewAction::Ready(
                    ViewReady::new(state)
                        .push_navigate(InternalRoute::parse(destination)?, false)?,
                ));
            }
            Event::Navigate => {
                return Ok(ViewAction::Ready(
                    ViewReady::new(state)
                        .push_navigate(InternalRoute::parse("/structure-next")?, false)?,
                ));
            }
        }
        state.svg_rows = svg_rows(&state.rows, &state.label)?;
        Ok(ViewAction::ready(state))
    }
    fn handle_params(
        params: Payload<'_>,
        uri: InternalRoute,
        mut state: State,
        ctx: &ViewCtx<'_>,
    ) -> Result<ViewAction<Self>, ViewError> {
        let identity = params.get::<Option<String>>("opaque\\key", ctx.budget())?;
        state.opaque_destination = if identity.is_some() {
            uri.clone()
        } else {
            InternalRoute::parse("/")?
        };
        state.opaque_value = identity.unwrap_or_default();
        state.opaque_fragment = uri
            .as_str()
            .split_once('#')
            .map(|(_, fragment)| fragment.to_owned())
            .unwrap_or_default();
        state.route = params
            .get::<Option<String>>("tab", ctx.budget())?
            .unwrap_or_else(|| "default".into());
        Ok(ViewAction::ready(state))
    }
    fn handle_info(
        Info::Tick: Info,
        mut state: State,
        ctx: &ViewCtx<'_>,
    ) -> Result<ViewAction<Self>, ViewError> {
        if state.owner != ctx.pid().to_string() {
            return Err(ViewError::InvalidField);
        }
        state.notice += 1;
        Ok(ViewAction::ready(state))
    }
    fn resume_host(
        Continue::Echoed: Continue,
        reply: Result<HostReply, HostError>,
        original: Option<State>,
        ctx: &ViewCtx<'_>,
    ) -> Result<ViewReady<State>, ViewError> {
        let mut state = original.ok_or(ViewError::InvalidField)?;
        if state.owner != ctx.pid().to_string() {
            return Err(ViewError::InvalidField);
        }
        state.label = reply.map_err(|_| ViewError::HostUnavailable)?.label;
        state.svg_rows = svg_rows(&state.rows, &state.label)?;
        Ok(ViewReady::new(state).reply(vec![("accepted".into(), true.into())]))
    }
}
register_live_view!(Structural);
