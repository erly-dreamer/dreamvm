//! Leaf crate source. The test substitutes `FIELD` (which count the page shows)
//! and `COUNT` (what the first assign is called), then reloads the crate.

use std::io::Write as _;
use std::time::Duration;

use dreamvm::bif::{BifAsyncCtx, BifCallError, bif};
use dreamvm::imports::beam_module;
use dreamvm::prelude::*;
use dreamvm_liveview::prelude::*;

#[derive(Encode, Decode, Request)]
#[reply(i64)]
pub enum Gate {
    Amount,
}

#[derive(Assigns, Encode, Decode, Clone)]
pub struct Pair {
    pub count: i64,
    pub total: i64,
}

impl ComponentAssigns for Pair {
    fn template() -> &'static Template<Self> {
        heex!(Pair, "<b>{@FIELD}</b>")
    }
}

#[derive(Assigns)]
pub struct Page {
    pub COUNT: i64,
    pub total: i64,
    pub status: String,
    pub rows: KeyedRows<Pair>,
}

#[derive(LiveEvent)]
pub enum Event {
    Note { text: String },
    Reenter,
    Add,
    Panic { guard: String },
}

#[derive(LiveEvent)]
pub enum Info {
    Published,
}

/// Appends one byte to a file when dropped.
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

#[beam_module("Elixir.Phoenix.PubSub")]
mod pubsub {
    #[import(process)]
    pub(super) fn subscribe(pubsub: Atom, topic: String) -> Atom;
}

#[bif(module = "leaf_contract_native", typed)]
pub async fn twice(cx: &mut BifAsyncCtx<'_>, value: i64) -> Result<(Pid, i64), BifCallError> {
    cx.sleep(Duration::from_millis(5)).await?;
    let positive: i64 = cx.apply("erlang", "abs", &[value]).await?;
    Ok((cx.pid(), positive * 2))
}

pub struct LeafView;

impl LiveView for LeafView {
    const NAME: &'static str = "leaf_contract";
    type Assigns = Page;
    type Event = Event;
    type Info = Info;

    fn template() -> &'static Template<Page> {
        heex!(
            Page,
            "<section><p>{@FIELD}</p><i>{@status}</i>{@rows}</section>"
        )
    }

    fn mount(
        _: Payload<'_>,
        _: Payload<'_>,
        _: Payload<'_>,
        ctx: &MountCtx<'_>,
    ) -> Result<ViewStep<Page>, ViewError> {
        Ok(ctx.async_step(move |ctx| {
            Box::pin(async move {
                if ctx.connected() {
                    let name = atom("Elixir.Tokenboard.PubSub");
                    pubsub::subscribe(ctx, name, "leaf".into()).await?;
                }
                let pair = Pair { count: 1, total: 2 };
                let rows = KeyedRows::new(vec![(RowKey::from("row"), pair)])?;
                Ok(ViewReady::new(Page {
                    COUNT: 1,
                    total: 2,
                    status: "mounted".into(),
                    rows,
                }))
            })
        }))
    }

    async fn handle_event(
        event: Event,
        mut page: Page,
        ctx: &mut ViewCtx<'_>,
    ) -> Result<ViewReady<Page>, LiveViewError> {
        match event {
            Event::Note { text } => page.status = text,
            Event::Reenter => {
                let (_, (pid, value)): (Atom, (Pid, i64)) = ctx
                    .apply("Elixir.Tokenboard.HostProbe", "reenter", &[-21_i64])
                    .await?;
                page.status = format!("same={} value={value}", pid == ctx.pid());
            }
            Event::Add => {
                page.COUNT += ctx
                    .call(atom("leaf_gate"), Gate::Amount, Duration::from_secs(50))
                    .await?;
            }
            Event::Panic { guard } => {
                let _guard = DropGuard(guard);
                let _: i64 = ctx.apply("erlang", "abs", &[-1_i64]).await?;
                panic!("leaf callback panic probe");
            }
        }
        Ok(ViewReady::new(page))
    }

    async fn handle_info(
        info: Info,
        mut page: Page,
        _: &mut ViewCtx<'_>,
    ) -> Result<ViewReady<Page>, LiveViewError> {
        let Info::Published = info;
        page.status = "published".into();
        Ok(ViewReady::new(page))
    }
}

register_live_view!(LeafView);
