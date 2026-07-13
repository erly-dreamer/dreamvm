#[cfg(feature = "beam")]
use std::path::{Path, PathBuf};
#[cfg(feature = "beam")]
use std::process::Command;
#[cfg(feature = "beam")]
use std::sync::Arc;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

#[cfg(feature = "beam")]
use dreamvm_atom_table::AtomTable;
#[cfg(feature = "beam")]
use dreamvm_bif_erlang::BifTable;
#[cfg(feature = "beam")]
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_messaging::Request;
use dreamvm_nif::{Decode, Encode};
use dreamvm_node_substrate::DreamSubstrateTx;
use dreamvm_sched::Scheduler;
#[cfg(feature = "beam")]
use dreamvm_term::AtomIndex;
use erly_etf::Term as EtfTerm;
use erly_genserver_core::{CallReply, CastReply, GenServer, InfoReply};
use erly_node_substrate::{GenCallEnvelope, NodeSubstrate};
use erly_symbols::Atom;

use super::{RuntimeCancellationState, SchedulerRuntime};
use crate::spawn_gen_server;

#[cfg(feature = "beam")]
const NODE: &str = "cancel@127.0.0.1";
#[cfg(feature = "beam")]
const PROBE_SRC: &str = "\
-module(cancel_eval_probe).\n\
-export([stuck/0]).\n\
stuck() -> receive after infinity -> ok end.\n";

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("valid atom")
}

#[cfg(feature = "beam")]
fn erlc_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let erlc = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1/bin/erlc");
    erlc.is_file().then_some(erlc)
}

#[cfg(feature = "beam")]
fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut path = std::env::temp_dir();
    path.push(format!(
        "dreamvm-cancel-on-drop-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time after epoch")
            .as_nanos()
    ));
    std::fs::create_dir_all(&path).expect("create temp directory");
    path
}

#[cfg(feature = "beam")]
struct TableLowerer<'a>(&'a AtomTable);

#[cfg(feature = "beam")]
impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &Atom) -> AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table capacity")
    }
}

#[cfg(feature = "beam")]
fn scheduler_with_eval_probe(dir: &Path, erlc: &Path) -> Scheduler {
    let source = dir.join("cancel_eval_probe.erl");
    std::fs::write(&source, PROBE_SRC).expect("write eval probe");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&source)
        .status()
        .expect("run erlc");
    assert!(status.success(), "erlc failed for cancellation probe");

    let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
    let bytes = std::fs::read(dir.join("cancel_eval_probe.beam")).expect("read probe beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse probe beam");
    let module: DreamModule = lower(
        &repr,
        &TableLowerer(scheduler.atom_table()),
        &BifTable::new(),
    )
    .expect("lower probe beam");
    scheduler.register_module(Arc::new(module));
    scheduler
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[cfg(feature = "beam")]
async fn dropping_pending_eval_reclaims_its_alias_and_runner() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skip: pinned erlc not installed");
        return;
    };
    let dir = unique_tmpdir("eval");
    let vm = SchedulerRuntime::spawn(scheduler_with_eval_probe(&dir, &erlc));
    let node = vm.node().clone();
    let baseline = vm.quiesce_state().expect("scheduler running");

    let args: [i64; 0] = [];
    let mut eval =
        Box::pin(node.eval::<i64, _>("cancel_eval_probe", "stuck", &args, Duration::from_secs(60)));
    assert!(
        futures_util::poll!(eval.as_mut()).is_pending(),
        "the real stuck MFA must leave Node::eval pending"
    );
    assert_eq!(
        vm.quiesce_state(),
        Some(RuntimeCancellationState {
            channel_aliases: baseline.channel_aliases + 1,
            eval_runners: baseline.eval_runners + 1,
        }),
        "the accepted eval owns one live reply alias and one real runner"
    );

    drop(eval);
    assert_eq!(
        vm.quiesce_state(),
        Some(baseline),
        "dropping the future must queue observable alias and runner cleanup"
    );

    drop(vm);
    let _ = std::fs::remove_dir_all(&dir);
}

static DEFERRED_CALL: OnceLock<Mutex<Option<std::sync::mpsc::SyncSender<GenCallEnvelope>>>> =
    OnceLock::new();

struct DeferredServer;

impl GenServer for DeferredServer {
    type State = ();

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        Ok(())
    }

    fn handle_call(state: Self::State, envelope: GenCallEnvelope) -> CallReply<Self::State> {
        DEFERRED_CALL
            .get_or_init(|| Mutex::new(None))
            .lock()
            .expect("deferred-call sender poisoned")
            .as_ref()
            .expect("test installed deferred-call sender")
            .send(envelope.clone())
            .expect("test receives deferred envelope");
        CallReply::Defer { envelope, state }
    }

    fn handle_cast(state: Self::State, _msg: EtfTerm) -> CastReply<Self::State> {
        CastReply::Continue { state }
    }

    fn handle_info(state: Self::State, _msg: EtfTerm) -> InfoReply<Self::State> {
        InfoReply::Continue { state }
    }
}

#[derive(Encode, Decode, Request)]
#[term(tuple)]
#[reply(i64)]
struct Hold;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropping_pending_call_reclaims_alias_and_drops_a_late_reply() {
    let (envelope_tx, envelope_rx) = std::sync::mpsc::sync_channel(1);
    *DEFERRED_CALL
        .get_or_init(|| Mutex::new(None))
        .lock()
        .expect("deferred-call sender poisoned") = Some(envelope_tx);

    #[cfg(feature = "beam")]
    let mut scheduler = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));
    #[cfg(not(feature = "beam"))]
    let mut scheduler = Scheduler::new();
    spawn_gen_server::<DeferredServer>(
        &mut scheduler,
        atom("deferred_server"),
        EtfTerm::Nil,
        &tokio::runtime::Handle::current(),
    )
    .expect("spawn deferred server");
    let mut late_reply = DreamSubstrateTx::new(
        scheduler.host_op_sender(),
        scheduler.arc_pid_gen(),
        scheduler.arc_atom_table(),
    );
    let vm = SchedulerRuntime::spawn_with_handle(scheduler, tokio::runtime::Handle::current());
    let node = vm.node().clone();
    let baseline = vm.quiesce_state().expect("scheduler running");

    let mut call = Box::pin(node.call(atom("deferred_server"), Hold, Duration::from_secs(60)));
    assert!(
        futures_util::poll!(call.as_mut()).is_pending(),
        "the deferred real gen_call must leave Node::call pending"
    );
    let envelope = envelope_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("real gen_server observed the call");
    assert_eq!(
        vm.quiesce_state(),
        Some(RuntimeCancellationState {
            channel_aliases: baseline.channel_aliases + 1,
            eval_runners: baseline.eval_runners,
        }),
        "the accepted call owns one live reply alias and no eval runner"
    );

    drop(call);
    assert_eq!(
        vm.quiesce_state(),
        Some(baseline),
        "dropping the future must queue observable call-alias cleanup"
    );

    late_reply
        .reply_gen_call(&envelope, EtfTerm::Integer(42))
        .expect("queue deliberately late reply");
    assert!(vm.quiesce(), "scheduler accepts the late reply fence");
    assert_eq!(
        vm.quiesce_state(),
        Some(baseline),
        "a late reply to the spent alias must drop without recreating state"
    );

    *DEFERRED_CALL
        .get()
        .expect("deferred sender cell initialized")
        .lock()
        .expect("deferred-call sender poisoned") = None;
    drop(vm);
}
