//! Verify `MountCtx::host_assign` and `MountCtx::try_host_assign` through the
//! full VM boundary.
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::time::Duration;

use dreamvm::imports::beam_module;
use dreamvm::prelude::*;
use dreamvm_liveview::prelude::*;

const TIMEOUT: Duration = Duration::from_secs(10);

// -- Three-state host-assign view --

#[derive(Assigns, Encode, Decode, Clone, Debug, PartialEq)]
struct HostAssignsResult {
    name_present: String,
    opt_absent: String,
    opt_nil: String,
    try_present: String,
    try_absent: String,
    try_nil: String,
}

#[derive(LiveEvent)]
enum Ev {
    Noop,
}

struct HostView;

impl LiveView for HostView {
    const NAME: &'static str = "host_assigns_view";
    type Assigns = HostAssignsResult;
    type Event = Ev;
    type Info = Ev;

    fn template() -> &'static Template<HostAssignsResult> {
        heex!(HostAssignsResult, "<p>{@name_present}</p>")
    }

    fn mount(
        _: Payload<'_>,
        _: Payload<'_>,
        _: Payload<'_>,
        ctx: &MountCtx<'_>,
    ) -> Result<ViewStep<Self::Assigns>, ViewError> {
        let name_present: String = ctx.host_assign("user_name")?;

        let opt_absent: Option<String> = ctx.host_assign("missing_key")?;
        let opt_nil: Option<String> = ctx.host_assign("nil_key")?;

        let try_present = match ctx.try_host_assign::<String>("user_name")? {
            HostAssign::Present(v) => format!("present:{v}"),
            HostAssign::Absent => "absent".into(),
            HostAssign::Nil => "nil".into(),
        };
        let try_absent = match ctx.try_host_assign::<String>("missing_key")? {
            HostAssign::Present(v) => format!("present:{v}"),
            HostAssign::Absent => "absent".into(),
            HostAssign::Nil => "nil".into(),
        };
        let try_nil = match ctx.try_host_assign::<String>("nil_key")? {
            HostAssign::Present(v) => format!("present:{v}"),
            HostAssign::Absent => "absent".into(),
            HostAssign::Nil => "nil".into(),
        };

        Ok(ViewStep::ready(HostAssignsResult {
            name_present,
            opt_absent: opt_absent.unwrap_or_else(|| "none".into()),
            opt_nil: opt_nil.unwrap_or_else(|| "none".into()),
            try_present,
            try_absent,
            try_nil,
        }))
    }

    async fn handle_event(
        _: Ev,
        assigns: HostAssignsResult,
        _: &mut ViewCtx<'_>,
    ) -> Result<ViewReady<Self::Assigns>, LiveViewError> {
        Ok(ViewReady::new(assigns))
    }
}

register_live_view!(HostView);

#[beam_module("dreamvm_liveview")]
#[allow(clippy::too_many_arguments)]
mod view {
    #[import]
    pub(super) fn mount(
        key: String,
        params: HashMap<Atom, OwnedTerm>,
        session: HashMap<Atom, OwnedTerm>,
        connect: HashMap<Atom, OwnedTerm>,
        assigns: HashMap<Atom, OwnedTerm>,
        connected: bool,
    ) -> (
        Atom,
        Atom,
        HostAssignsResult,
        Vec<OwnedTerm>,
        Atom,
        u64,
        Vec<OwnedTerm>,
        Vec<OwnedTerm>,
    );
}

// -- Long-key rejection view --

#[derive(Assigns, Encode, Decode, Clone, Debug, PartialEq)]
struct LongKeyResult {
    got_error: bool,
}

struct LongKeyView;

impl LiveView for LongKeyView {
    const NAME: &'static str = "long_key_view";
    type Assigns = LongKeyResult;
    type Event = Ev;
    type Info = Ev;

    fn template() -> &'static Template<LongKeyResult> {
        heex!(LongKeyResult, "<p>{@got_error}</p>")
    }

    fn mount(
        params: Payload<'_>,
        _: Payload<'_>,
        _: Payload<'_>,
        ctx: &MountCtx<'_>,
    ) -> Result<ViewStep<Self::Assigns>, ViewError> {
        let key: String = params.get("key")?;
        let got_error = ctx.host_assign::<Option<String>>(&key).is_err();
        Ok(ViewStep::ready(LongKeyResult { got_error }))
    }

    async fn handle_event(
        _: Ev,
        assigns: LongKeyResult,
        _: &mut ViewCtx<'_>,
    ) -> Result<ViewReady<Self::Assigns>, LiveViewError> {
        Ok(ViewReady::new(assigns))
    }
}

register_live_view!(LongKeyView);

#[beam_module("dreamvm_liveview")]
#[allow(clippy::too_many_arguments)]
mod long_view {
    #[import]
    pub(super) fn mount(
        key: String,
        params: HashMap<String, String>,
        session: HashMap<Atom, OwnedTerm>,
        connect: HashMap<Atom, OwnedTerm>,
        assigns: HashMap<Atom, OwnedTerm>,
        connected: bool,
    ) -> (
        Atom,
        Atom,
        LongKeyResult,
        Vec<OwnedTerm>,
        Atom,
        u64,
        Vec<OwnedTerm>,
        Vec<OwnedTerm>,
    );
}

#[test]
fn host_assign_reads_present_absent_and_nil_keys() {
    let vm = Vm::start_blocking(VmConfig::new()).unwrap();
    let assigns: HashMap<Atom, OwnedTerm> = HashMap::from([
        (
            atom("user_name"),
            OwnedTerm::encode(&"alice".to_owned()).unwrap(),
        ),
        (atom("nil_key"), OwnedTerm::encode(&atom("nil")).unwrap()),
    ]);
    let (tag, _, result, _, _, _, _, _) = view::mount_blocking(
        vm.node(),
        "host_assigns_view".into(),
        HashMap::new(),
        HashMap::new(),
        HashMap::new(),
        assigns,
        true,
        TIMEOUT,
    )
    .unwrap();
    assert_eq!(tag, atom("ready"));
    assert_eq!(result.name_present, "alice");
    assert_eq!(result.opt_absent, "none");
    assert_eq!(result.opt_nil, "none");
    assert_eq!(result.try_present, "present:alice");
    assert_eq!(result.try_absent, "absent");
    assert_eq!(result.try_nil, "nil");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn host_assign_rejects_oversized_key() {
    let vm = Vm::start_blocking(VmConfig::new()).unwrap();
    let long_key = "k".repeat(256);
    let (tag, _, result, _, _, _, _, _) = long_view::mount_blocking(
        vm.node(),
        "long_key_view".into(),
        HashMap::from([("key".to_owned(), long_key)]),
        HashMap::new(),
        HashMap::new(),
        HashMap::new(),
        true,
        TIMEOUT,
    )
    .unwrap();
    assert_eq!(tag, atom("ready"));
    assert!(result.got_error, ">255-char key must be rejected");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
