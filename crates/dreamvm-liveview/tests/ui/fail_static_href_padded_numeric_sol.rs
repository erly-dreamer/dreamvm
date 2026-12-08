// &#00000000047; (zero-padded numeric solidus) decodes to / making //evil.com protocol-relative.

#[path = "support.rs"]
mod support;
use support::*;

#[derive(Assigns)]
struct PadSolXss {
    pub label: String,
}

fn template() -> &'static Template<PadSolXss> {
    heex!(PadSolXss, r#"<a href="/&#00000000047;evil.com">{@label}</a>"#)
}

fn main() {}
