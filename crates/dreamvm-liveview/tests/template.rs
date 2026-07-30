//! Template compiler + dispatch-shape tests for the Rust LiveView surface.
//!
//! The term shapes asserted here are the verified phoenix_live_view 1.1.30
//! wire contract (docs/design/rust-liveview.md): statics = dynamics + 1,
//! `nil` marks an unchanged slot only when tracking is on, and the
//! fingerprint is an equality token over the static structure.

use std::collections::HashMap;

use dreamvm_liveview::prelude::*;
use dreamvm_liveview::registry;
use dreamvm_native::bif::Term;
use dreamvm_native::codec::OwnedTerm;
use dreamvm_native::prelude::*;
use dreamvm_native::process::atom;

#[derive(Encode, Decode, Debug, PartialEq)]
struct CounterAssigns {
    count: i64,
    label: String,
}

#[derive(LiveEvent, Debug, PartialEq)]
enum CounterEvent {
    Inc,
    Set {
        value: i64,
    },
    #[live_event(rename = "reset-now")]
    Reset,
}

#[derive(Decode, Debug)]
enum Tick {
    Tick,
}

struct Counter;

impl LiveView for Counter {
    const NAME: &'static str = "counter";
    type Assigns = CounterAssigns;
    type Event = CounterEvent;
    type Info = Tick;

    fn template() -> &'static Template<CounterAssigns> {
        heex!(
            CounterAssigns,
            r#"<div><span>{@label}: {@count}</span><button phx-click="inc">+</button></div>"#
        )
    }

    fn mount(
        _params: Params,
        _session: Session,
        _ctx: &mut ViewCtx<'_>,
    ) -> Result<CounterAssigns, ViewError> {
        Ok(CounterAssigns {
            count: 0,
            label: "Count".to_owned(),
        })
    }

    fn handle_event(
        event: CounterEvent,
        assigns: &mut CounterAssigns,
        _ctx: &mut ViewCtx<'_>,
    ) -> Result<EventOutcome, ViewError> {
        match event {
            CounterEvent::Inc => assigns.count += 1,
            CounterEvent::Set { value } => assigns.count = value,
            CounterEvent::Reset => assigns.count = 0,
        }
        Ok(EventOutcome::NoReply)
    }
}

register_live_view!(Counter);

fn assigns(count: i64, label: &str) -> CounterAssigns {
    CounterAssigns {
        count,
        label: label.to_owned(),
    }
}

#[test]
fn statics_are_one_longer_than_dynamics() {
    let template = Counter::template();
    assert_eq!(template.statics.len(), template.slots.len() + 1);
    assert_eq!(
        template.statics,
        &[
            "<div><span>",
            ": ",
            "</span><button phx-click=\"inc\">+</button></div>"
        ]
    );
}

#[test]
fn template_is_single_root_with_stable_fingerprint() {
    let template = Counter::template();
    assert!(template.root);
    // Same statics -> same fingerprint on every expansion.
    let again = Counter::template();
    assert_eq!(template.fingerprint, again.fingerprint);
    assert_ne!(template.fingerprint, 0);
}

#[test]
fn full_render_interleaves_statics_and_escaped_dynamics() {
    let template = Counter::template();
    let html = template.render_flat(&assigns(7, "A<B"));
    assert_eq!(
        html,
        "<div><span>A&lt;B: 7</span><button phx-click=\"inc\">+</button></div>"
    );
}

#[test]
fn untracked_render_fills_every_slot() {
    let template = Counter::template();
    let dynamics = template.render_dynamics(&assigns(1, "C"), &Changed::AllChanged, false);
    assert_eq!(dynamics, vec![Some("C".to_owned()), Some("1".to_owned())]);
}

#[test]
fn tracked_render_nils_unchanged_slots() {
    let template = Counter::template();
    let changed = Changed::Keys(["count"].into_iter().collect());
    let dynamics = template.render_dynamics(&assigns(2, "C"), &changed, true);
    assert_eq!(dynamics, vec![None, Some("2".to_owned())]);

    let nothing = Changed::Keys(Default::default());
    let dynamics = template.render_dynamics(&assigns(2, "C"), &nothing, true);
    assert_eq!(dynamics, vec![None, None]);
}

#[test]
fn raw_opts_out_of_escaping() {
    let mut out = String::new();
    Raw("<b>x</b>").to_html(&mut out);
    assert_eq!(out, "<b>x</b>");
    let mut escaped = String::new();
    "<b>&</b>".to_html(&mut escaped);
    assert_eq!(escaped, "&lt;b&gt;&amp;&lt;/b&gt;");
}

#[test]
fn live_event_decodes_names_payloads_and_renames() {
    let empty_term = Term::map_from_pairs(vec![]);
    let empty = Payload::decode_ref(TermRef::new(&empty_term)).unwrap();
    assert!(Payload::decode_ref(TermRef::new(&Term::nil())).is_err());
    assert_eq!(
        CounterEvent::decode_event("inc", &empty).unwrap(),
        CounterEvent::Inc
    );
    assert_eq!(
        CounterEvent::decode_event("reset-now", &empty).unwrap(),
        CounterEvent::Reset
    );

    let payload_term = Term::map_from_pairs(vec![(Term::binary(b"value".to_vec()), Term::int(41))]);
    let payload = Payload::decode_ref(TermRef::new(&payload_term)).unwrap();
    assert_eq!(
        CounterEvent::decode_event("set", &payload).unwrap(),
        CounterEvent::Set { value: 41 }
    );

    let unknown = CounterEvent::decode_event("nope", &empty);
    assert!(matches!(unknown, Err(ViewError::UnknownEvent(name)) if name == "nope"));
    let missing = CounterEvent::decode_event("set", &empty);
    assert!(missing.is_err());
}

/// Drive the erased registry path with the exact term shape the adapter
/// passes: the assigns map including `__changed__` (atom-keyed).
#[test]
fn registry_render_dynamics_honors_changed_map_terms() {
    let registration = registry::lookup("counter").expect("counter registered");

    let (statics, fingerprint, root) = (registration.vtable.template)();
    assert_eq!(statics.len(), 3);
    assert!(root);
    assert_ne!(fingerprint, 0);

    // Assigns term as Phoenix hands it to render/1: typed fields plus
    // __changed__ (here: only count changed).
    let mut changed: HashMap<Atom, OwnedTerm> = HashMap::new();
    changed.insert(atom("count"), OwnedTerm::encode(&true));
    let mut assigns_map: HashMap<Atom, OwnedTerm> = HashMap::new();
    assigns_map.insert(atom("count"), OwnedTerm::encode(&5_i64));
    assigns_map.insert(atom("label"), OwnedTerm::encode(&"Count".to_owned()));
    assigns_map.insert(atom("__changed__"), OwnedTerm::encode(&changed));
    assigns_map.insert(
        atom("__dreamvm_view__"),
        OwnedTerm::encode(&"counter".to_owned()),
    );
    let assigns_term = dreamvm_native::bif::encode_return(OwnedTerm::encode(&assigns_map));

    // Tracked render: only the count slot re-renders.
    let tracked = (registration.vtable.render_dynamics)(&assigns_term, true).unwrap();
    assert_eq!(tracked, vec![None, Some("5".to_owned())]);

    // Fingerprint-mismatch full render (dynamic.(false)): every slot.
    let full = (registration.vtable.render_dynamics)(&assigns_term, false).unwrap();
    assert_eq!(full, vec![Some("Count".to_owned()), Some("5".to_owned())]);
}

/// `__changed__: nil` means "always render" even when tracking is on.
#[test]
fn registry_render_treats_nil_changed_as_all_changed() {
    let registration = registry::lookup("counter").expect("counter registered");

    let mut assigns_map: HashMap<Atom, OwnedTerm> = HashMap::new();
    assigns_map.insert(atom("count"), OwnedTerm::encode(&9_i64));
    assigns_map.insert(atom("label"), OwnedTerm::encode(&"N".to_owned()));
    assigns_map.insert(atom("__changed__"), OwnedTerm::encode(&Option::<i64>::None));
    let assigns_term = dreamvm_native::bif::encode_return(OwnedTerm::encode(&assigns_map));

    let dynamics = (registration.vtable.render_dynamics)(&assigns_term, true).unwrap();
    assert_eq!(dynamics, vec![Some("N".to_owned()), Some("9".to_owned())]);
}
