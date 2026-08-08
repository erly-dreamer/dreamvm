use std::num::NonZeroU32;

use dreamvm_term::SegmentId;

fn main() {
    let _ = SegmentId(NonZeroU32::new(1).unwrap());
}
