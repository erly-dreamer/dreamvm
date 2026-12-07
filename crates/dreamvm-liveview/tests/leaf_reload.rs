//! Several hot-reloaded leaf crates serving views at once. This binary does
//! not link `dreamvm-liveview`, like the `dreamvm` executable, so the host
//! supplies the `dreamvm_liveview` functions itself.

#![cfg(all(
    unix,
    debug_assertions,
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#![forbid(unsafe_code)]

#[path = "lifecycle/leaf.rs"]
mod leaf;

use std::collections::HashMap;
use std::time::Duration;

use dreamvm::imports::beam_module;
use dreamvm::prelude::*;
use dreamvm_host_runtime::dev_reload::{DevCrateReloadReport, DevReloadError};

const TIMEOUT: Duration = Duration::from_secs(10);

/// `{statics, fingerprint, root, render_gen}`, as the adapter's `render/1`
/// captures it in Phoenix's render closure.
type Header = (Vec<String>, i64, bool, u64);

#[derive(Encode, Clone, Copy)]
struct Counts {
    count: i64,
    total: i64,
}

#[beam_module("dreamvm_liveview")]
mod view {
    #[import]
    pub(super) fn mount(
        key: String,
        params: HashMap<String, String>,
        session: HashMap<String, String>,
        connect: HashMap<String, String>,
        connected: bool,
    ) -> OwnedTerm;
    #[import]
    pub(super) fn template_for_render(key: String) -> Header;
    #[import]
    pub(super) fn render_dynamics(key: String, assigns: Counts, track: bool) -> Vec<String>;
    #[import]
    pub(super) fn render_dynamics_paired(
        key: String,
        assigns: Counts,
        track: bool,
        render_gen: u64,
    ) -> Vec<String>;
}

/// A crate serving one view per `(name, field)`, each rendering that field.
fn views(list: &[(&str, &str)]) -> String {
    use std::fmt::Write as _;
    let mut source = "use dreamvm_liveview::prelude::*;\n\
         #[derive(Assigns)]\npub struct Counts { pub count: i64, pub total: i64 }\n"
        .to_owned();
    for (index, (name, field)) in list.iter().enumerate() {
        write!(
            source,
            r#"
pub struct View{index};
impl LiveView for View{index} {{
    const NAME: &'static str = {name:?};
    type Assigns = Counts;
    type Event = NoEvent;
    type Info = NoInfo;
    fn template() -> &'static Template<Counts> {{ heex!(Counts, "<p>{{@{field}}}</p>") }}
    fn mount(_: Payload<'_>, _: Payload<'_>, _: Payload<'_>, ctx: &MountCtx<'_>)
        -> Result<ViewStep<Counts>, ViewError> {{
        Ok(ctx.ready(Counts {{ count: 1, total: 2 }}))
    }}
    async fn handle_event(event: NoEvent, _: Counts, _: &mut ViewCtx<'_>)
        -> Result<ViewReady<Counts>, LiveViewError> {{ match event {{}} }}
}}
register_live_view!(View{index});
"#
        )
        .unwrap();
    }
    source
}

fn header(vm: &Vm, name: &str) -> Option<Header> {
    view::template_for_render_blocking(vm.node(), name.into(), TIMEOUT).ok()
}

fn mounts(vm: &Vm, name: &str) -> bool {
    let empty = HashMap::new;
    view::mount_blocking(
        vm.node(),
        name.into(),
        empty(),
        empty(),
        empty(),
        true,
        TIMEOUT,
    )
    .is_ok()
}

/// What Phoenix's closure over `header` renders now.
fn paired(vm: &Vm, name: &str, header: &Header) -> Vec<String> {
    let assigns = Counts { count: 1, total: 2 };
    view::render_dynamics_paired_blocking(vm.node(), name.into(), assigns, false, header.3, TIMEOUT)
        .unwrap()
}

fn current(vm: &Vm, name: &str) -> Vec<String> {
    let assigns = Counts { count: 1, total: 2 };
    view::render_dynamics_blocking(vm.node(), name.into(), assigns, false, TIMEOUT).unwrap()
}

#[track_caller]
fn refused(result: Result<DevCrateReloadReport, DevReloadError>, why: &str) {
    match result {
        Err(DevReloadError::Loader(message)) if message.contains(why) => {}
        other => panic!("expected a refusal containing {why:?}, got {other:?}"),
    }
}

#[test]
fn leaf_views_reload_independently_and_keep_old_render_closures() {
    let scratch = tempfile::tempdir().unwrap();
    let leaves = leaf::Leaves::new(scratch.path());
    let vm = Vm::start_blocking(VmConfig::new().enable_dev_reload()).unwrap();

    // Loading other crates leaves each crate's views in service.
    let source = views(&[("alpha", "count"), ("alpha_extra", "count")]);
    let report = leaves.load("lv_alpha", &[("lib.rs", &source)]).unwrap();
    let mount = ("dreamvm_liveview".to_owned(), "mount".to_owned(), 5);
    assert!(report.updated_bifs.contains(&mount), "host routes views");
    let source = views(&[("beta", "total")]);
    leaves.load("lv_beta", &[("lib.rs", &source)]).unwrap();
    for name in ["alpha", "alpha_extra", "beta"] {
        assert!(mounts(&vm, name), "{name}");
    }
    assert_eq!(current(&vm, "alpha"), ["1"]);
    assert_eq!(current(&vm, "beta"), ["2"]);

    // A refused generation changes nothing, including its valid views.
    let taken = views(&[("beta", "count"), ("alpha", "count")]);
    refused(leaves.load("lv_beta", &[("lib.rs", &taken)]), "lv_alpha");
    let twice = views(&[("beta", "count"), ("beta", "count")]);
    refused(leaves.load("lv_beta", &[("lib.rs", &twice)]), "twice");
    assert_eq!(current(&vm, "beta"), ["2"]);

    // `{@count}` and `{@total}` share a fingerprint. A closure made before the
    // reload must keep rendering the field its assigns were built for.
    let old = header(&vm, "alpha").unwrap();
    let old_extra = header(&vm, "alpha_extra").unwrap();
    let source = views(&[("alpha", "total")]);
    leaves.load("lv_alpha", &[("lib.rs", &source)]).unwrap();
    let new = header(&vm, "alpha").unwrap();
    assert_eq!((&old.0, old.1, old.2), (&new.0, new.1, new.2));
    assert_ne!(old.3, new.3);
    assert_eq!(paired(&vm, "alpha", &old), ["1"]);
    assert_eq!(paired(&vm, "alpha", &new), ["2"]);
    assert_eq!(current(&vm, "alpha"), ["2"]);

    // The omitted view stops serving, but its old closure still renders.
    assert!(!mounts(&vm, "alpha_extra"));
    assert_eq!(header(&vm, "alpha_extra"), None);
    assert_eq!(paired(&vm, "alpha_extra", &old_extra), ["1"]);

    // Its name is free for another crate, under a new pairing number.
    let source = views(&[("beta", "total"), ("alpha_extra", "total")]);
    leaves.load("lv_beta", &[("lib.rs", &source)]).unwrap();
    let moved = header(&vm, "alpha_extra").unwrap();
    assert_eq!(paired(&vm, "alpha_extra", &moved), ["2"]);
    assert_eq!(paired(&vm, "alpha_extra", &old_extra), ["1"]);

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
