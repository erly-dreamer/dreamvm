//! Allocation regression for borrowed LiveView BIF string arguments.

use std::alloc::System;
use std::sync::Mutex;

use dreamvm_liveview::bifs;
use dreamvm_liveview::prelude::*;
use dreamvm_native::__private::error::NativeOutcome;
use dreamvm_native::bif::Term;
use dreamvm_native::prelude::{Decode, Encode};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;
static ALLOC_LOCK: Mutex<()> = Mutex::new(());

#[derive(Encode, Decode)]
struct EmptyAssigns;

#[derive(LiveEvent)]
enum EmptyEvent {
    Noop,
}

#[derive(Decode)]
enum EmptyInfo {
    Noop,
}

struct AllocationView;

impl LiveView for AllocationView {
    const NAME: &'static str = "bif-string-allocation-view";
    type Assigns = EmptyAssigns;
    type Event = EmptyEvent;
    type Info = EmptyInfo;

    fn template() -> &'static Template<EmptyAssigns> {
        static TEMPLATE: Template<EmptyAssigns> = Template {
            statics: &[""],
            slots: &[],
            fingerprint: 42,
            root: false,
        };
        &TEMPLATE
    }

    fn mount(
        _params: Params,
        _session: Session,
        _ctx: &mut ViewCtx<'_>,
    ) -> Result<EmptyAssigns, ViewError> {
        Ok(EmptyAssigns)
    }

    fn handle_event(
        _event: EmptyEvent,
        _assigns: &mut EmptyAssigns,
        _ctx: &mut ViewCtx<'_>,
    ) -> Result<EventOutcome, ViewError> {
        Ok(EventOutcome::NoReply)
    }
}

register_live_view!(AllocationView);

fn dispatch_template(view_key: &Term) -> (NativeOutcome, usize) {
    let region = Region::new(GLOBAL);
    let outcome = bifs::template_shim(std::slice::from_ref(view_key));
    let stats = region.change();
    (outcome, stats.allocations + stats.reallocations)
}

#[test]
fn template_dispatch_borrows_the_view_key_without_a_decode_buffer() {
    let _guard = ALLOC_LOCK.lock().unwrap();
    let view_key = Term::binary(AllocationView::NAME.as_bytes().to_vec());

    let _ = dispatch_template(&view_key);
    let (outcome, allocations) = dispatch_template(&view_key);

    let NativeOutcome::Return(result) = outcome else {
        panic!("template dispatch must return");
    };
    let fields = result.as_tuple().expect("template tuple");
    assert_eq!(fields.len(), 3);
    assert_eq!(fields[1].as_int(), Some(42));
    // `template/1` hands back the `heex!` statics as the
    // `&'static [&'static str]` they already are, so dispatch borrows them
    // instead of collecting an intermediate `Vec<String>` first. Collecting
    // would cost at least two more allocations for this one-segment template
    // (the `Vec`, plus a `String` per segment), so either accepted value below
    // still fails if the borrow is lost.
    //
    // Two values are accepted because the steady state depends on how terms
    // store cons cells, which is a Cargo feature rather than a property of this
    // crate: 5 with safe per-cell `Box`es, 6 with
    // `dreamvm-term/unsafe-arena`. Workspace feature unification turns that
    // feature on, so a single pinned number passes under
    // `cargo test -p dreamvm-liveview` and fails under `--workspace`.
    assert!(
        matches!(allocations, 5 | 6),
        "template dispatch allocated {allocations} times; expected 5 (safe cons \
         cells) or 6 (dreamvm-term/unsafe-arena)"
    );
}
