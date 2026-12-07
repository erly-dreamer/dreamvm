//! View under test, compiled into the test binary or into a hot-reloaded leaf.

use std::io::Write as _;
use std::time::Duration;

use crate::protocol::{Answer, Ask, Page, SERVICE};
use dreamvm::bif::BifCallError;
use dreamvm::prelude::*;
use dreamvm::process::Mfa;
use dreamvm_liveview::prelude::*;

const LONG: Duration = Duration::from_secs(20);
const SHORT: Duration = Duration::from_millis(30);

#[derive(LiveEvent)]
pub enum Event {
    Identity,
    CaughtRaise,
    UncaughtRaise,
    UncaughtTimeout,
    RefreshFallback,
    LateReply,
    Hang { guard: String },
}

#[derive(LiveEvent)]
pub enum Info {
    Refresh,
    ReplyFromInfo,
}

/// Appends one byte to a file when dropped, so the host can count drops that
/// happen inside a leaf library.
struct DropGuard(String);

impl Drop for DropGuard {
    fn drop(&mut self) {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.0)
            .and_then(|mut file| file.write_all(b"x"))
            .ok();
    }
}

async fn ask(ctx: &mut ViewCtx<'_>, ask: Ask, timeout: Duration) -> Result<Answer, BifCallError> {
    ctx.call(atom(SERVICE), ask, timeout).await
}

async fn mailbox(ctx: &mut ViewCtx<'_>) -> Result<Vec<Atom>, LiveViewError> {
    let pid = ctx.pid();
    let (_, messages): (Atom, Vec<Atom>) = ctx
        .apply_typed_caught(
            Mfa::new(atom("erlang"), atom("process_info"), 2),
            (pid, atom("messages")),
        )
        .await?
        .map_err(|raised| BifCallError::Raised(Box::new(raised)))?;
    Ok(messages)
}

pub struct LifecycleView;

impl LiveView for LifecycleView {
    const NAME: &'static str = "lifecycle";
    type Assigns = Page;
    type Event = Event;
    type Info = Info;

    fn template() -> &'static Template<Page> {
        heex!(
            Page,
            "<main>{@app}{@accepted}{@status}{@detail}{@rows}</main>"
        )
    }

    fn mount(
        params: Payload<'_>,
        _: Payload<'_>,
        _: Payload<'_>,
        ctx: &MountCtx<'_>,
    ) -> Result<ViewStep<Page>, ViewError> {
        let reply = params.get::<Option<String>>("reply")?;
        let lexical_pid = ctx.pid();
        let connected = ctx.connected();
        Ok(ctx.async_step(move |ctx| {
            Box::pin(async move {
                let answer = ask(ctx, Ask::Read, LONG).await?;
                let mut page = answer.page;
                let same = answer.caller == lexical_pid
                    && lexical_pid == ctx.pid()
                    && connected == ctx.connected();
                page.status = format!("same={same} connected={connected}");
                let ready = ViewReady::new(page);
                match reply {
                    Some(text) => Ok(ready.reply([("text", text)])?),
                    None => Ok(ready),
                }
            })
        }))
    }

    async fn handle_event(
        event: Event,
        mut page: Page,
        ctx: &mut ViewCtx<'_>,
    ) -> Result<ViewReady<Page>, LiveViewError> {
        page.status = match event {
            Event::Identity => {
                let beam_self: Pid = ctx.apply("erlang", "self", &[] as &[i64]).await?;
                let answer = ask(ctx, Ask::Notify, LONG).await?;
                let same = beam_self == ctx.pid() && beam_self == answer.caller;
                format!("same={same} mailbox={:?}", mailbox(ctx).await?)
            }
            Event::CaughtRaise => {
                let raised = ctx
                    .apply_caught::<_, i64>("erlang", "error", &[atom("refresh_failed")])
                    .await?
                    .expect_err("erlang:error/1 raises");
                page = ask(ctx, Ask::Read, LONG).await?.page;
                format!("caught {raised}")
            }
            Event::UncaughtRaise => {
                ctx.apply::<_, i64>("erlang", "throw", &[atom("for_phoenix")])
                    .await?;
                "unreachable".to_owned()
            }
            Event::UncaughtTimeout => {
                ask(ctx, Ask::Hold, SHORT).await?;
                "unreachable".to_owned()
            }
            Event::RefreshFallback => {
                let status = match ask(ctx, Ask::Hold, SHORT).await {
                    Ok(_) => "refreshed",
                    Err(_) => "unacknowledged",
                };
                status.to_owned()
            }
            Event::LateReply => {
                let timed_out = ask(ctx, Ask::Hold, SHORT).await.is_err();
                // Answers the withheld call first, so its reply arrives while
                // this call is waiting.
                let released = ask(ctx, Ask::Release, LONG).await?.page.status;
                let next = ask(ctx, Ask::Read, LONG).await?.page.status;
                let mailbox = mailbox(ctx).await?;
                format!("timed_out={timed_out} {released} {next} mailbox={mailbox:?}")
            }
            Event::Hang { guard } => {
                let _guard = DropGuard(guard);
                ask(ctx, Ask::Hold, LONG).await?;
                "unreachable".to_owned()
            }
        };
        Ok(ViewReady::new(page).reply([("status", "handled")])?)
    }

    async fn handle_info(
        info: Info,
        page: Page,
        ctx: &mut ViewCtx<'_>,
    ) -> Result<ViewReady<Page>, LiveViewError> {
        match info {
            Info::Refresh => Ok(ViewReady::new(ask(ctx, Ask::Read, LONG).await?.page)),
            Info::ReplyFromInfo => Ok(ViewReady::new(page).reply([("status", "handled")])?),
        }
    }
}

register_live_view!(LifecycleView);
