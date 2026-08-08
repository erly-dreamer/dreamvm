use dreamvm_term::CompactTupleConsBackingV1;

fn reconstruct() {
    let _backing = CompactTupleConsBackingV1 {
        segments: Vec::new().into_boxed_slice(),
    };
}

fn main() {}
