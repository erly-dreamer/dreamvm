//! Feature-independent compile-time proofs for public call-arena auto traits.

use std::marker::PhantomData;

trait AmbiguousIfSend<Marker> {
    fn proof() {}
}

impl<T: ?Sized> AmbiguousIfSend<()> for PhantomData<T> {}
impl<T: ?Sized + Send> AmbiguousIfSend<u8> for PhantomData<T> {}

trait AmbiguousIfSync<Marker> {
    fn proof() {}
}

impl<T: ?Sized> AmbiguousIfSync<()> for PhantomData<T> {}
impl<T: ?Sized + Sync> AmbiguousIfSync<u8> for PhantomData<T> {}

macro_rules! assert_not_send_sync {
    ($ty:ty) => {
        let _ = <PhantomData<$ty> as AmbiguousIfSend<_>>::proof;
        let _ = <PhantomData<$ty> as AmbiguousIfSync<_>>::proof;
    };
}

#[test]
fn public_call_arena_handles_cannot_cross_threads() {
    // If any type gains Send or Sync, the corresponding marker has two
    // applicable implementations and type inference fails this test build.
    assert_not_send_sync!(rustler::Term<'static>);
    assert_not_send_sync!(rustler::MapIterator<'static>);
    assert_not_send_sync!(rustler::NewBinary<'static>);
}
