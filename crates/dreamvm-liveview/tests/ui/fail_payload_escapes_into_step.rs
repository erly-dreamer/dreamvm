// A payload borrows the caller heap, which moves once the step suspends.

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
        Ok(ctx.async_step(move |ctx| {
            Box::pin(async move {
                ctx.sleep(Duration::ZERO).await?;
                let title = params.get::<String>("title")?;
                Ok(ViewReady::new(Page { title }))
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
