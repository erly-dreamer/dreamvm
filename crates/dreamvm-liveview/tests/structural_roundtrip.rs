//! Real linked callbacks prepare a complete bounded tree with native-codec shapes.
#![forbid(unsafe_code)]

use dreamvm::imports::beam_module;
use dreamvm::prelude::*;
use dreamvm_liveview::prelude::*;
use std::collections::HashMap;
use std::time::Duration;

#[derive(Assigns, Encode, Decode, Clone, Debug, PartialEq, Eq)]
struct Row {
    id: String,
    label: String,
    value: i64,
    enabled: bool,
    title: String,
    class: String,
}
impl ComponentAssigns for Row {
    fn template() -> &'static Template<Self> {
        heex!(
            Row,
            "<tr id={@id} class={@class}><td>{@label}</td><td>{@value}</td></tr>"
        )
    }
}
#[derive(Assigns, Encode, Decode, Clone, Debug, PartialEq, Eq)]
struct Page {
    detail: Option<Component<Row>>,
    rows: KeyedRows<Row>,
}
#[derive(LiveEvent)]
enum Event {
    Noop,
}
struct StructuralView;
impl LiveView for StructuralView {
    const NAME: &'static str = "structural_contract";
    type Assigns = Page;
    type Event = Event;
    type Info = Event;
    fn template() -> &'static Template<Page> {
        heex!(
            Page,
            "<section>{@detail}<table><tbody>{@rows}</tbody></table></section>"
        )
    }
    fn mount(
        _: Payload<'_>,
        _: Payload<'_>,
        _: Payload<'_>,
        _: &MountCtx<'_>,
    ) -> Result<ViewStep<Self::Assigns>, ViewError> {
        Ok(ViewStep::ready(Page {
            detail: None,
            rows: KeyedRows::empty(),
        }))
    }
    async fn handle_event(
        _: Event,
        a: Page,
        _: &mut ViewCtx<'_>,
    ) -> Result<ViewReady<Self::Assigns>, LiveViewError> {
        Ok(ViewReady::new(a))
    }
}
register_live_view!(StructuralView);
#[derive(Encode)]
struct Tracked {
    detail: Option<Component<Row>>,
    rows: KeyedRows<Row>,
    #[term(rename = "__changed__")]
    changed: HashMap<Atom, bool>,
}
#[beam_module("dreamvm_liveview")]
mod view {
    #[import]
    pub(super) fn render_dynamics(key: String, assigns: Page, track: bool) -> Vec<OwnedTerm>;
    #[import]
    pub(super) fn handle_event(
        key: String,
        event: String,
        payload: HashMap<String, String>,
        assigns: Page,
    ) -> (Atom, Atom, Page, Vec<u64>, Atom, u64, Vec<u64>, Vec<u64>);
}
#[beam_module("dreamvm_liveview")]
mod tracked {
    #[import]
    pub(super) fn render_dynamics(key: String, assigns: Tracked, track: bool) -> Vec<OwnedTerm>;
}
fn decode<T: for<'a> Decode<'a>>(term: OwnedTerm) -> T {
    term.decode().expect("decode actual structural protocol")
}
fn row(n: i64) -> Row {
    Row {
        id: format!("row-{n}"),
        label: format!("<row {n}>"),
        value: n,
        enabled: true,
        title: "row".into(),
        class: "entry".into(),
    }
}
type RowsWire = (Atom, Vec<String>, i64, Vec<(RowKey, Row, Vec<String>)>);
const TIMEOUT: Duration = Duration::from_secs(10);
#[test]
fn nested_rows_are_descriptors_and_optional_removal_is_empty_binary() {
    let vm = Vm::start_blocking(VmConfig::new()).unwrap();
    let rows = KeyedRows::new(vec![
        (RowKey::from(i64::MAX), row(1)),
        (RowKey::from("wide"), row(2)),
    ])
    .unwrap();
    let mut rendered = view::render_dynamics_blocking(
        vm.node(),
        "structural_contract".into(),
        Page {
            detail: Some(Component::new(row(3))),
            rows: rows.clone(),
        },
        false,
        TIMEOUT,
    )
    .unwrap();
    let (tag, statics, _, root, dynamics): (Atom, Vec<String>, i64, bool, Vec<String>) =
        decode(rendered.remove(0));
    assert_eq!(tag, atom("rendered"));
    assert!(!root);
    assert_eq!(statics.len(), dynamics.len() + 1);
    assert_eq!(dynamics[2], "&lt;row 3&gt;");
    let (tag, statics, _, entries): RowsWire = decode(rendered.remove(0));
    assert_eq!(tag, atom("rows"));
    assert_eq!(entries[0].0, RowKey::Integer(i64::MAX));
    assert_eq!(entries[1].0, RowKey::Text("wide".into()));
    assert_eq!(entries[0].1, row(1));
    assert_eq!(statics.len(), entries[0].2.len() + 1);
    let mut rendered = tracked::render_dynamics_blocking(
        vm.node(),
        "structural_contract".into(),
        Tracked {
            detail: None,
            rows,
            changed: HashMap::from([(atom("detail"), true)]),
        },
        true,
        TIMEOUT,
    )
    .unwrap();
    assert_eq!(decode::<String>(rendered.remove(0)), "");
    assert_eq!(decode::<Atom>(rendered.remove(0)), atom("nil"));
    // Native Encode omits a None field. The writer must install explicit nil so
    // Phoenix removes a formerly present optional component.
    let (_, _, assigns, _, _, _, _, _) = view::handle_event_blocking(
        vm.node(),
        "structural_contract".into(),
        "noop".into(),
        HashMap::new(),
        Page {
            detail: None,
            rows: KeyedRows::empty(),
        },
        TIMEOUT,
    )
    .unwrap();
    assert_eq!(assigns.detail, None);
    assert!(assigns.rows.rows().is_empty());
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
#[test]
fn a_wide_flat_collection_fits_default_work_and_logical_depth() {
    let vm = Vm::start_blocking(VmConfig::new()).unwrap();
    let rows = KeyedRows::new((0..1024).map(|n| (RowKey::from(n), row(n))).collect()).unwrap();
    let mut rendered = view::render_dynamics_blocking(
        vm.node(),
        "structural_contract".into(),
        Page { detail: None, rows },
        false,
        TIMEOUT,
    )
    .unwrap();
    let (_, _, _, entries): RowsWire = decode(rendered.remove(1));
    assert_eq!(entries.len(), 1024);
    assert_eq!(entries[1023].1.value, 1023);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
#[test]
fn duplicate_keys_and_escaped_output_bounds_fail_before_publication() {
    assert!(matches!(
        KeyedRows::new(vec![
            (RowKey::from("same"), row(1)),
            (RowKey::from("same"), row(2))
        ]),
        Err(ViewError::DuplicateKey)
    ));
    let huge = Row {
        label: "\"".repeat(65_536),
        ..row(1)
    };
    let template = heex!(Row, "<p>{@label}</p>");
    assert!(matches!(
        (template.slots()[0].render)(&huge, &ProjectionBudget::default()),
        Err(ViewError::LimitExceeded)
    ));
    let b = ProjectionBudget::new(Limits {
        bytes: 12,
        ..Limits::default()
    });
    let small = Row {
        label: "&".into(),
        ..row(1)
    };
    assert!(matches!(
        (template.slots()[0].render)(&small, &b),
        Ok(value) if value.as_text().is_some()
    ));
    assert!(matches!(
        (template.slots()[0].render)(&small, &b),
        Ok(value) if value.as_text().is_some()
    ));
    assert!(matches!(
        (template.slots()[0].render)(&small, &b),
        Err(ViewError::LimitExceeded)
    ));
}
