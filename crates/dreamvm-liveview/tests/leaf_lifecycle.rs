//! The lifecycle contract against a view served by a hot-reloaded leaf crate.
//! This binary links `dreamvm-liveview` but registers no view of its own.

#![cfg(all(
    unix,
    debug_assertions,
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#![forbid(unsafe_code)]

#[path = "lifecycle/driver.rs"]
mod driver;
#[path = "lifecycle/leaf.rs"]
mod leaf;
#[path = "lifecycle/protocol.rs"]
mod protocol;
#[path = "lifecycle/unaligned.rs"]
mod unaligned;

use std::collections::HashMap;
use std::time::Duration;

use dreamvm::codec::ExceptionClass;
use dreamvm::imports::{ImportError, beam_module};
use dreamvm::prelude::*;

const TIMEOUT: Duration = Duration::from_secs(10);

type Header = (Vec<String>, i64, bool);

#[beam_module("dreamvm_liveview")]
#[allow(clippy::too_many_arguments)]
mod view {
    #[import]
    pub(super) fn mount(
        key: String,
        params: HashMap<String, String>,
        session: HashMap<String, String>,
        connect: HashMap<String, String>,
        assigns: HashMap<String, String>,
        connected: bool,
    ) -> OwnedTerm;
    #[import]
    pub(super) fn template(key: String) -> Header;
    #[import]
    pub(super) fn template_paired(key: String, render_gen: u64) -> Header;
    #[import]
    pub(super) fn render_dynamics(
        key: String,
        assigns: HashMap<String, String>,
        track: bool,
    ) -> OwnedTerm;
    #[import]
    pub(super) fn render_dynamics_paired(
        key: String,
        assigns: HashMap<String, String>,
        track: bool,
        render_gen: u64,
    ) -> OwnedTerm;
}

#[track_caller]
fn unserved<T: std::fmt::Debug>(result: Result<T, ImportError>) {
    match result {
        Err(ImportError::Raised(exception)) => {
            assert_eq!(exception.class, ExceptionClass::Error);
            assert_eq!(exception.reason.decode::<Atom>().unwrap(), atom("badarg"));
        }
        other => panic!("expected badarg, got {other:?}"),
    }
}

/// `dev` opted into hot reload and `plain` did not, in the same process.
fn assert_only_the_opted_in_vm_serves_leaves(dev: &Vm, plain: &Vm, render_gen: u64) {
    const VIEW: &str = "lifecycle";
    let header = view::template_blocking(dev.node(), VIEW.into(), TIMEOUT).unwrap();
    let paired = view::template_paired_blocking(dev.node(), VIEW.into(), render_gen, TIMEOUT);
    assert_eq!(paired.unwrap(), header);

    let node = plain.node();
    let empty = HashMap::new;
    unserved(view::mount_blocking(
        node,
        VIEW.into(),
        empty(),
        empty(),
        empty(),
        empty(),
        true,
        TIMEOUT,
    ));
    unserved(view::template_blocking(node, VIEW.into(), TIMEOUT));
    unserved(view::template_paired_blocking(
        node,
        VIEW.into(),
        render_gen,
        TIMEOUT,
    ));
    unserved(view::render_dynamics_blocking(
        node,
        VIEW.into(),
        empty(),
        false,
        TIMEOUT,
    ));
    unserved(view::render_dynamics_paired_blocking(
        node,
        VIEW.into(),
        empty(),
        false,
        render_gen,
        TIMEOUT,
    ));
}

#[test]
fn leaf_callbacks_await_on_the_phoenix_process() {
    let scratch = tempfile::tempdir().unwrap();
    let leaves = leaf::Leaves::new("..".as_ref(), scratch.path(), "lifecycle");
    let vm = Vm::start_blocking(VmConfig::new().enable_dev_reload()).unwrap();
    let lifecycle = [
        ("lib.rs", "pub mod protocol;\npub mod view;\n"),
        ("protocol.rs", include_str!("lifecycle/protocol.rs")),
        ("view.rs", include_str!("lifecycle/view.rs")),
    ];
    let report = leaves.load("lv_lifecycle", &lifecycle).unwrap();
    assert_eq!(report.changed_liveviews.len(), 1);
    assert_eq!(report.changed_liveviews[0].0, "lifecycle");
    let render_gen = driver::assert_lifecycle(&vm, "leaf", scratch.path());
    assert_ne!(render_gen, 0);
    let plain = Vm::start_blocking(VmConfig::new()).unwrap();
    assert_only_the_opted_in_vm_serves_leaves(&vm, &plain, render_gen);
    assert_eq!(plain.stop_blocking(), ShutdownOutcome::Drained);
    assert_eq!(
        unaligned::statics(&vm, "lifecycle").first(),
        Some(&"<main>".to_owned())
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
