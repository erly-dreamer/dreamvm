//! Known nested browser records share bounded native schema semantics.
#![forbid(unsafe_code)]

use dreamvm::codec::EncodeError;
use dreamvm::codec::ExceptionClass;
use dreamvm::codec::raw::{RawWord, TermSink};
use dreamvm::prelude::*;
use dreamvm::process::EvalError;
use dreamvm_liveview::prelude::*;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

#[derive(Assigns, Encode, Decode, Debug, PartialEq, Eq)]
struct Draft {
    label: String,
    note: Option<String>,
}
#[derive(Assigns)]
struct Envelope {
    draft: Draft,
}
#[derive(Assigns)]
struct OptionalDraft {
    note: Option<String>,
}
#[derive(Assigns, Encode, Decode, Debug)]
struct State {
    label: String,
    draft: Option<Draft>,
    pid: String,
}
impl State {
    fn empty() -> Self {
        Self {
            label: String::new(),
            draft: None,
            pid: String::new(),
        }
    }
}
#[derive(LiveEvent)]
enum Event {
    Submit { draft: Draft },
    Deep { envelope: Envelope },
    Optional { draft: OptionalDraft },
}
static HANDLED: AtomicUsize = AtomicUsize::new(0);
struct FormView;
impl LiveView for FormView {
    const NAME: &'static str = "nested_form_contract";
    type Assigns = State;
    type Event = Event;
    type Info = Event;
    fn template() -> &'static Template<State> {
        heex!(State, "<p>{@label}</p>")
    }
    fn mount(
        params: Payload<'_>,
        _: Payload<'_>,
        _: Payload<'_>,
        ctx: &MountCtx<'_>,
    ) -> Result<ViewStep<Self::Assigns>, ViewError> {
        let mode = params.get_str("mode")?;
        let mut limits = Limits::default();
        match mode.as_str() {
            "pairs-deny" => limits.candidate_pairs = 5,
            "pairs-allow" => limits.candidate_pairs = 6,
            "bytes-deny" => limits.bytes = 5,
            "bytes-allow" => limits.bytes = 6,
            "nodes-deny" => limits.nodes = 4,
            "nodes-allow" => limits.nodes = 5,
            "depth-deny" => limits.depth = 1,
            "depth-allow" => limits.depth = 2,
            "binary-deny" => limits.binary_bytes = 0,
            _ => return Err(ViewError::InvalidField),
        }
        let budget = ProjectionBudget::new(limits);
        let result = if mode.starts_with("depth") {
            params
                .get_with_budget::<Envelope>("envelope", &budget)
                .map(|envelope| envelope.draft)
        } else {
            params.get_with_budget::<Draft>("draft", &budget)
        };
        let label = match result {
            Ok(_) => "admitted".to_owned(),
            Err(error) => error.to_string(),
        };
        Ok(ViewStep::ready(State {
            label,
            draft: None,
            pid: ctx.pid().to_string(),
        }))
    }
    async fn handle_event(
        event: Event,
        _: State,
        ctx: &mut ViewCtx<'_>,
    ) -> Result<ViewReady<Self::Assigns>, LiveViewError> {
        HANDLED.fetch_add(1, Ordering::SeqCst);
        let draft = match event {
            Event::Submit { draft } => Some(draft),
            Event::Deep { envelope } => Some(envelope.draft),
            Event::Optional { draft } => draft.note.map(|label| Draft { label, note: None }),
        };
        let label = draft
            .as_ref()
            .map_or("absent", |draft| &draft.label)
            .to_owned();
        Ok(ViewReady::new(State {
            label,
            draft,
            pid: ctx.pid().to_string(),
        }))
    }
}
register_live_view!(FormView);

// The actual canonical map contains distinct atom and binary keys. Only this
// test key encoder varies their representation; record values use normal codecs.
#[derive(Clone, Hash, PartialEq, Eq)]
enum Key {
    Atom(&'static str),
    Binary(&'static str),
}
impl Encode for Key {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, EncodeError> {
        match self {
            Self::Atom(key) => atom(key).encode_beam(sink),
            Self::Binary(key) => key.encode_beam(sink),
        }
    }
}
type Ready = (
    Atom,
    Atom,
    State,
    Vec<OwnedTerm>,
    Atom,
    u64,
    Vec<OwnedTerm>,
    Vec<OwnedTerm>,
);
fn decode_state(term: OwnedTerm) -> State {
    let (tag, reply, state, pushes, navigation, _, _, _): Ready =
        term.decode().expect("actual typed Ready result");
    assert_eq!(tag, atom("ready"));
    assert_eq!(reply, atom("nil"), "fixture callbacks never reply");
    assert!(
        pushes.is_empty(),
        "fixture callbacks never push: {pushes:?}"
    );
    assert_eq!(navigation, atom("nil"), "fixture callbacks never navigate");
    state
}
/// Refusals surface as raised `error` exceptions: `badarg` for malformed
/// input and `system_limit` for budget/allocation refusals. Every other
/// failure category (timeout, decode, dispatch) is a fixture bug. `want`
/// selects the expected category: `None` for a successful typed callback,
/// `Some("badarg")` or `Some("system_limit")` for a refusal.
fn assert_refused(result: Result<OwnedTerm, EvalError>, want: Option<&str>) -> Option<State> {
    let raised = match result {
        Ok(term) => return Some(decode_state(term)),
        Err(EvalError::Raised {
            class: ExceptionClass::Error,
            reason,
            ..
        }) => reason,
        Err(other) => panic!("unexpected callback failure: {other:?}"),
    };
    let want = want.expect("raised refusals must name their expected category");
    assert_eq!(
        raised.as_atom().as_ref().map(Atom::as_str),
        Some(want),
        "expected a {want} callback refusal, got {raised:?}"
    );
    None
}
fn event(node: &Node, name: &str, payload: impl Encode, want: Option<&str>) -> Option<State> {
    let args = [
        OwnedTerm::encode(&"nested_form_contract".to_string()).unwrap(),
        OwnedTerm::encode(&name.to_owned()).unwrap(),
        OwnedTerm::encode(&payload).unwrap(),
        OwnedTerm::encode(&State::empty()).unwrap(),
    ];
    assert_refused(
        node.eval_blocking::<OwnedTerm, OwnedTerm>(
            "dreamvm_liveview",
            "handle_event",
            &args,
            Duration::from_secs(5),
        ),
        want,
    )
}
fn submit(node: &Node, draft: impl Encode, want: Option<&str>) -> Option<State> {
    event(
        node,
        "submit",
        HashMap::from([("draft".to_string(), draft)]),
        want,
    )
}
#[test]
fn nested_records_accept_known_aliases_but_refuse_ambiguity_shape_and_missing_required_fields() {
    HANDLED.store(0, Ordering::SeqCst);
    let vm = Vm::start_blocking(VmConfig::new()).unwrap();
    let native = submit(
        vm.node(),
        Draft {
            label: "native".into(),
            note: None,
        },
        None,
    )
    .unwrap();
    assert_eq!(native.label, "native");
    assert!(
        native.pid.parse::<Pid>().is_ok(),
        "context pid must render as a parseable BEAM pid, got {:?}",
        native.pid
    );
    let binary = submit(
        vm.node(),
        HashMap::from([("label".to_string(), "browser".to_string())]),
        None,
    )
    .unwrap();
    assert_eq!(
        binary.draft.unwrap(),
        Draft {
            label: "browser".into(),
            note: None
        }
    );
    let mixed = submit(
        vm.node(),
        HashMap::from([
            (Key::Atom("label"), "mixed".to_string()),
            (Key::Binary("note"), "optional".to_string()),
            (Key::Binary("ignored"), "extra".to_string()),
        ]),
        None,
    )
    .unwrap();
    assert_eq!(
        mixed.draft.unwrap(),
        Draft {
            label: "mixed".into(),
            note: Some("optional".into())
        }
    );
    let nil = submit(
        vm.node(),
        HashMap::from([
            (Key::Binary("label"), Some("nil optional".to_string())),
            (Key::Binary("note"), None),
        ]),
        None,
    )
    .unwrap();
    assert_eq!(
        nil.draft.unwrap(),
        Draft {
            label: "nil optional".into(),
            note: None
        }
    );
    let deep = event(
        vm.node(),
        "deep",
        HashMap::from([(
            "envelope".to_string(),
            HashMap::from([(
                "draft".to_string(),
                HashMap::from([("label".to_string(), "nested".to_string())]),
            )]),
        )]),
        None,
    )
    .unwrap();
    assert_eq!(deep.label, "nested");
    let optional = event(
        vm.node(),
        "optional",
        HashMap::from([("draft".to_string(), HashMap::<String, String>::new())]),
        None,
    )
    .unwrap();
    assert_eq!(optional.label, "absent");
    let handled = HANDLED.load(Ordering::SeqCst);
    assert_eq!(
        handled, 6,
        "each successful submit enters the handler exactly once"
    );
    for equal in [true, false] {
        assert!(
            submit(
                vm.node(),
                HashMap::from([
                    (Key::Atom("label"), "one".to_string()),
                    (
                        Key::Binary("label"),
                        if equal { "one" } else { "two" }.to_string()
                    )
                ]),
                Some("badarg")
            )
            .is_none()
        );
    }
    assert!(
        submit(
            vm.node(),
            HashMap::from([
                (Key::Binary("label"), Some("present".to_string())),
                (Key::Atom("note"), None),
                (Key::Binary("note"), None)
            ]),
            Some("badarg")
        )
        .is_none()
    );
    assert!(submit(vm.node(), HashMap::<String, String>::new(), Some("badarg")).is_none());
    assert!(
        submit(
            vm.node(),
            HashMap::from([("Label".to_string(), "wrong case".to_string())]),
            Some("badarg")
        )
        .is_none()
    );
    assert!(submit(vm.node(), "not a record".to_string(), Some("badarg")).is_none());
    assert!(submit(vm.node(), vec!["not a map".to_string()], Some("badarg")).is_none());
    assert!(
        submit(
            vm.node(),
            HashMap::from([("label".to_string(), 1_i64)]),
            Some("badarg")
        )
        .is_none()
    );
    assert!(
        submit(
            vm.node(),
            HashMap::from([("label".to_string(), Bytes::from(vec![0xff]))]),
            Some("badarg")
        )
        .is_none()
    );
    assert!(
        submit(
            vm.node(),
            HashMap::from([("label".to_string(), "x".repeat(65_537))]),
            Some("system_limit")
        )
        .is_none()
    );
    assert!(
        event(
            vm.node(),
            "optional",
            HashMap::from([("draft".to_string(), "not a map".to_string())]),
            Some("badarg")
        )
        .is_none()
    );
    assert_eq!(
        HANDLED.load(Ordering::SeqCst),
        handled,
        "malformed inputs never enter the handler"
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
#[test]
fn alias_lookups_and_nested_records_share_candidate_byte_node_and_depth_limits() {
    let vm = Vm::start_blocking(VmConfig::new()).unwrap();
    for mode in [
        "pairs-deny",
        "pairs-allow",
        "bytes-deny",
        "bytes-allow",
        "nodes-deny",
        "nodes-allow",
        "depth-deny",
        "depth-allow",
        "binary-deny",
    ] {
        let nested = HashMap::from([("label".to_string(), "x".to_string())]);
        let params_term = if mode.starts_with("depth") {
            OwnedTerm::encode(&HashMap::from([
                ("mode".to_string(), EncodeMode::Mode(mode.to_owned())),
                (
                    "envelope".to_string(),
                    EncodeMode::Envelope(HashMap::from([("draft".to_string(), nested)])),
                ),
            ]))
            .unwrap()
        } else {
            OwnedTerm::encode(&HashMap::from([
                ("mode".to_string(), EncodeMode::Mode(mode.to_owned())),
                ("draft".to_string(), EncodeMode::Draft(nested)),
            ]))
            .unwrap()
        };
        let args = [
            OwnedTerm::encode(&"nested_form_contract".to_string()).unwrap(),
            params_term,
            OwnedTerm::encode(&HashMap::<String, String>::new()).unwrap(),
            OwnedTerm::encode(&HashMap::<String, String>::new()).unwrap(),
            OwnedTerm::encode(&HashMap::<String, String>::new()).unwrap(),
            OwnedTerm::encode(&false).unwrap(),
        ];
        let state = decode_state(
            vm.node()
                .eval_blocking::<OwnedTerm, OwnedTerm>(
                    "dreamvm_liveview",
                    "mount",
                    &args,
                    Duration::from_secs(5),
                )
                .unwrap(),
        );
        assert_eq!(
            state.label,
            if mode.ends_with("allow") {
                "admitted".to_owned()
            } else {
                ViewError::LimitExceeded.to_string()
            },
            "{mode}"
        );
    }
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
enum EncodeMode {
    Mode(String),
    Draft(HashMap<String, String>),
    Envelope(HashMap<String, HashMap<String, String>>),
}
impl Encode for EncodeMode {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, EncodeError> {
        match self {
            Self::Mode(value) => value.encode_beam(sink),
            Self::Draft(value) => value.encode_beam(sink),
            Self::Envelope(value) => value.encode_beam(sink),
        }
    }
}
