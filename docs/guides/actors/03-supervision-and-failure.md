# Supervision and failure

Use a link to tie two workers' lifetimes together, or a monitor to learn why
one stopped. Rust's `ProcessExit` can carry `{shutdown, Detail}`, a
two-element Erlang tagged tuple. Its first element is an atom (a symbolic
name) and its second explains the shutdown. A supervisor decides which
workers to restart and when to hand a persistent fault to its own parent.

## Decide who needs to hear about an exit

A client that watches a worker can survive its failure and report the reason.
A session and its dedicated reader may need to fail together. In either
case, the pid (process ID) identifies one running worker, even if a replacement
later takes its registered name.

| What you need | Inside a Rust process | Erlang | Elixir |
| --- | --- | --- | --- |
| Share failure in both directions | `ctx.link(&pid)?` | `link(Pid)` | `Process.link(pid)` |
| Observe one worker's exit | `ctx.monitor(&pid)?` | `monitor(process, Pid)` | `Process.monitor(pid)` |
| Signal another process to stop | `ctx.exit(&pid, atom("shutdown"))?` | `exit(Pid, shutdown)` | `Process.exit(pid, :shutdown)` |

A linked peer normally survives a `normal` exit and dies on an abnormal exit
or a `shutdown` signal. A process that traps exits can handle those signals in
its mailbox. In Rust, set `.trap_exit(true)` on its process spec and match
`Delivery::Exit { pid, reason, .. }`. The corresponding settings are
`process_flag(trap_exit, true)` in Erlang and `Process.flag(:trap_exit, true)`
in Elixir. An explicit `kill` signal bypasses trapping.

A monitor delivers one notification, even if the worker has already gone
away (the reason in that case is `noproc`). Keep the monitor reference so
you can match the notification to the worker you meant to watch.

## Give the observer a reason

A Rust process body returns `Ok(())` for normal completion. Use
`Err(ProcessExit::shutdown())` for an orderly stop, or attach a detail when
the observer needs to distinguish retirement from another planned shutdown.
Using the dependencies from [Start from Rust](../start/02-start-from-rust.md),
put this worker and the observer below in `src/main.rs`. The worker waits
for a retirement notice.

```rust
use dreamvm::prelude::*;

fn shift_worker() -> Child {
    Child::process(atom("shift_worker"), || {
        ProcessSpec::async_task(|mut ctx| async move {
            while let Some(delivery) = ctx.recv::<Atom>().await {
                if matches!(delivery, Delivery::Info(msg) if msg == atom("retire")) {
                    return Err(ProcessExit::shutdown_with("retired"));
                }
            }
            Ok(())
        })
        .registered(atom("shift_worker"))
    })
    .restart(RestartType::Transient)
}
```

The observer installs its monitor before asking the worker to retire. Run
`cargo run` to check the reference and the full exit reason.

```rust
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let vm = Vm::start(VmConfig::new()).await?;
    let node = vm.node();
    node.spawn_supervisor(SupervisorSpec::new().child(shift_worker())).await?;
    let pid = node.whereis("shift_worker").ok_or("worker missing")?.pid();
    node.with_process(async |ctx| -> Result<(), Box<dyn std::error::Error>> {
        let watch = ctx.monitor(&pid)?;
        ctx.send(&pid, atom("retire"))?;
        match ctx.recv_timeout::<Atom>(std::time::Duration::from_secs(2)).await? {
            Delivery::Down { mref, reason, .. } if &mref == watch.reference() => {
                let exit = reason.decode::<(Atom, Atom)>()?;
                assert_eq!(exit, (atom("shutdown"), atom("retired")));
            }
            other => panic!("expected the worker's exit, got {other:?}"),
        }
        Ok(())
    }).await??;
    assert_eq!(vm.stop().await?, ShutdownOutcome::Drained);
    Ok(())
}
```

Try the same exit in an Erlang shell. This time the observer sends the
reason to the worker using `exit/2` (the `/2` means it takes two arguments).

```erlang
Pid = spawn(fun() -> receive retire -> ok end end).
Ref = monitor(process, Pid).
exit(Pid, {shutdown, retired}).
receive {'DOWN', Ref, process, Pid, Reason} -> Reason end.
```

In IEx, Elixir's interactive shell, the pin operator (`^`) matches the
reference and pid you already hold.

```elixir
pid = spawn(fn -> receive do :retire -> :ok end end)
ref = Process.monitor(pid)
Process.exit(pid, {:shutdown, :retired})
receive do
  {:DOWN, ^ref, :process, ^pid, reason} -> reason
end
```

The last expression returns `{shutdown, retired}` in Erlang and
`{:shutdown, :retired}` in Elixir. The worker has stopped, while the
observer is still running and can tell why.

## Decide when a child restarts

| Child restart policy | What the supervisor does when that child exits |
| --- | --- |
| `Permanent` (default) | Restarts it after any exit, including a planned shutdown. |
| `Transient` | Leaves it stopped after `normal`, `shutdown`, or a two-element shutdown tuple. Restarts it after other reasons. |
| `Temporary` | Leaves it stopped after any exit. |

For a transient worker, `ProcessExit::stop("corrupt_batch")` means a fresh
instance should take over. An expected business outcome, such as a parcel
that's too heavy, belongs in the reply so the worker can handle the next call.

## Decide which siblings restart

Once a child qualifies for restart, the supervisor's strategy determines
which other children are affected.

| Rust strategy | Erlang / Elixir | Choose it when |
| --- | --- | --- |
| `OneForOne` | `one_for_one` / `:one_for_one` | Workers are independent. Only the failed worker needs replacing. |
| `OneForAll` | `one_for_all` / `:one_for_all` | Siblings share a session. Stop the group and start it again together. |
| `RestForOne` | `rest_for_one` / `:rest_for_one` | Later workers depend on earlier ones. Restart the failed worker and those started after it. |

When a group restart stops a temporary sibling, it stays stopped. The
supervisor starts the other affected children in their original order.

In Rust, `SupervisorSpec` describes the tree and `Child` is the child
specification. The `shift_worker()` factory above gives the supervisor
what it needs to start a fresh process. To allow three restarts in a
60-second window, start the tree from your async host code.

```rust
use std::time::Duration;

let tree = SupervisorSpec::new()
    .strategy(SupervisorStrategy::OneForOne)
    .intensity(3, Duration::from_secs(60))
    .child(shift_worker());
let supervisor = node.spawn_supervisor(tree).await?;
```

For an Erlang application whose worker exports `shift_worker:start_link/0`,
put the same policy in a supervisor module. `-behaviour(supervisor)` declares
that the module implements the supervisor callbacks. The child spec tells
OTP (Erlang's runtime and standard libraries) how to start the worker.

```erlang
-module(shift_sup).
-behaviour(supervisor).
-export([start_link/0, init/1]).

start_link() -> supervisor:start_link(?MODULE, []).

init([]) ->
    Flags = #{strategy => one_for_one, intensity => 3, period => 60},
    ChildSpec = #{id => shift_worker, start => {shift_worker, start_link, []},
                  restart => transient},
    {ok, {Flags, [ChildSpec]}}.
```

In Elixir, a `ShiftWorker` that uses `GenServer`, the standard request/reply
server process, already supplies a child specification. Override its restart policy and pass it to the supervisor
with the same time window in seconds.

```elixir
child = Supervisor.child_spec({ShiftWorker, []}, restart: :transient)

{:ok, supervisor} =
  Supervisor.start_link([child],
    strategy: :one_for_one,
    max_restarts: 3,
    max_seconds: 60
  )
```

A fourth restart within the window takes down the supervisor and its
remaining children. A parent supervisor can then recover the subtree.
Callers reach a replacement by looking up its registered name again. An
in-flight call to the old pid can fail, so decide whether the operation is
safe to retry. Run the [supervised webhook workers](../../../examples/02-rust-supervised-workers/README.md)
to see both successful replacement and an exhausted restart budget in its tests.
