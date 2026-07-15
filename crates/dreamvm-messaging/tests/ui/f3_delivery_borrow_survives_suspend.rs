// A `TermRef` borrowed from an owned `Delivery` remains valid across a suspend.
// `Delivery::as_foreign_term` ties the view to the delivery's detached backing, which is
// disjoint from the mutable VM context used by the suspension operation.

use dreamvm_bif_traits::pole::CanSuspend;
use dreamvm_bif_traits::{BifProcess, Env};
use dreamvm_messaging::Delivery;

fn borrow_from_owned_delivery_survives_suspend<P: BifProcess>(
    env: &mut Env<'_, '_, P, CanSuspend>,
    delivery: Delivery<u8>,
) {
    // Borrows the owned `delivery`, not `env`.
    let borrowed = delivery.as_foreign_term();
    // The suspend point: needs `&mut env`, disjoint from `delivery`.
    env.__suspend_probe();
    // Still valid after the suspend -- the backing is owned, not slot-borrowed.
    let _ = borrowed;
}

fn main() {}
