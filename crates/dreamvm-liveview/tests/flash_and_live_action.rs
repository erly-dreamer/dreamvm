//! Flash ops: FIFO ordering, sync-to-async carry-through, and clear semantics.
//! Live action: propagation from host assigns to `MountCtx::live_action()`.
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::time::Duration;

use dreamvm::imports::beam_module;
use dreamvm::prelude::*;
use dreamvm_liveview::InternalRoute;
use dreamvm_liveview::prelude::*;

const TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Assigns, Encode, Decode, Clone, Debug, PartialEq)]
struct FlashAssigns {
    action: String,
    payload: Vec<String>,
}

#[derive(LiveEvent)]
enum FlashEvent {
    Noop,
}

struct FlashView;

impl LiveView for FlashView {
    const NAME: &'static str = "flash_view";
    type Assigns = FlashAssigns;
    type Event = FlashEvent;
    type Info = FlashEvent;

    fn template() -> &'static Template<FlashAssigns> {
        heex!(FlashAssigns, "<p>{@action}</p>")
    }

    fn mount(
        params: Payload<'_>,
        _: Payload<'_>,
        _: Payload<'_>,
        ctx: &MountCtx<'_>,
    ) -> Result<ViewStep<Self::Assigns>, ViewError> {
        let action: String = params.get("action")?;
        match action.as_str() {
            "fifo" => {
                ctx.put_flash("info", "first")?;
                ctx.put_flash("error", "second")?;
                ctx.put_flash("info", "third")?;
            }
            "clear_all" => {
                ctx.put_flash("info", "before")?;
                ctx.clear_flash()?;
                ctx.put_flash("info", "after")?;
            }
            "clear_key" => {
                ctx.put_flash("info", "keep")?;
                ctx.put_flash("error", "gone")?;
                ctx.clear_flash_key("error")?;
            }
            "async_carry" => {
                ctx.put_flash("info", "sync_first")?;
                return Ok(ctx.async_step(move |ctx| {
                    Box::pin(async move {
                        ctx.put_flash("info", "async_second")?;
                        Ok(ViewReady::new(FlashAssigns {
                            action: "async_carry".into(),
                            payload: vec![],
                        }))
                    })
                }));
            }
            "ctx_put_then_builder_clear" => {
                ctx.put_flash("info", "doomed")?;
                return Ok(ViewReady::new(FlashAssigns {
                    action: "ctx_put_then_builder_clear".into(),
                    payload: vec![],
                })
                .clear_flash()?
                .into());
            }
            "post_async_flash" => {
                ctx.put_flash("info", "pre_async")?;
                let step = ctx.async_step(move |ctx| {
                    Box::pin(async move {
                        ctx.put_flash("info", "in_async")?;
                        Ok(ViewReady::new(FlashAssigns {
                            action: "post_async_flash".into(),
                            payload: vec![],
                        }))
                    })
                });
                ctx.put_flash("info", "post_async")?;
                return Ok(step);
            }
            "async_clear_after_step" => {
                ctx.put_flash("info", "doomed")?;
                let step = ctx.async_step(move |_ctx| {
                    Box::pin(async move {
                        Ok(ViewReady::new(FlashAssigns {
                            action: "async_clear_after_step".into(),
                            payload: vec![],
                        }))
                    })
                });
                ctx.clear_flash()?;
                return Ok(step);
            }
            "discarded_flash_mount_ctx_ready" => {
                let big = "a".repeat(60_000);
                for _ in 0..10 {
                    ctx.put_flash("info", &big)?;
                }
                ctx.clear_flash()?;
            }
            "discarded_flash_cross_stage" => {
                let big = "a".repeat(60_000);
                for _ in 0..10 {
                    ctx.put_flash("info", &big)?;
                }
                ctx.clear_flash()?;
                return Ok(ctx.async_step(move |ctx| {
                    Box::pin(async move {
                        let big = "b".repeat(60_000);
                        for _ in 0..10 {
                            ctx.put_flash("info", &big)?;
                        }
                        Ok(ViewReady::new(FlashAssigns {
                            action: "discarded_flash_cross_stage".into(),
                            payload: vec![],
                        }))
                    })
                }));
            }
            "discarded_flash_cross_stage_control" => {
                return Ok(ctx.async_step(move |ctx| {
                    Box::pin(async move {
                        let big = "b".repeat(60_000);
                        for _ in 0..10 {
                            ctx.put_flash("info", &big)?;
                        }
                        Ok(ViewReady::new(FlashAssigns {
                            action: "discarded_flash_cross_stage_control".into(),
                            payload: vec![],
                        }))
                    })
                }));
            }
            "discarded_flash_builder" => {
                let payload: Vec<String> = (0..10).map(|_| "p".repeat(50_000)).collect();
                let big = "a".repeat(60_000);
                let mut vr = ViewReady::new(FlashAssigns {
                    action: "discarded_flash_builder".into(),
                    payload,
                });
                for _ in 0..10 {
                    vr = vr.put_flash("info", &big)?;
                }
                return Ok(vr.clear_flash()?.into());
            }
            "discarded_flash_builder_control" => {
                let payload: Vec<String> = (0..10).map(|_| "p".repeat(50_000)).collect();
                return Ok(ViewReady::new(FlashAssigns {
                    action: "discarded_flash_builder_control".into(),
                    payload,
                })
                .clear_flash()?
                .into());
            }
            _ => {}
        }
        Ok(ctx.ready(FlashAssigns {
            action,
            payload: vec![],
        }))
    }

    async fn handle_event(
        _: FlashEvent,
        assigns: FlashAssigns,
        _: &mut ViewCtx<'_>,
    ) -> Result<ViewReady<Self::Assigns>, LiveViewError> {
        Ok(ViewReady::new(assigns))
    }
}

register_live_view!(FlashView);

#[beam_module("dreamvm_liveview")]
#[allow(clippy::too_many_arguments)]
mod view {
    #[import]
    pub(super) fn mount(
        key: String,
        params: HashMap<String, String>,
        session: HashMap<String, String>,
        connect: HashMap<String, String>,
        assigns: HashMap<Atom, OwnedTerm>,
        connected: bool,
    ) -> (
        Atom,
        Atom,
        FlashAssigns,
        Vec<OwnedTerm>,
        Atom,
        u64,
        Vec<OwnedTerm>,
        Vec<OwnedTerm>,
    );
}

fn mount_with_action(vm: &Vm, action: &str) -> Vec<OwnedTerm> {
    let (tag, _, _, _, _, _, flash_ops, _) = view::mount_blocking(
        vm.node(),
        "flash_view".into(),
        HashMap::from([("action".to_owned(), action.to_owned())]),
        HashMap::new(),
        HashMap::new(),
        HashMap::new(),
        true,
        TIMEOUT,
    )
    .unwrap();
    assert_eq!(tag, atom("ready"));
    flash_ops
}

fn decode_flash_put(term: &OwnedTerm) -> (String, String) {
    term.decode::<(String, String)>().unwrap()
}

#[test]
fn flash_ops_fifo_ordering() {
    let vm = Vm::start_blocking(VmConfig::new()).unwrap();
    let ops = mount_with_action(&vm, "fifo");
    assert_eq!(ops.len(), 3);
    assert_eq!(decode_flash_put(&ops[0]), ("info".into(), "first".into()));
    assert_eq!(decode_flash_put(&ops[1]), ("error".into(), "second".into()));
    assert_eq!(decode_flash_put(&ops[2]), ("info".into(), "third".into()));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn clear_flash_replaces_prior_ops() {
    let vm = Vm::start_blocking(VmConfig::new()).unwrap();
    let ops = mount_with_action(&vm, "clear_all");
    assert_eq!(ops.len(), 2);
    let first: Atom = ops[0].decode().unwrap();
    assert_eq!(first, atom("clear"));
    assert_eq!(decode_flash_put(&ops[1]), ("info".into(), "after".into()));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn clear_flash_key_removes_specific_key() {
    let vm = Vm::start_blocking(VmConfig::new()).unwrap();
    let ops = mount_with_action(&vm, "clear_key");
    assert_eq!(ops.len(), 3);
    assert_eq!(decode_flash_put(&ops[0]), ("info".into(), "keep".into()));
    assert_eq!(decode_flash_put(&ops[1]), ("error".into(), "gone".into()));
    let (clear_atom, key): (Atom, String) = ops[2].decode().unwrap();
    assert_eq!(clear_atom, atom("clear"));
    assert_eq!(key, "error");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn sync_flash_carries_into_async_step() {
    let vm = Vm::start_blocking(VmConfig::new()).unwrap();
    let ops = mount_with_action(&vm, "async_carry");
    assert_eq!(ops.len(), 2);
    assert_eq!(
        decode_flash_put(&ops[0]),
        ("info".into(), "sync_first".into())
    );
    assert_eq!(
        decode_flash_put(&ops[1]),
        ("info".into(), "async_second".into())
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn sync_ctx_flash_then_builder_clear_emits_only_clear() {
    let vm = Vm::start_blocking(VmConfig::new()).unwrap();
    let ops = mount_with_action(&vm, "ctx_put_then_builder_clear");
    assert_eq!(ops.len(), 1);
    let first: Atom = ops[0].decode().unwrap();
    assert_eq!(first, atom("clear"));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn post_async_step_flash_is_preserved() {
    let vm = Vm::start_blocking(VmConfig::new()).unwrap();
    let ops = mount_with_action(&vm, "post_async_flash");
    assert_eq!(ops.len(), 3);
    assert_eq!(
        decode_flash_put(&ops[0]),
        ("info".into(), "pre_async".into())
    );
    assert_eq!(
        decode_flash_put(&ops[1]),
        ("info".into(), "post_async".into())
    );
    assert_eq!(
        decode_flash_put(&ops[2]),
        ("info".into(), "in_async".into())
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn mount_ctx_put_then_async_step_then_clear_emits_only_clear() {
    let vm = Vm::start_blocking(VmConfig::new()).unwrap();
    let ops = mount_with_action(&vm, "async_clear_after_step");
    assert_eq!(ops.len(), 1);
    let first: Atom = ops[0].decode().unwrap();
    assert_eq!(first, atom("clear"));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn discarded_flash_cross_stage_exceeds_output_budget() {
    let vm = Vm::start_blocking(VmConfig::new()).unwrap();
    let result = view::mount_blocking(
        vm.node(),
        "flash_view".into(),
        HashMap::from([(
            "action".to_owned(),
            "discarded_flash_cross_stage".to_owned(),
        )]),
        HashMap::new(),
        HashMap::new(),
        HashMap::new(),
        true,
        TIMEOUT,
    );
    assert!(
        result.is_err(),
        "cross-stage discarded flash cost must trigger LimitExceeded"
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn discarded_flash_mount_ctx_ready_succeeds() {
    let vm = Vm::start_blocking(VmConfig::new()).unwrap();
    let _ops = mount_with_action(&vm, "discarded_flash_mount_ctx_ready");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn discarded_flash_cross_stage_control_succeeds() {
    let vm = Vm::start_blocking(VmConfig::new()).unwrap();
    let _ops = mount_with_action(&vm, "discarded_flash_cross_stage_control");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn discarded_flash_builder_exceeds_output_budget() {
    let vm = Vm::start_blocking(VmConfig::new()).unwrap();
    let result = view::mount_blocking(
        vm.node(),
        "flash_view".into(),
        HashMap::from([("action".to_owned(), "discarded_flash_builder".to_owned())]),
        HashMap::new(),
        HashMap::new(),
        HashMap::new(),
        true,
        TIMEOUT,
    );
    assert!(
        result.is_err(),
        "builder discarded flash cost must trigger LimitExceeded"
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn discarded_flash_builder_control_succeeds() {
    let vm = Vm::start_blocking(VmConfig::new()).unwrap();
    let _ops = mount_with_action(&vm, "discarded_flash_builder_control");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

// -- live_action --

#[derive(Assigns, Encode, Decode, Clone, Debug, PartialEq)]
struct ActionAssigns {
    action_name: String,
}

struct ActionView;

impl LiveView for ActionView {
    const NAME: &'static str = "action_view";
    type Assigns = ActionAssigns;
    type Event = FlashEvent;
    type Info = FlashEvent;

    fn template() -> &'static Template<ActionAssigns> {
        heex!(ActionAssigns, "<p>{@action_name}</p>")
    }

    fn mount(
        _: Payload<'_>,
        _: Payload<'_>,
        _: Payload<'_>,
        ctx: &MountCtx<'_>,
    ) -> Result<ViewStep<Self::Assigns>, ViewError> {
        let action_name = ctx.live_action().unwrap_or("none").to_owned();
        Ok(ViewStep::ready(ActionAssigns { action_name }))
    }

    fn handle_params(
        _: Payload<'_>,
        _: InternalRoute,
        _: ActionAssigns,
        ctx: &MountCtx<'_>,
    ) -> Result<ViewStep<Self::Assigns>, ViewError> {
        let action_name = ctx.live_action().unwrap_or("none").to_owned();
        Ok(ViewStep::ready(ActionAssigns { action_name }))
    }

    async fn handle_event(
        _: FlashEvent,
        _assigns: ActionAssigns,
        ctx: &mut ViewCtx<'_>,
    ) -> Result<ViewReady<Self::Assigns>, LiveViewError> {
        let action_name = ctx.live_action().unwrap_or("none").to_owned();
        Ok(ViewReady::new(ActionAssigns { action_name }))
    }

    async fn handle_info(
        _: FlashEvent,
        _assigns: ActionAssigns,
        ctx: &mut ViewCtx<'_>,
    ) -> Result<ViewReady<Self::Assigns>, LiveViewError> {
        let action_name = ctx.live_action().unwrap_or("none").to_owned();
        Ok(ViewReady::new(ActionAssigns { action_name }))
    }
}

register_live_view!(ActionView);

#[beam_module("dreamvm_liveview")]
#[allow(clippy::too_many_arguments)]
mod action_view_bif {
    #[import]
    pub(super) fn mount(
        key: String,
        params: HashMap<String, String>,
        session: HashMap<String, String>,
        connect: HashMap<String, String>,
        assigns: HashMap<Atom, OwnedTerm>,
        connected: bool,
    ) -> (
        Atom,
        Atom,
        ActionAssigns,
        Vec<OwnedTerm>,
        Atom,
        u64,
        Vec<OwnedTerm>,
        Vec<OwnedTerm>,
    );

    #[import]
    pub(super) fn handle_params(
        key: String,
        params: HashMap<String, String>,
        route: String,
        assigns: HashMap<Atom, OwnedTerm>,
        connected: bool,
    ) -> (
        Atom,
        Atom,
        ActionAssigns,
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
        assigns: ActionAssigns,
    ) -> (
        Atom,
        OwnedTerm,
        ActionAssigns,
        Vec<OwnedTerm>,
        Atom,
        u64,
        Vec<OwnedTerm>,
        Vec<OwnedTerm>,
    );

    #[import]
    pub(super) fn handle_info(
        key: String,
        info: HashMap<Atom, OwnedTerm>,
        assigns: HashMap<Atom, OwnedTerm>,
    ) -> (
        Atom,
        Atom,
        ActionAssigns,
        Vec<OwnedTerm>,
        Atom,
        u64,
        Vec<OwnedTerm>,
        Vec<OwnedTerm>,
    );
}

#[beam_module("dreamvm_liveview")]
mod action_view_raw_bif {
    #[import]
    pub(super) fn handle_event(
        key: String,
        event: String,
        payload: HashMap<String, String>,
        assigns: HashMap<Atom, OwnedTerm>,
    ) -> (
        Atom,
        OwnedTerm,
        ActionAssigns,
        Vec<OwnedTerm>,
        Atom,
        u64,
        Vec<OwnedTerm>,
        Vec<OwnedTerm>,
    );
}

#[test]
fn live_action_propagated_from_host_assigns() {
    let vm = Vm::start_blocking(VmConfig::new()).unwrap();
    let assigns: HashMap<Atom, OwnedTerm> = HashMap::from([(
        atom("live_action"),
        OwnedTerm::encode(&atom("edit")).unwrap(),
    )]);
    let (tag, _, result, _, _, _, _, _) = action_view_bif::mount_blocking(
        vm.node(),
        "action_view".into(),
        HashMap::new(),
        HashMap::new(),
        HashMap::new(),
        assigns,
        true,
        TIMEOUT,
    )
    .unwrap();
    assert_eq!(tag, atom("ready"));
    assert_eq!(result.action_name, "edit");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn live_action_absent_when_not_set() {
    let vm = Vm::start_blocking(VmConfig::new()).unwrap();
    let (tag, _, result, _, _, _, _, _) = action_view_bif::mount_blocking(
        vm.node(),
        "action_view".into(),
        HashMap::new(),
        HashMap::new(),
        HashMap::new(),
        HashMap::new(),
        true,
        TIMEOUT,
    )
    .unwrap();
    assert_eq!(tag, atom("ready"));
    assert_eq!(result.action_name, "none");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn live_action_transitions_through_handle_params() {
    let vm = Vm::start_blocking(VmConfig::new()).unwrap();
    let edit_assigns: HashMap<Atom, OwnedTerm> = HashMap::from([(
        atom("live_action"),
        OwnedTerm::encode(&atom("edit")).unwrap(),
    )]);
    let (tag, _, result, _, _, _, _, _) = action_view_bif::mount_blocking(
        vm.node(),
        "action_view".into(),
        HashMap::new(),
        HashMap::new(),
        HashMap::new(),
        edit_assigns.clone(),
        true,
        TIMEOUT,
    )
    .unwrap();
    assert_eq!(tag, atom("ready"));
    assert_eq!(result.action_name, "edit");

    // Transition to :show via handle_params.
    let show_assigns: HashMap<Atom, OwnedTerm> = HashMap::from([
        (
            atom("live_action"),
            OwnedTerm::encode(&atom("show")).unwrap(),
        ),
        (
            atom("action_name"),
            OwnedTerm::encode(&"edit".to_owned()).unwrap(),
        ),
    ]);
    let (tag, _, result, _, _, _, _, _) = action_view_bif::handle_params_blocking(
        vm.node(),
        "action_view".into(),
        HashMap::new(),
        "/items/1".into(),
        show_assigns,
        true,
        TIMEOUT,
    )
    .unwrap();
    assert_eq!(tag, atom("ready"));
    assert_eq!(result.action_name, "show");

    // Transition to None via handle_params.
    let none_assigns: HashMap<Atom, OwnedTerm> = HashMap::from([(
        atom("action_name"),
        OwnedTerm::encode(&"show".to_owned()).unwrap(),
    )]);
    let (tag, _, result, _, _, _, _, _) = action_view_bif::handle_params_blocking(
        vm.node(),
        "action_view".into(),
        HashMap::new(),
        "/items".into(),
        none_assigns,
        true,
        TIMEOUT,
    )
    .unwrap();
    assert_eq!(tag, atom("ready"));
    assert_eq!(result.action_name, "none");

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn live_action_propagated_through_handle_event() {
    let vm = Vm::start_blocking(VmConfig::new()).unwrap();
    let (tag, _, result, _, _, _, _, _) = action_view_bif::handle_event_blocking(
        vm.node(),
        "action_view".into(),
        "noop".into(),
        HashMap::new(),
        ActionAssigns {
            action_name: "placeholder".into(),
        },
        TIMEOUT,
    )
    .unwrap();
    assert_eq!(tag, atom("ready"));
    assert_eq!(result.action_name, "none");

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn live_action_show_and_nil_in_handle_info() {
    let vm = Vm::start_blocking(VmConfig::new()).unwrap();
    let show_assigns: HashMap<Atom, OwnedTerm> = HashMap::from([
        (
            atom("live_action"),
            OwnedTerm::encode(&atom("show")).unwrap(),
        ),
        (
            atom("action_name"),
            OwnedTerm::encode(&"placeholder".to_owned()).unwrap(),
        ),
    ]);
    let info_msg: HashMap<Atom, OwnedTerm> = HashMap::from([(
        atom("__dreamvm_value__"),
        OwnedTerm::encode(&atom("noop")).unwrap(),
    )]);
    let (tag, _, result, _, _, _, _, _) = action_view_bif::handle_info_blocking(
        vm.node(),
        "action_view".into(),
        info_msg,
        show_assigns,
        TIMEOUT,
    )
    .unwrap();
    assert_eq!(tag, atom("ready"));
    assert_eq!(result.action_name, "show");

    // Explicit :nil -> None
    let nil_assigns: HashMap<Atom, OwnedTerm> = HashMap::from([
        (
            atom("live_action"),
            OwnedTerm::encode(&atom("nil")).unwrap(),
        ),
        (
            atom("action_name"),
            OwnedTerm::encode(&"show".to_owned()).unwrap(),
        ),
    ]);
    let info_msg2: HashMap<Atom, OwnedTerm> = HashMap::from([(
        atom("__dreamvm_value__"),
        OwnedTerm::encode(&atom("noop")).unwrap(),
    )]);
    let (tag, _, result, _, _, _, _, _) = action_view_bif::handle_info_blocking(
        vm.node(),
        "action_view".into(),
        info_msg2,
        nil_assigns,
        TIMEOUT,
    )
    .unwrap();
    assert_eq!(tag, atom("ready"));
    assert_eq!(result.action_name, "none");

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn live_action_show_and_nil_in_handle_event() {
    let vm = Vm::start_blocking(VmConfig::new()).unwrap();
    let edit_assigns: HashMap<Atom, OwnedTerm> = HashMap::from([
        (
            atom("live_action"),
            OwnedTerm::encode(&atom("edit")).unwrap(),
        ),
        (
            atom("action_name"),
            OwnedTerm::encode(&"placeholder".to_owned()).unwrap(),
        ),
    ]);
    let (tag, _, result, _, _, _, _, _) = action_view_raw_bif::handle_event_blocking(
        vm.node(),
        "action_view".into(),
        "noop".into(),
        HashMap::new(),
        edit_assigns,
        TIMEOUT,
    )
    .unwrap();
    assert_eq!(tag, atom("ready"));
    assert_eq!(result.action_name, "edit");

    let nil_assigns: HashMap<Atom, OwnedTerm> = HashMap::from([
        (
            atom("live_action"),
            OwnedTerm::encode(&atom("nil")).unwrap(),
        ),
        (
            atom("action_name"),
            OwnedTerm::encode(&"placeholder".to_owned()).unwrap(),
        ),
    ]);
    let (tag, _, result, _, _, _, _, _) = action_view_raw_bif::handle_event_blocking(
        vm.node(),
        "action_view".into(),
        "noop".into(),
        HashMap::new(),
        nil_assigns,
        TIMEOUT,
    )
    .unwrap();
    assert_eq!(tag, atom("ready"));
    assert_eq!(result.action_name, "none");

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

// -- manual Assigns publication guard --

struct ManualAssigns {
    real_field: String,
}

impl dreamvm_liveview::Assigns for ManualAssigns {
    fn fields(
        &self,
        b: &dreamvm_liveview::ProjectionBudget,
    ) -> Result<Vec<(&'static str, dreamvm_liveview::Value)>, dreamvm_liveview::ViewError> {
        b.nodes(4)?;
        Ok(vec![
            (
                "real_field",
                dreamvm_liveview::Value::Text(self.real_field.clone()),
            ),
            ("flash", dreamvm_liveview::Value::Text("smuggled".into())),
            (
                "live_action",
                dreamvm_liveview::Value::Text("smuggled".into()),
            ),
            ("streams", dreamvm_liveview::Value::Text("smuggled".into())),
        ])
    }

    fn decode(
        _source: dreamvm_liveview::Payload<'_>,
        _b: &dreamvm_liveview::ProjectionBudget,
    ) -> Result<Self, dreamvm_liveview::ViewError> {
        Ok(ManualAssigns {
            real_field: String::new(),
        })
    }
}

struct ManualView;

impl LiveView for ManualView {
    const NAME: &'static str = "manual_assigns_view";
    type Assigns = ManualAssigns;
    type Event = FlashEvent;
    type Info = FlashEvent;

    fn template() -> &'static Template<ManualAssigns> {
        heex!(ManualAssigns, "<p>{@real_field}</p>")
    }

    fn mount(
        _: Payload<'_>,
        _: Payload<'_>,
        _: Payload<'_>,
        _ctx: &MountCtx<'_>,
    ) -> Result<ViewStep<Self::Assigns>, ViewError> {
        Ok(ViewStep::ready(ManualAssigns {
            real_field: "hello".into(),
        }))
    }

    async fn handle_event(
        _: FlashEvent,
        _assigns: ManualAssigns,
        _ctx: &mut ViewCtx<'_>,
    ) -> Result<ViewReady<Self::Assigns>, LiveViewError> {
        Ok(ViewReady::new(ManualAssigns {
            real_field: "hello".into(),
        }))
    }
}

register_live_view!(ManualView);

impl dreamvm_liveview::Field for ManualAssigns {
    fn read(
        _v: dreamvm_liveview::MapValueRef<'_>,
        _b: &dreamvm_liveview::ProjectionBudget,
    ) -> Result<Self, dreamvm_liveview::ViewError> {
        Ok(ManualAssigns {
            real_field: String::new(),
        })
    }

    fn write(
        &self,
        _b: &dreamvm_liveview::ProjectionBudget,
    ) -> Result<dreamvm_liveview::Value, dreamvm_liveview::ViewError> {
        Ok(dreamvm_liveview::Value::Nil)
    }
}

#[beam_module("dreamvm_liveview")]
#[allow(clippy::too_many_arguments)]
mod manual_view_bif {
    #[import]
    pub(super) fn mount(
        key: String,
        params: HashMap<String, String>,
        session: HashMap<String, String>,
        connect: HashMap<String, String>,
        assigns: HashMap<Atom, OwnedTerm>,
        connected: bool,
    ) -> (
        Atom,
        Atom,
        HashMap<Atom, OwnedTerm>,
        Vec<OwnedTerm>,
        Atom,
        u64,
        Vec<OwnedTerm>,
        Vec<OwnedTerm>,
    );
}

#[test]
fn manual_assigns_reserved_fields_stripped_by_publication_guard() {
    let vm = Vm::start_blocking(VmConfig::new()).unwrap();
    let (tag, _, assigns, _, _, _, _, _) = manual_view_bif::mount_blocking(
        vm.node(),
        "manual_assigns_view".into(),
        HashMap::new(),
        HashMap::new(),
        HashMap::new(),
        HashMap::new(),
        true,
        TIMEOUT,
    )
    .unwrap();
    assert_eq!(tag, atom("ready"));
    assert!(assigns.contains_key(&atom("real_field")));
    assert!(
        !assigns.contains_key(&atom("flash")),
        "flash should be stripped"
    );
    assert!(
        !assigns.contains_key(&atom("live_action")),
        "live_action should be stripped"
    );
    assert!(
        !assigns.contains_key(&atom("streams")),
        "streams should be stripped"
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
