//! View lookup by a binary that does not start on a byte boundary.

use std::time::Duration;

use dreamvm::imports::beam_module;
use dreamvm::prelude::*;

#[beam_module("liveview_unaligned_name")]
mod probe {
    #[import]
    pub(super) fn template(view: String) -> (Vec<String>, i64, bool);
}

/// The static parts of `view`'s template.
pub fn statics(vm: &Vm, view: &str) -> Vec<String> {
    vm.node()
        .load_beam_bytes_blocking(include_bytes!(
            "../../fixtures/liveview_unaligned_name.beam"
        ))
        .unwrap();
    probe::template_blocking(vm.node(), view.into(), Duration::from_secs(10))
        .unwrap()
        .0
}
