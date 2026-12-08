use dreamvm_liveview::prelude::*;

#[derive(Assigns)]
struct Row {}

impl StreamRow for Row {
    const TEMPLATE: &'static Template<Self> = heex!(Self, "<li id={@stream_dom_id}></li>");
}

#[derive(Assigns)]
struct Page {
    items: LiveStream<Row>,
}

fn main() {
    let _ = heex!(Page, r#"<ul id="items">{@items}</ul>"#);
    let _ = heex!(Page, r#"<ul phx-update="stream">{@items}</ul>"#);
    let _ = heex!(Page, r#"<ul id phx-update="stream">{@items}</ul>"#);
    let _ = heex!(Page, r#"<ul id="" phx-update="stream">{@items}</ul>"#);
}
