//! Phoenix keeps the socket and assigns; Rust implements only view logic.
use std::io::{self, BufRead};
use std::path::PathBuf;
use std::sync::{OnceLock, mpsc};
use std::time::{Duration, Instant};

use dreamvm_liveview::prelude::*;
use dreamvm_native::prelude::*;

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

    fn template() -> &'static Template<CounterAssigns> {
        heex!(
            CounterAssigns,
            "<div id=\"counter\">{@count}</div><div id=\"label\">{@label}</div><div id=\"owner\">{@owner}</div><button phx-click=\"increment\">increment</button><button phx-click=\"push\">push</button>"
        )
    }
    fn mount(
        _: Payload<'_>,
        _: Payload<'_>,
        ctx: &mut ViewCtx<'_>,
    ) -> Result<CounterAssigns, ViewError> {
        if ctx.connected() {
            if let Some(observer) = CONNECTED.get() {
                let _ = observer.try_send(ctx.pid().clone());
            }
        }
        Ok(CounterAssigns {
            count: 0,
            label: "<Rust & Phoenix>".into(),
            owner: ctx.pid().to_string(),
        })
    }
    fn handle_event(
        event: CounterEvent,
        assigns: &mut CounterAssigns,
        ctx: &mut ViewCtx<'_>,
    ) -> Result<EventOutcome, ViewError> {
        if assigns.owner != ctx.pid().to_string() {
            return Err(ViewError::InvalidField);
        }
        match event {
            CounterEvent::Increment => assigns.count += 1,
            CounterEvent::Rename { label } => assigns.label = label,
            CounterEvent::Push => {
                ctx.push_event("counter-push", [("count", assigns.count.into())]);
            }
        }
        Ok(EventOutcome::NoReply)
    }
    fn handle_info(
        CounterInfo::Tick: CounterInfo,
        assigns: &mut CounterAssigns,
        ctx: &mut ViewCtx<'_>,
    ) -> Result<(), ViewError> {
        if assigns.owner != ctx.pid().to_string() {
            return Err(ViewError::InvalidField);
        }
        assigns.count += 1;
        ctx.push_event("server-push", [("count", assigns.count.into())]);
        Ok(())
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
            .library_dirs([
                root("DREAM_OTP_ROOT")?.join("lib"),
                root("DREAM_ELIXIR_ROOT")?.join("lib"),
                root("TOKENBOARD_BEAM_ROOT")?.join("lib"),
            ])
            .start_application("tokenboard"),
    )?;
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
                    .try_assume_pid_scope(pid.to_erly())?
                    .send_blocking(atom("tick"))?;
                println!("TICK_SENT={pid}");
            }
            "retired" => {
                let address = vm.node().try_assume_pid_scope(pid.to_erly())?;
                let deadline = Instant::now() + Duration::from_secs(5);
                while address.summary_blocking()?.is_some() {
                    if Instant::now() >= deadline {
                        return Err("original channel did not retire after leave".into());
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                println!("CHANNEL_RETIRED={pid}");
            }
            _ => println!("Commands: pid, tick, retired, quit"),
        }
    }
    println!("shutdown: {:?}", vm.stop_blocking());
    Ok(())
}
