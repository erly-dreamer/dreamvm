// F3-positive (tribunal, v0.8 C2) -- the owned-delivery invariant made to
// compile. A `TermRef` borrowed from an OWNED `Delivery` is held ACROSS a
// suspend (the `__suspend_probe`, which pins the real suspend verbs' encoding
// and takes `&mut Env`). It COMPILES because `Delivery::borrow` ties its
// lifetime to the `Delivery` value, which owns its detached backing and is
// disjoint from the `&mut Env` reborrow -- exactly the property the whole
// suspend borrow story rests on (03-env-and-suspend.md "THE OWNED-DELIVERY
// INVARIANT"). A future `'a`-tied zero-copy `Delivery` that borrowed from the
// fiber/env would make this fail; that it compiles is the guard.

use dreamvm_bif_traits::pole::CanSuspend;
use dreamvm_bif_traits::{BifProcess, Env};
use dreamvm_messaging::Delivery;

fn borrow_from_owned_delivery_survives_suspend<P: BifProcess>(
    env: &mut Env<'_, '_, P, CanSuspend>,
    delivery: Delivery<u8>,
) {
    // Borrows the OWNED `delivery`, not `env`.
    let borrowed = delivery.borrow();
    // The suspend point: needs `&mut env`, disjoint from `delivery`.
    env.__suspend_probe();
    // Still valid after the suspend -- the backing is owned, not slot-borrowed.
    let _ = borrowed;
}

fn main() {}
