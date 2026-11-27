//! Phoenix keeps the socket and assigns; Rust implements only view logic.
#![forbid(unsafe_code)]

mod structural;

use std::io::{self, BufRead};
use std::path::PathBuf;
use std::sync::{OnceLock, mpsc};
use std::time::{Duration, Instant};

use dreamvm::prelude::*;
use dreamvm_liveview::prelude::*;

// A bounded observation of connected addresses for this single-counter demo.
// It owns no view state. All assigns remain in the original Phoenix socket.
static CONNECTED: OnceLock<mpsc::SyncSender<Pid>> = OnceLock::new();

#[derive(Assigns)]
struct CounterAssigns {
    count: i64,
    label: String,
    owner: String,
}
#[derive(LiveEvent)]
enum CounterEvent {
    Increment,
    Rename { label: String },
    Push,
}
#[derive(LiveEvent)]
enum CounterInfo {
    Tick,
}
struct Counter;
impl LiveView for Counter {
    const NAME: &'static str = "counter";
    type Assigns = CounterAssigns;
    type Event = CounterEvent;
    type Info = CounterInfo;
    type Host = NoHost;

    fn template() -> &'static Template<CounterAssigns> {
        heex!(
            CounterAssigns,
            "<div id=\"counter\">{@count}</div><div id=\"label\">{@label}</div><div id=\"owner\">{@owner}</div><button phx-click=\"increment\">increment</button><button phx-click=\"push\">push</button>"
        )
    }
    fn mount(
        _: Payload<'_>,
        _: Payload<'_>,
        _: Payload<'_>,
        ctx: &ViewCtx<'_>,
    ) -> Result<ViewAction<Self>, ViewError> {
        if ctx.connected()
            && let Some(observer) = CONNECTED.get()
        {
            let _ = observer.try_send(ctx.pid().clone());
        }
        Ok(ViewAction::ready(CounterAssigns {
            count: 0,
            label: "<Rust & Phoenix>".into(),
            owner: ctx.pid().to_string(),
        }))
    }
    fn handle_event(
        event: CounterEvent,
        mut assigns: CounterAssigns,
        ctx: &ViewCtx<'_>,
    ) -> Result<ViewAction<Self>, ViewError> {
        if assigns.owner != ctx.pid().to_string() {
            return Err(ViewError::InvalidField);
        }
        let push = matches!(event, CounterEvent::Push);
        match event {
            CounterEvent::Increment => assigns.count += 1,
            CounterEvent::Rename { label } => assigns.label = label,
            CounterEvent::Push => {}
        }
        let count = assigns.count;
        let mut ready = ViewReady::new(assigns);
        if push {
            ready = ready.push_event("counter-push", [("count", count.into())])?;
        }
        Ok(ViewAction::Ready(ready))
    }
    fn handle_info(
        CounterInfo::Tick: CounterInfo,
        mut assigns: CounterAssigns,
        ctx: &ViewCtx<'_>,
    ) -> Result<ViewAction<Self>, ViewError> {
        if assigns.owner != ctx.pid().to_string() {
            return Err(ViewError::InvalidField);
        }
        assigns.count += 1;
        let count = assigns.count;
        Ok(ViewAction::Ready(
            ViewReady::new(assigns).push_event("server-push", [("count", count.into())])?,
        ))
    }
}
register_live_view!(Counter);

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = |name| -> Result<PathBuf, Box<dyn std::error::Error>> {
        Ok(std::env::var_os(name)
            .ok_or_else(|| format!("set {name}"))?
            .into())
    };
    let (observed, connections) = mpsc::sync_channel(16);
    CONNECTED.set(observed).expect("single demo observer");
    let vm = Vm::start_blocking(
        VmConfig::new()
            .library_dir(root("DREAMVM_OTP_ROOT")?.join("lib"))
            .library_dir(root("DREAMVM_ELIXIR_ROOT")?.join("lib"))
            .library_dir(root("DREAMVM_LIVEVIEW_PARITY_BEAM_ROOT")?.join("lib"))
            .start_application("tokenboard"),
    )?;
    structural::start(vm.node())?;
    println!("READY");
    let mut channel = None;
    for line in io::stdin().lock().lines() {
        let command = line?;
        for pid in connections.try_iter() {
            channel = Some(pid);
        }
        if command == "quit" {
            break;
        }
        let Some(pid) = &channel else {
            println!("NO_CONNECTED_CHANNEL");
            continue;
        };
        match command.as_str() {
            "pid" => println!("CHANNEL_PID={pid}"),
            "tick" => {
                vm.node()
                    .try_assume_pid_scope(pid)?
                    .send_blocking(atom("tick"))?;
                println!("TICK_SENT={pid}");
            }
            "snapshot" => {
                let html = vm.node().eval_blocking::<Pid, String>(
                    "Elixir.Tokenboard.StructuralProbe",
                    "html",
                    std::slice::from_ref(pid),
                    Duration::from_secs(5),
                )?;
                println!("HTML={html}");
            }
            "retired" => {
                let address = vm.node().try_assume_pid_scope(pid)?;
                let deadline = Instant::now() + Duration::from_secs(5);
                while address.summary_blocking()?.is_some() {
                    if Instant::now() >= deadline {
                        return Err("original channel did not retire after leave".into());
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                println!("CHANNEL_RETIRED={pid}");
            }
            _ => println!("Commands: pid, tick, snapshot, retired, quit"),
        }
    }
    println!("shutdown: {:?}", vm.stop_blocking());
    Ok(())
}
