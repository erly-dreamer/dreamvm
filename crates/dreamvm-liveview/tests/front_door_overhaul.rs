//! End-to-end tests for ergonomic `Field` primitives, `#[derive(Field)]`,
//! `Display` / `Error` impls, `ViewReady::reply`, SSR `KeyedRows` fast path,
//! and the shipped `DreamVM.LiveView` / `DreamVM.LiveView.Adapter` BEAM modules.
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::error::Error;
use std::time::Duration;

use dreamvm::bif::BifCallError;
use dreamvm::imports::{ImportError, beam_module};
use dreamvm::prelude::*;
use dreamvm_liveview::adapter::{ADAPTER_BEAM, ADAPTER_EX, LIVEVIEW_BEAM};
use dreamvm_liveview::prelude::*;
use dreamvm_liveview::{ListVisitError, RenderField};

const TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Assigns, Encode, Decode, Clone, Debug, PartialEq)]
struct MetricsRow {
    id: String,
    index: usize,
    retries: u32,
    score: f64,
    x: u16,
    width: f64,
}

impl ComponentAssigns for MetricsRow {
    fn template() -> &'static Template<Self> {
        heex!(
            MetricsRow,
            r#"<tr id={@id} data-index={@index} data-retries={@retries}><td>{@score}</td><td><svg viewBox="0 0 100 10"><rect x={@x} y="0" width={@width} height="10"/></svg></td></tr>"#
        )
    }
}

#[derive(Assigns, Encode, Decode, Clone, Debug, PartialEq)]
struct PrimitiveAssigns {
    small_i8: i8,
    small_i16: i16,
    mid_i32: i32,
    big_i64: i64,
    arch_isize: isize,
    small_u8: u8,
    small_u16: u16,
    mid_u32: u32,
    big_u64: u64,
    arch_usize: usize,
    ratio: f64,
    tags: Vec<String>,
    counts: Vec<u32>,
    rows: KeyedRows<MetricsRow>,
}

#[derive(Field, Encode, Decode, Clone, Debug, PartialEq)]
enum ServerNotice {
    Reset,
    #[field(rename = "sample_batch")]
    Batch {
        counts: Vec<u32>,
        ratio: f64,
    },
}

#[derive(Field, Clone, Debug, PartialEq)]
struct ContinuationState {
    attempt: u32,
    tags: Vec<String>,
}

#[derive(LiveEvent)]
enum PrimitiveEvent {
    AddTag { tag: String },
    Ack,
}

struct PrimitiveView;

impl LiveView for PrimitiveView {
    const NAME: &'static str = "primitive_front_door_view";
    type Assigns = PrimitiveAssigns;
    type Event = PrimitiveEvent;
    type Info = ServerNotice;

    fn template() -> &'static Template<PrimitiveAssigns> {
        heex!(
            PrimitiveAssigns,
            r#"<section data-u32={@mid_u32} data-u64={@big_u64} data-ratio={@ratio}><p>{@small_i8}/{@small_i16}/{@mid_i32}/{@big_i64}/{@arch_isize}/{@small_u8}/{@small_u16}/{@mid_u32}/{@big_u64}/{@arch_usize}/{@ratio}</p><table><tbody>{@rows}</tbody></table></section>"#
        )
    }

    fn mount(
        params: Payload<'_>,
        _session: Payload<'_>,
        _connect: Payload<'_>,
        _ctx: &MountCtx<'_>,
    ) -> Result<ViewStep<Self::Assigns>, ViewError> {
        let initial_tag = params.get_str("tag").unwrap_or_else(|_| "init".to_owned());
        let _ = ContinuationState {
            attempt: 1,
            tags: vec![initial_tag.clone()],
        };
        let row = MetricsRow {
            id: "r1".into(),
            index: 0,
            retries: 3,
            score: 12.5,
            x: 4,
            width: 42.5,
        };
        Ok(ViewStep::ready(PrimitiveAssigns {
            small_i8: -8,
            small_i16: -16,
            mid_i32: -32,
            big_i64: -64,
            arch_isize: -128,
            small_u8: 8,
            small_u16: 16,
            mid_u32: 32,
            big_u64: u64::MAX,
            arch_usize: 99,
            ratio: 0.75,
            tags: vec![initial_tag],
            counts: vec![1, 2, 3],
            rows: KeyedRows::new(vec![(RowKey::from("r1"), row)])?,
        }))
    }

    async fn handle_event(
        event: PrimitiveEvent,
        mut assigns: PrimitiveAssigns,
        _ctx: &mut ViewCtx<'_>,
    ) -> Result<ViewReady<Self::Assigns>, LiveViewError> {
        match event {
            PrimitiveEvent::AddTag { tag } => {
                assigns.tags.push(tag);
                Ok(ViewReady::new(assigns))
            }
            PrimitiveEvent::Ack => {
                let count = assigns.counts.len();
                Ok(ViewReady::new(assigns)
                    .reply([("count", count)])?
                    .push_event("acked", [("ratio", 0.75_f64)])?)
            }
        }
    }

    async fn handle_info(
        info: ServerNotice,
        mut assigns: PrimitiveAssigns,
        _ctx: &mut ViewCtx<'_>,
    ) -> Result<ViewReady<Self::Assigns>, LiveViewError> {
        match info {
            ServerNotice::Reset => {
                assigns.counts.clear();
                assigns.ratio = 0.0;
            }
            ServerNotice::Batch { counts, ratio } => {
                assigns.counts = counts;
                assigns.ratio = ratio;
            }
        }
        Ok(ViewReady::new(assigns))
    }
}

register_live_view!(PrimitiveView);

// Compile-time check that `NoEvent` and `NoInfo` work directly from `prelude::*`.
struct ReadOnlyView;
impl LiveView for ReadOnlyView {
    const NAME: &'static str = "read_only_front_door_view";
    type Assigns = MetricsRow;
    type Event = NoEvent;
    type Info = NoInfo;

    fn template() -> &'static Template<MetricsRow> {
        MetricsRow::template()
    }

    fn mount(
        _: Payload<'_>,
        _: Payload<'_>,
        _: Payload<'_>,
        _: &MountCtx<'_>,
    ) -> Result<ViewStep<Self::Assigns>, ViewError> {
        Ok(ViewStep::ready(MetricsRow {
            id: "static".into(),
            index: 1,
            retries: 0,
            score: 1.0,
            x: 0,
            width: 10.0,
        }))
    }

    async fn handle_event(
        event: NoEvent,
        _: MetricsRow,
        _: &mut ViewCtx<'_>,
    ) -> Result<ViewReady<Self::Assigns>, LiveViewError> {
        match event {}
    }
}
register_live_view!(ReadOnlyView);

#[beam_module("dreamvm_liveview")]
#[allow(clippy::too_many_arguments)]
mod liveview_bif {
    #[import]
    pub(super) fn mount(
        key: String,
        params: HashMap<String, String>,
        session: HashMap<String, String>,
        connect: HashMap<String, String>,
        assigns: HashMap<String, String>,
        connected: bool,
    ) -> (
        Atom,
        Atom,
        PrimitiveAssigns,
        Vec<OwnedTerm>,
        Atom,
        u64,
        Vec<OwnedTerm>,
        Vec<OwnedTerm>,
    );

    #[import]
    pub(super) fn handle_event(
        key: String,
        event: String,
        payload: HashMap<String, String>,
        assigns: PrimitiveAssigns,
    ) -> (
        Atom,
        OwnedTerm,
        PrimitiveAssigns,
        Vec<OwnedTerm>,
        Atom,
        u64,
        Vec<OwnedTerm>,
        Vec<OwnedTerm>,
    );

    #[import]
    pub(super) fn handle_info(
        key: String,
        envelope: HashMap<Atom, OwnedTerm>,
        assigns: PrimitiveAssigns,
    ) -> (
        Atom,
        Atom,
        PrimitiveAssigns,
        Vec<OwnedTerm>,
        Atom,
        u64,
        Vec<OwnedTerm>,
        Vec<OwnedTerm>,
    );

    #[import]
    pub(super) fn render_dynamics(
        key: String,
        assigns: HashMap<Atom, OwnedTerm>,
        track: bool,
    ) -> Vec<OwnedTerm>;
}

#[test]
fn error_types_have_human_readable_display_and_error_impls() {
    let view_errors = [
        ViewError::UnknownView,
        ViewError::UnknownEvent,
        ViewError::ProjectionRefused,
        ViewError::InvalidField,
        ViewError::InvalidContext,
        ViewError::LimitExceeded,
        ViewError::AllocationRefused,
        ViewError::DuplicateKey,
        ViewError::InvalidRoute,
        ViewError::MultipleNavigation,
    ];
    for err in view_errors {
        let rendered = err.to_string();
        assert!(!rendered.is_empty());
        assert_ne!(
            rendered,
            format!("{err:?}"),
            "Display must be human-readable, not Debug"
        );
        let _: &dyn Error = &err;
    }

    for err in [
        LiveViewError::from(ViewError::InvalidRoute),
        LiveViewError::from(BifCallError::Cancelled),
        LiveViewError::from(ImportError::VmStopped),
    ] {
        let rendered = err.to_string();
        assert!(!rendered.is_empty());
        assert_ne!(rendered, format!("{err:?}"));
        assert!(err.source().is_some());
    }

    let visitor_err: ListVisitError<ViewError> = ListVisitError::Visitor(ViewError::InvalidField);
    assert!(visitor_err.to_string().contains("missing or ill-typed"));
    assert!(visitor_err.source().is_some());
    assert!(ListVisitError::<ViewError>::Limit.source().is_none());
    assert!(
        !ListVisitError::<ViewError>::NotProperList
            .to_string()
            .is_empty()
    );
    assert!(
        !ListVisitError::<ViewError>::Projection
            .to_string()
            .is_empty()
    );
}

#[test]
fn primitives_vec_and_reply_eager_budget_work_in_render_and_vm_roundtrip() {
    // Verify non-finite f64 rejection in Field::write and RenderField::render.
    let budget = ProjectionBudget::default();
    assert_eq!(f64::NAN.write(&budget), Err(ViewError::InvalidField));
    assert_eq!(f64::INFINITY.write(&budget), Err(ViewError::InvalidField));
    assert_eq!(
        <f64 as RenderField>::render(&f64::NEG_INFINITY, &budget).unwrap_err(),
        ViewError::InvalidField
    );
    assert_eq!(
        <f64 as AttributeNumber>::attribute_number(&f64::NAN),
        Err(ViewError::InvalidField)
    );
    assert_eq!(
        dreamvm_liveview::__private::attribute_text(&f64::NAN, "data-ratio", &budget).unwrap_err(),
        ViewError::InvalidField
    );
    assert_eq!(
        dreamvm_liveview::__private::attribute_text(&f64::INFINITY, "data-ratio", &budget)
            .unwrap_err(),
        ViewError::InvalidField
    );

    // Verify bounded Vec<u32> respects Limits::rows.
    let small_budget = ProjectionBudget::new(Limits {
        rows: 2,
        ..Limits::default()
    });
    assert!(vec![1_u32, 2].write(&small_budget).is_ok());
    assert_eq!(
        vec![1_u32, 2, 3].write(&small_budget),
        Err(ViewError::LimitExceeded)
    );

    // Verify ViewReady::reply enforces budget eagerly before collecting an infinite iterator.
    let mut visited = 0usize;
    let endless = std::iter::from_fn(|| {
        visited += 1;
        Some(("k", 1_u32))
    });
    assert_eq!(
        ViewReady::new(()).reply(endless).unwrap_err(),
        ViewError::LimitExceeded
    );
    assert!(visited < Limits::default().nodes);

    // Verify full VM roundtrip of all new primitives, Vec<T>, #[derive(Field)], and SSR fast path.
    let vm = Vm::start_blocking(VmConfig::new()).unwrap();
    let (tag, _reply, mounted, _pushes, _nav, _, _, _) = liveview_bif::mount_blocking(
        vm.node(),
        "primitive_front_door_view".into(),
        HashMap::from([("tag".to_owned(), "hello".to_owned())]),
        HashMap::new(),
        HashMap::new(),
        HashMap::new(),
        true,
        TIMEOUT,
    )
    .unwrap();
    assert_eq!(tag, atom("ready"));
    assert_eq!(mounted.big_u64, u64::MAX);
    assert_eq!(mounted.mid_u32, 32);
    assert_eq!(mounted.arch_usize, 99);
    assert_eq!(mounted.ratio, 0.75);
    assert_eq!(mounted.tags, vec!["hello"]);
    assert_eq!(mounted.counts, vec![1, 2, 3]);

    // Verify render_html uses SSR fast path and renders all primitives & numeric SVG attributes.
    let html = PrimitiveView::template()
        .render_html(&mounted, &ProjectionBudget::default())
        .unwrap();
    assert!(
        html.contains(&format!("data-u64=\"{}\"", u64::MAX)),
        "{html}"
    );
    assert!(html.contains("data-ratio=\"0.75\""), "{html}");
    assert!(
        html.contains("<rect x=\"4\" y=\"0\" width=\"42.5\" height=\"10\"/>"),
        "{html}"
    );

    // Verify handle_event with ViewReady::reply + push_event using Into<Value>.
    let (tag, reply, after_ack, pushes, _nav, _, _, _) = liveview_bif::handle_event_blocking(
        vm.node(),
        "primitive_front_door_view".into(),
        "ack".into(),
        HashMap::new(),
        mounted.clone(),
        TIMEOUT,
    )
    .unwrap();
    assert_eq!(tag, atom("ready"));
    let reply_pairs: Vec<(String, usize)> = reply.decode().unwrap();
    assert_eq!(reply_pairs, vec![("count".to_owned(), 3)]);
    assert_eq!(pushes.len(), 1);

    // Verify #[derive(Field)] enum with #[field(rename = "sample_batch")] works as LiveView::Info.
    let batch_msg = OwnedTerm::encode(&(
        atom("sample_batch"),
        HashMap::from([
            (
                atom("counts"),
                OwnedTerm::encode(&vec![10_u32, 20]).unwrap(),
            ),
            (atom("ratio"), OwnedTerm::encode(&0.25_f64).unwrap()),
        ]),
    ))
    .unwrap();
    let (tag, _, after_info, _, _, _, _, _) = liveview_bif::handle_info_blocking(
        vm.node(),
        "primitive_front_door_view".into(),
        HashMap::from([(atom("__dreamvm_value__"), batch_msg)]),
        after_ack,
        TIMEOUT,
    )
    .unwrap();
    assert_eq!(tag, atom("ready"));
    assert_eq!(after_info.counts, vec![10, 20]);
    assert_eq!(after_info.ratio, 0.25);

    // Verify SSR disconnected fast path (`__dreamvm_connected__: false`, `track: false`) emits
    // `:static_rows` without snapshot cloning, while connected mount (`__dreamvm_connected__: true`)
    // emits full `:rows` with snapshots.
    let base_map: HashMap<Atom, OwnedTerm> =
        OwnedTerm::encode(&after_info).unwrap().decode().unwrap();

    let mut disconnected = base_map.clone();
    disconnected.insert(
        atom("__dreamvm_connected__"),
        OwnedTerm::encode(&false).unwrap(),
    );
    let ssr_dyns = liveview_bif::render_dynamics_blocking(
        vm.node(),
        "primitive_front_door_view".into(),
        disconnected,
        false,
        TIMEOUT,
    )
    .unwrap();
    let (ssr_tag, _, _, ssr_rows): (Atom, Vec<String>, i64, Vec<Vec<String>>) =
        ssr_dyns.last().unwrap().decode().unwrap();
    assert_eq!(ssr_tag, atom("static_rows"));
    assert_eq!(ssr_rows.len(), 1);

    let mut connected = base_map;
    connected.insert(
        atom("__dreamvm_connected__"),
        OwnedTerm::encode(&true).unwrap(),
    );
    let live_dyns = liveview_bif::render_dynamics_blocking(
        vm.node(),
        "primitive_front_door_view".into(),
        connected,
        false,
        TIMEOUT,
    )
    .unwrap();
    type LiveRowsWire = (
        Atom,
        Vec<String>,
        i64,
        Vec<(RowKey, MetricsRow, Vec<String>)>,
    );
    let (live_tag, _, _, live_entries): LiveRowsWire = live_dyns.last().unwrap().decode().unwrap();
    assert_eq!(live_tag, atom("rows"));
    assert_eq!(live_entries.len(), 1);
    assert_eq!(live_entries[0].0, RowKey::from("r1"));

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn shipped_adapter_beam_modules_load_and_export_use_macro_and_mount_view() {
    assert!(ADAPTER_EX.contains("defmodule DreamVM.LiveView do"));
    assert!(ADAPTER_EX.contains("defmacro __using__(opts)"));
    assert!(ADAPTER_EX.contains("defmodule DreamVM.LiveView.Adapter do"));

    let vm = Vm::start_blocking(VmConfig::new()).unwrap();
    let lv_mod = vm.node().load_beam_bytes_blocking(LIVEVIEW_BEAM).unwrap();
    let adapter_mod = vm.node().load_beam_bytes_blocking(ADAPTER_BEAM).unwrap();
    assert_eq!(lv_mod, atom(dreamvm_liveview::adapter::LIVEVIEW_MODULE));
    assert_eq!(adapter_mod, atom(dreamvm_liveview::adapter::ADAPTER_MODULE));

    let exports_macro: bool = vm
        .node()
        .eval_blocking(
            "erlang",
            "function_exported",
            &[
                OwnedTerm::encode(&atom("Elixir.DreamVM.LiveView")).unwrap(),
                OwnedTerm::encode(&atom("MACRO-__using__")).unwrap(),
                OwnedTerm::encode(&2_i64).unwrap(),
            ],
            TIMEOUT,
        )
        .unwrap();
    assert!(
        exports_macro,
        "DreamVM.LiveView must export __using__/1 macro"
    );

    let exports_mount_view: bool = vm
        .node()
        .eval_blocking(
            "erlang",
            "function_exported",
            &[
                OwnedTerm::encode(&atom("Elixir.DreamVM.LiveView.Adapter")).unwrap(),
                OwnedTerm::encode(&atom("__mount__")).unwrap(),
                OwnedTerm::encode(&4_i64).unwrap(),
            ],
            TIMEOUT,
        )
        .unwrap();
    assert!(
        exports_mount_view,
        "DreamVM.LiveView.Adapter must export __mount__/4"
    );

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// The adapter consumes `{ready, ...}` directly, so a stale `.beam` still
/// calling the removed continuation BIF would fail only at run time.
#[test]
fn shipped_adapter_beam_imports_no_host_continuation() {
    let beam = erly_beam::ParsedBeam::parse(ADAPTER_BEAM).unwrap();
    let imports: Vec<(String, u32)> = beam
        .imports()
        .unwrap()
        .iter()
        .filter(|import| import.module.as_str() == "dreamvm_liveview")
        .map(|import| (import.name.as_str().to_owned(), import.arity))
        .collect();
    assert!(imports.contains(&("template_paired".to_owned(), 2)));
    assert!(imports.contains(&("render_dynamics_paired".to_owned(), 4)));
    assert!(!imports.contains(&("resume_host".to_owned(), 6)));
}
