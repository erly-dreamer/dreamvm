use dreamvm_liveview::prelude::*;

#[derive(Assigns)]
struct Row {}

impl StreamRow for Row {
    const TEMPLATE: &'static Template<Self> = heex!(Self, "<li></li>");
}

#[derive(Assigns)]
struct Page {
    items: LiveStream<Row>,
}

fn main() {
    let _ = heex!(Page, r#"<ul id="items" phx-update="stream">{@items}</ul>"#);
}
