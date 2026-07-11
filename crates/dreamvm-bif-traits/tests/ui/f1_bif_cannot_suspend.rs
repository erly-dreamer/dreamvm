// F1 (tribunal, promoted from spikes/type-skeleton at B3) -- a #[bif]-shaped
// fn holds &mut BifEnv (the NoSuspend pole) and names a suspend verb. The
// typestate forbids it: NoSuspend does not implement IsSuspendable, and the
// method-level bound makes the failure an E0277 with the
// #[diagnostic::on_unimplemented] hint RENDERED (the load-bearing encoding --
// an impl-block encoding would fail as a hintless E0599).

use dreamvm_bif_traits::{BifEnv, BifProcess};

fn my_bif<P: BifProcess>(env: &mut BifEnv<'_, '_, P>) {
    env.__suspend_probe(); // ERROR: a BIF cannot suspend
}

fn main() {}
