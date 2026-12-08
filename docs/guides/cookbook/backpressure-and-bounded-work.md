# Bound the work a caller can leave behind

A customer can stop waiting while their request is still in a mailbox.
Give the receiver a capacity and the caller a deadline. You can then tell
someone whose request was refused that it's safe to try again, even when
you can't make that promise to someone whose call timed out.

## Hold a mailbox full

A grain is a process you address by key, like a server for one account or
one printer. In Elixir its callbacks can live in a `DreamVM.Grain` module.
Here a Rust grain represents a printer with room for one job, including
the job currently printing. We'll hold that job open so you can test the
next customer's experience without racing a timer.

In a new Rust library (`cargo new --lib print-room`), use these dependencies
in `Cargo.toml`. Put the two tests below in separate files under `tests/`.

```toml
[dependencies]
dreamvm = "0.1"
tokio = { version = "1", features = ["macros", "rt-multi-thread", "sync", "time"] }
```

Save this as `tests/printer.rs`. The two notifications let the test hold a
turn at the point where it has already taken its place in the mailbox.

```rust
use dreamvm::embed::{ShutdownOutcome, Vm, VmConfig};
use dreamvm::grain::{GrainCtx, GrainError, GrainOptions, GrainSpec};
use std::time::Duration;
use tokio::sync::Notify;

static STARTED: Notify = Notify::const_new();
static FINISH: Notify = Notify::const_new();

struct Printer;

impl GrainSpec for Printer {
    const GRAIN_TYPE: &'static str = "printer";
    const OPTIONS: GrainOptions = GrainOptions::single().max_queued_requests(1);
    type Key = String;
    type State = ();
    type Call = u32;
    type Reply = u32;
    type Cast = ();

    fn initial_state(_: &String) {}

    async fn handle_call(job: u32, _: &GrainCtx<Self>) -> Result<u32, GrainError> {
        STARTED.notify_one();
        FINISH.notified().await;
        Ok(job)
    }
}

#[tokio::test]
async fn busy_printer_refuses_another_job() -> Result<(), Box<dyn std::error::Error>> {
    let vm = Vm::start(VmConfig::new()).await?;
    vm.node().register_grain_in_memory::<Printer>()?;
    let printer = vm.node().grain::<Printer>("upstairs");
    let limit = Duration::from_secs(5);

    let (first, second) = tokio::join!(printer.call_with_timeout(17_u32, limit), async {
        tokio::time::timeout(limit, STARTED.notified()).await?;
        let result = printer.call_with_timeout(18_u32, limit).await;
        FINISH.notify_one();
        Ok::<_, tokio::time::error::Elapsed>(result)
    });

    assert_eq!(first?, 17);
    assert_eq!(second?, Err(GrainError::ActivationQueueFull));
    assert_eq!(vm.stop().await?, ShutdownOutcome::Drained);
    Ok(())
}
```

Run `cargo test --test printer`. Job 18 gets an answer while job 17 is
still printing. The slot stays with the first turn until it finishes, so
taking the request out of the incoming queue doesn't open another place.

**Admission rejection** gives the sender an explicit answer. **Load
shedding** is the decision about what work to give up under pressure. A
web endpoint might turn a refusal into a 503, while a progress display
might discard an intermediate update and send the newest one later.
`GrainError::CallTimedOut` only tells you when the caller stopped waiting.
For writes that clients retry, give the operation an idempotency key.

## Give CPU work its own thread and queue

Suppose each print job also needs a checksum. A long Rust loop in an
async handler occupies the thread polling it. Start one dedicated DREAM
process with `ProcessSpec::thread`, and feed it through a bounded Tokio
channel. This channel is the worker's application mailbox. Its capacity
counts waiting jobs, and the worker can have one more job in hand.

Save this as `tests/checksum.rs`. Filling the queue before starting the
worker makes both its depth and the first rejection observable on any
machine.

```rust
use dreamvm::prelude::*;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

struct Job {
    bytes: Vec<u8>,
    reply: oneshot::Sender<u32>,
}

fn job(bytes: Vec<u8>) -> (Job, oneshot::Receiver<u32>) {
    let (reply, result) = oneshot::channel();
    (Job { bytes, reply }, result)
}

#[tokio::test]
async fn a_full_queue_sheds_a_job() -> Result<(), Box<dyn std::error::Error>> {
    let vm = Vm::start(VmConfig::new()).await?;
    let (jobs, mut inbox) = mpsc::channel::<Job>(1);
    let (first, answer) = job(vec![1, 2, 3]);
    assert!(jobs.try_send(first).is_ok());
    assert_eq!(jobs.max_capacity() - jobs.capacity(), 1);
    let (extra, _) = job(vec![4]);
    assert!(matches!(jobs.try_send(extra), Err(mpsc::error::TrySendError::Full(_))));

    let worker = vm
        .node()
        .spawn_process(ProcessSpec::thread(move |mut ctx| {
            ctx.ready();
            while let Some(job) = inbox.blocking_recv() {
                let sum = job.bytes.iter().fold(0_u32, |n, &b| n.wrapping_add(u32::from(b)));
                let _ = job.reply.send(sum);
            }
            Ok(())
        }))
        .await?;

    if let Some(process) = worker.summary().await? {
        eprintln!("unread process messages: {}", process.message_queue_len);
    }
    drop(jobs);
    let limit = Duration::from_secs(5);
    assert_eq!(tokio::time::timeout(limit, answer).await??, 6);
    worker.wait_timeout(limit).await?;
    assert_eq!(vm.stop().await?, ShutdownOutcome::Drained);
    Ok(())
}
```

Run `cargo test --test checksum`. Only the accepted bytes contribute to the
sum. Dropping the last sender lets the worker finish queued jobs and leave
its receive loop. An expired reply receiver can discard a late checksum
while that same thread moves on to the next job.

When you have live producers, sample `jobs.max_capacity() - jobs.capacity()`
alongside the count of full-queue refusals. For an ordinary DREAM process
receiving BEAM messages, `handle.summary().await?` gives you an
`Option<ProcessSummary>`. Its `message_queue_len` counts unread messages,
and `None` means the process is gone. Sample the queue your producers
actually use. To try a different backlog budget, raise the channel capacity
to two, admit a second job, and check that the third is the first refusal.
