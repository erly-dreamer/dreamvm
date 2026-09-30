use dreamvm_bif_macro::bif;

#[bif(
    module = "test",
    charge_owner = "body",
    charge_owner = "continuation"
)]
fn duplicate<'call>(call: &mut dreamvm_bif_traits::NativeCall<'call>, args: dreamvm_bif_traits::BifArgs<'call>) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_argument(args, 0).expect("declared argument")
}

fn main() {}
