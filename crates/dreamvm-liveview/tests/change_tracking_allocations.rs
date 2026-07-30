//! Allocation scaling regression for LiveView change tracking.

use std::alloc::System;
use std::collections::HashMap;

use dreamvm_liveview::prelude::*;
use dreamvm_liveview::registry;
use dreamvm_liveview::template::Dynamics;
use dreamvm_native::bif::{ReprView, Term, encode_return};
use dreamvm_native::codec::OwnedTerm;
use dreamvm_native::prelude::*;
use dreamvm_native::process::atom;
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

#[derive(Encode, Decode)]
struct AllocationAssigns {
    count: i64,
}

#[derive(LiveEvent)]
enum AllocationEvent {
    Noop,
}

#[derive(Decode)]
enum AllocationInfo {
    Noop,
}

struct AllocationView;

impl LiveView for AllocationView {
    const NAME: &'static str = "change-tracking-allocations";
    type Assigns = AllocationAssigns;
    type Event = AllocationEvent;
    type Info = AllocationInfo;

    fn template() -> &'static Template<AllocationAssigns> {
        heex!(AllocationAssigns, "<span>{@count}</span>")
    }

    fn mount(
        _params: Params,
        _session: Session,
        _ctx: &mut ViewCtx<'_>,
    ) -> Result<AllocationAssigns, ViewError> {
        Ok(AllocationAssigns { count: 0 })
    }

    fn handle_event(
        _event: AllocationEvent,
        _assigns: &mut AllocationAssigns,
        _ctx: &mut ViewCtx<'_>,
    ) -> Result<EventOutcome, ViewError> {
        Ok(EventOutcome::NoReply)
    }
}

register_live_view!(AllocationView);

fn assigns_with_changed_keys(key_count: usize) -> Term {
    let changed: HashMap<Atom, OwnedTerm> = (0..key_count)
        .map(|index| {
            (
                format!("unrelated_{index}").parse::<Atom>().unwrap(),
                OwnedTerm::encode(&true),
            )
        })
        .collect();
    let mut assigns: HashMap<Atom, OwnedTerm> = HashMap::new();
    assigns.insert(atom("count"), OwnedTerm::encode(&7_i64));
    assigns.insert(atom("__changed__"), OwnedTerm::encode(&changed));
    encode_return(OwnedTerm::encode(&assigns))
}

fn render_allocations(assigns: &Term) -> (Dynamics, usize) {
    let registration = registry::lookup(AllocationView::NAME).unwrap();
    let region = Region::new(GLOBAL);
    let dynamics = (registration.vtable.render_dynamics)(assigns, true).unwrap();
    let stats = region.change();
    (dynamics, stats.allocations + stats.reallocations)
}

fn changed_value(assigns: &Term) -> &Term {
    let ReprView::Map(map) = assigns.view() else {
        panic!("assigns stays a flat map");
    };
    map.iter()
        .find_map(|(key, value)| {
            key.as_atom()
                .is_some_and(|atom| atom.atom().as_str() == "__changed__")
                .then_some(value)
        })
        .unwrap()
}

#[test]
fn changed_key_count_does_not_add_per_key_allocations() {
    let one_key = assigns_with_changed_keys(1);
    let many_keys = assigns_with_changed_keys(64);
    assert!(matches!(changed_value(&one_key).view(), ReprView::Map(_)));
    assert!(matches!(
        changed_value(&many_keys).view(),
        ReprView::HamtMap(_)
    ));

    // Warm registry lookup and both map representation paths.
    let _ = render_allocations(&one_key);
    let _ = render_allocations(&many_keys);

    let (one_result, one_allocations) = render_allocations(&one_key);
    let (many_result, many_allocations) = render_allocations(&many_keys);
    assert_eq!(one_result, vec![None]);
    assert_eq!(many_result, one_result);
    assert_eq!(one_allocations, 2);
    assert_eq!(
        many_allocations, one_allocations,
        "one key allocated {one_allocations} times, 64 keys allocated \
         {many_allocations} times"
    );
}
