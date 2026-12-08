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
#[path = "lifecycle/unaligned.rs"]
mod unaligned;

use std::collections::HashMap;
use std::sync::mpsc;
use std::time::Duration;

use dreamvm::imports::beam_module;
use dreamvm::messaging::ReplyTo;
use dreamvm::prelude::*;
use dreamvm_host_runtime::dev_reload::{DevCrateReloadReport, DevReloadError};

const TIMEOUT: Duration = Duration::from_secs(10);

type Header = (Vec<String>, i64, bool);
type Ready = (
    Atom,
    Atom,
    HashMap<Atom, OwnedTerm>,
    Vec<u64>,
    Atom,
    u64,
    Vec<u64>,
    Vec<OwnedTerm>,
);

type StreamOp = (Atom, Atom, i64, Vec<(String, Vec<String>)>, Vec<OwnedTerm>);
type StreamDescriptor = (Atom, Atom, Vec<String>, i64, i64);

#[derive(Encode, Clone, Copy)]
struct Counts {
    count: i64,
    total: i64,
}

#[beam_module("dreamvm_liveview")]
mod stream_view {
    #[import]
    pub(super) fn render_dynamics_paired(
        key: String,
        assigns: HashMap<Atom, OwnedTerm>,
        track: bool,
        render_gen: u64,
    ) -> Vec<OwnedTerm>;
}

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
    ) -> Ready;
    #[import]
    pub(super) fn handle_event(
        key: String,
        name: String,
        payload: HashMap<String, String>,
        assigns: HashMap<Atom, i64>,
    ) -> Ready;
    #[import]
    pub(super) fn template_paired(key: String, render_gen: u64) -> Header;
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

/// A view that inserts a row after its suspended `add` event receives a reply.
fn gated_view(field: &str) -> String {
    let tag = if field == "count" { "li" } else { "article" };
    format!(
        r##"use dreamvm::prelude::*;
use dreamvm_liveview::prelude::*;
#[derive(Encode, Decode, Request)]
#[reply(i64)]
pub enum Gate {{ Amount }}
#[derive(Assigns)]
pub struct Row {{ pub value: i64 }}
impl StreamRow for Row {{
    const TEMPLATE: &'static Template<Self> =
        heex!(Self, "<{tag} id={{@stream_dom_id}}>{{@value}}</{tag}>");
}}
#[derive(Assigns)]
pub struct Page {{ pub {field}: i64, pub items: LiveStream<Row> }}
#[derive(LiveEvent)]
pub enum Event {{ Add }}
pub struct Gated;
impl LiveView for Gated {{
    const NAME: &'static str = "gated";
    type Assigns = Page;
    type Event = Event;
    type Info = NoInfo;
    fn template() -> &'static Template<Page> {{
        heex!(Page, r#"<div id="{field}" phx-update="stream">{{@items}}</div>"#)
    }}
    fn mount(_: Payload<'_>, _: Payload<'_>, _: Payload<'_>, _: &MountCtx<'_>)
        -> Result<ViewStep<Page>, ViewError> {{
        Ok(ViewReady::new(Page {{ {field}: 1, items: LiveStream::new() }})
            .stream(Page::ITEMS, [("row-1", Row {{ value: 1 }})], StreamInsert::default())?
            .into())
    }}
    async fn handle_event(event: Event, mut page: Page, ctx: &mut ViewCtx<'_>)
        -> Result<ViewReady<Page>, LiveViewError> {{
        let Event::Add = event;
        page.{field} += ctx
            .call(atom("gate"), Gate::Amount, std::time::Duration::from_secs(120))
            .await?;
        let value = page.{field};
        Ok(ViewReady::new(page)
            .stream_insert(Page::ITEMS, "row-2", Row {{ value }}, StreamInsert::default())?)
    }}
}}
register_live_view!(Gated);
"##
    )
}

#[derive(Encode, Decode, Request)]
#[reply(i64)]
enum Gate {
    Amount,
}

/// Hands each caller's reply handle to the test.
struct GateService(mpsc::Sender<ReplyTo>);

impl TypedGenServer for GateService {
    type Calls = Gate;
    type Cast = NoMessage;
    type Info = NoMessage;
}

impl HandleCall<Gate> for GateService {
    fn handle_call(&mut self, _: Gate, ctx: &mut ServiceContext<'_>) -> TypedCallReply<i64, Self> {
        self.0.send(ctx.take_reply_to().unwrap()).unwrap();
        TypedCallReply::NoReply
    }
}

fn mount(vm: &Vm, name: &str) -> Option<Ready> {
    let empty = HashMap::new;
    view::mount_blocking(
        vm.node(),
        name.into(),
        empty(),
        empty(),
        empty(),
        empty(),
        true,
        TIMEOUT,
    )
    .ok()
}

/// The `RenderGen` a socket mounted now carries, if the view is served.
fn generation(vm: &Vm, name: &str) -> Option<u64> {
    mount(vm, name).map(|ready| ready.5)
}

fn header(vm: &Vm, name: &str, render_gen: u64) -> Header {
    view::template_paired_blocking(vm.node(), name.into(), render_gen, TIMEOUT).unwrap()
}

/// What a socket carrying `render_gen` renders now.
fn paired(vm: &Vm, name: &str, render_gen: u64) -> Vec<String> {
    let assigns = Counts { count: 1, total: 2 };
    view::render_dynamics_paired_blocking(
        vm.node(),
        name.into(),
        assigns,
        false,
        render_gen,
        TIMEOUT,
    )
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
    let leaves = leaf::Leaves::new("..".as_ref(), scratch.path(), "reload");
    let vm = Vm::start_blocking(VmConfig::new().enable_dev_reload()).unwrap();

    // Loading other crates leaves each crate's views in service.
    let source = views(&[("alpha", "count"), ("alpha_extra", "count")]);
    let report = leaves.load("lv_alpha", &[("lib.rs", &source)]).unwrap();
    let mount = ("dreamvm_liveview".to_owned(), "mount".to_owned(), 6);
    assert!(report.updated_bifs.contains(&mount), "host routes views");
    let source = views(&[("beta", "total")]);
    leaves.load("lv_beta", &[("lib.rs", &source)]).unwrap();
    for name in ["alpha", "alpha_extra", "beta"] {
        assert!(generation(&vm, name).is_some(), "{name}");
    }
    assert_eq!(current(&vm, "alpha"), ["1"]);
    assert_eq!(current(&vm, "beta"), ["2"]);
    assert_eq!(unaligned::statics(&vm, "alpha"), ["<p>", "</p>"]);

    // A refused generation changes nothing, including its valid views.
    let taken = views(&[("beta", "count"), ("alpha", "count")]);
    refused(leaves.load("lv_beta", &[("lib.rs", &taken)]), "lv_alpha");
    let twice = views(&[("beta", "count"), ("beta", "count")]);
    refused(leaves.load("lv_beta", &[("lib.rs", &twice)]), "twice");
    assert_eq!(current(&vm, "beta"), ["2"]);

    // `{@count}` and `{@total}` share a fingerprint. A socket mounted before
    // the reload must keep rendering the field its assigns were built for.
    let old = generation(&vm, "alpha").unwrap();
    let old_extra = generation(&vm, "alpha_extra").unwrap();
    let source = views(&[("alpha", "total")]);
    leaves.load("lv_alpha", &[("lib.rs", &source)]).unwrap();
    let new = generation(&vm, "alpha").unwrap();
    assert_ne!(old, new);
    assert_eq!(header(&vm, "alpha", old), header(&vm, "alpha", new));
    assert_eq!(paired(&vm, "alpha", old), ["1"]);
    assert_eq!(paired(&vm, "alpha", new), ["2"]);
    assert_eq!(current(&vm, "alpha"), ["2"]);

    // The omitted view stops serving, but its old sockets still render.
    assert_eq!(generation(&vm, "alpha_extra"), None);
    assert_eq!(paired(&vm, "alpha_extra", old_extra), ["1"]);

    // Its name is free for another crate, under a new pairing number.
    let source = views(&[("beta", "total"), ("alpha_extra", "total")]);
    leaves.load("lv_beta", &[("lib.rs", &source)]).unwrap();
    let moved = generation(&vm, "alpha_extra").unwrap();
    assert_eq!(paired(&vm, "alpha_extra", moved), ["2"]);
    assert_eq!(paired(&vm, "alpha_extra", old_extra), ["1"]);

    suspended_callback_keeps_its_generation(&vm, &leaves);
    same_named_crates_in_one_registry_are_refused(&vm, &leaves);
    same_named_crates_in_two_registries_stay_apart(&vm, &leaves, scratch.path());
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// A suspended callback queues a row using the same template generation
/// that mounted its stream, even after a new row template is published.
fn suspended_callback_keeps_its_generation(vm: &Vm, leaves: &leaf::Leaves) {
    let (callers, waiting) = mpsc::channel();
    vm.node()
        .spawn_named_service_once_blocking(atom("gate"), GateService(callers))
        .unwrap();
    let load = |field| {
        let source = gated_view(field);
        leaves.load("lv_gated", &[("lib.rs", &source)]).unwrap();
    };
    load("count");
    let (_, _, old_assigns, _, _, old, _, initial) = mount(vm, "gated").unwrap();
    let (tag, name, old_fp, rows, _) = initial[0].decode::<StreamOp>().unwrap();
    assert_eq!((tag, name), (atom("stream"), atom("items")));
    assert_eq!(rows, [("row-1".into(), vec!["1".into()])]);
    std::thread::scope(|scope| {
        let callback = scope.spawn(|| {
            view::handle_event_blocking(
                vm.node(),
                "gated".into(),
                "add".into(),
                HashMap::new(),
                HashMap::from([(atom("count"), 1)]),
                Duration::from_secs(120),
            )
        });
        let reply_to = waiting.recv_timeout(TIMEOUT).unwrap();
        load("total");
        let (_, _, new_assigns, _, _, new, _, new_ops) = mount(vm, "gated").unwrap();
        assert_eq!(new_assigns[&atom("total")].as_i64(), Some(1));
        assert_ne!(old, new);
        let (_, _, new_fp, rows, _) = new_ops[0].decode::<StreamOp>().unwrap();
        assert_ne!(old_fp, new_fp);
        assert_eq!(rows, [("row-1".into(), vec!["1".into()])]);

        vm.node().reply(reply_to, 6_i64).unwrap();
        let (_, _, assigns, _, _, finished, _, ops) = callback.join().unwrap().unwrap();
        assert_eq!(assigns[&atom("count")].as_i64(), Some(7));
        assert_eq!(finished, old);
        type Insert = (Atom, Atom, i64, String, Vec<String>, Vec<OwnedTerm>);
        let insert = ops[0].decode::<Insert>().unwrap();
        assert_eq!(
            insert,
            (
                atom("insert"),
                atom("items"),
                old_fp,
                "row-2".into(),
                vec!["7".into()],
                vec![]
            )
        );

        for (generation, assigns, fp, tag) in [
            (old, old_assigns, old_fp, "li"),
            (new, new_assigns, new_fp, "article"),
        ] {
            let dynamics = stream_view::render_dynamics_paired_blocking(
                vm.node(),
                "gated".into(),
                assigns,
                false,
                generation,
                TIMEOUT,
            )
            .unwrap();
            let descriptor = dynamics[0].decode::<StreamDescriptor>().unwrap();
            assert_eq!(
                descriptor,
                (
                    atom("stream"),
                    atom("items"),
                    vec![format!("<{tag}"), ">".into(), format!("</{tag}>")],
                    fp,
                    0
                )
            );
        }
    });
}

/// One project can hold `native/lv_alpha` and `crates/lv_alpha`.
fn same_named_crates_in_one_registry_are_refused(vm: &Vm, leaves: &leaf::Leaves) {
    let alpha = generation(vm, "alpha").unwrap();
    let source = views(&[("delta", "count")]);
    let namesake = leaves.load_from("crates", "lv_alpha", &[("lib.rs", &source)]);
    refused(namesake, "a different crate named `lv_alpha`");
    assert_eq!(generation(vm, "alpha"), Some(alpha), "still the same code");
    assert_eq!(generation(vm, "delta"), None);
}

/// Two projects can each have a package called `lv_alpha`.
fn same_named_crates_in_two_registries_stay_apart(
    vm: &Vm,
    leaves: &leaf::Leaves,
    scratch: &std::path::Path,
) {
    let other = leaf::Leaves::new("..".as_ref(), scratch, "other");
    let source = views(&[("alpha", "count")]);
    let taken = other.load("lv_alpha", &[("lib.rs", &source)]);
    refused(taken, "a different crate named `lv_alpha`");
    let source = views(&[("gamma", "count")]);
    other.load("lv_alpha", &[("lib.rs", &source)]).unwrap();
    assert_eq!(current(vm, "alpha"), ["2"], "not retired by its namesake");
    let gamma = generation(vm, "gamma").unwrap();

    let source = views(&[("alpha", "count")]);
    leaves.load("lv_alpha", &[("lib.rs", &source)]).unwrap();
    assert_eq!(current(vm, "alpha"), ["1"]);
    assert_eq!(generation(vm, "gamma"), Some(gamma), "still the same code");

    // A registry's names are free once it is gone. Its code stays mapped.
    let source = views(&[("alpha", "count"), ("gamma", "total")]);
    refused(leaves.load("lv_alpha", &[("lib.rs", &source)]), "gamma");
    drop(other);
    leaves.load("lv_alpha", &[("lib.rs", &source)]).unwrap();
    assert_eq!(current(vm, "gamma"), ["2"]);
    assert_eq!(paired(vm, "gamma", gamma), ["1"]);
}
