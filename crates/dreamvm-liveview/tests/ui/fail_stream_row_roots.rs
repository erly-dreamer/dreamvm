use dreamvm_liveview::prelude::*;

#[derive(Assigns)]
struct Row {}

impl StreamRow for Row {
    const TEMPLATE: &'static Template<Self> =
        heex!(Self, "<li id={@stream_dom_id}></li><li></li>");
}

fn main() {}
