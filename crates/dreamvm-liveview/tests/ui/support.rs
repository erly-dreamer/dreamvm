pub use dreamvm_liveview::prelude::*;
#[allow(unused_imports)]
pub use std::time::Duration;

#[derive(Assigns)]
pub struct Page {
    pub title: String,
}

pub fn template() -> &'static Template<Page> {
    heex!(Page, "<p>{@title}</p>")
}
