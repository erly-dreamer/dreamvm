// A `#[bif]`-shaped function holds a non-suspending environment and tries to
// invoke a suspension operation. The method-level capability bound keeps the
// failure on `IsSuspendable` and renders its corrective diagnostic.

use dreamvm_bif_traits::{BifEnv, BifProcess};

fn my_bif<P: BifProcess>(env: &mut BifEnv<'_, '_, P>) {
    env.__suspend_probe(); // ERROR: a BIF cannot suspend
}

fn main() {}
