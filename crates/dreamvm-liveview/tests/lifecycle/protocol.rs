//! Messages shared by the lifecycle view and the host service it calls.

use dreamvm::prelude::*;
use dreamvm_liveview::prelude::*;

pub const SERVICE: &str = "liveview_lifecycle_service";

#[derive(Assigns, Encode, Decode, Clone, Debug, PartialEq, Eq)]
pub struct Detail {
    pub label: String,
}

impl ComponentAssigns for Detail {
    fn template() -> &'static Template<Self> {
        heex!(Detail, "<p>{@label}</p>")
    }
}

#[derive(Assigns, Encode, Decode, Clone, Debug, PartialEq, Eq)]
pub struct Page {
    pub app: String,
    pub accepted: i64,
    pub status: String,
    pub detail: Option<Component<Detail>>,
    pub rows: KeyedRows<Detail>,
}

#[derive(Encode, Decode, Request, Clone, Copy, Debug)]
#[reply(Answer)]
pub enum Ask {
    /// Answer with the current page.
    Read,
    /// Also send `service_note` to the caller.
    Notify,
    /// Accept the work and withhold the reply.
    Hold,
    /// Answer the withheld call, then this one.
    Release,
}

#[derive(Encode, Decode, Clone, Debug)]
pub struct Answer {
    pub caller: Pid,
    pub page: Page,
}
