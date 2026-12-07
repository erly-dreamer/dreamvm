// The mount context ends with the callback.

#[path = "support.rs"]
mod support;
use support::*;

struct View;

impl LiveView for View {
    const NAME: &'static str = "ui";
    type Assigns = Page;
    type Event = NoEvent;
    type Info = NoInfo;

    fn template() -> &'static Template<Page> {
        template()
    }

    fn mount(
        params: Payload<'_>,
        _: Payload<'_>,
        _: Payload<'_>,
        ctx: &MountCtx<'_>,
    ) -> Result<ViewStep<Page>, ViewError> {
        let _ = params;
        Ok(ctx.async_step(move |_| {
            Box::pin(async move {
                Ok(ViewReady::new(Page {
                    title: ctx.connected().to_string(),
                }))
            })
        }))
    }

    async fn handle_event(
        _: NoEvent,
        page: Page,
        ctx: &mut ViewCtx<'_>,
    ) -> Result<ViewReady<Page>, LiveViewError> {
        ctx.sleep(Duration::ZERO).await?;
        Ok(ViewReady::new(page))
    }
}

register_live_view!(View);

fn main() {}
