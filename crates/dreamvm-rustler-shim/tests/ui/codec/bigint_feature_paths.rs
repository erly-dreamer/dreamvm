use rustler::BigInt as RootBigInt;
use rustler::types::BigInt as TypesBigInt;
#[allow(unused_imports)]
use rustler::types::big_int as _;

fn main() {
    let root = RootBigInt::from(1_u8);
    let types = TypesBigInt::from(2_u8);
    let _ = (root, types);
}
