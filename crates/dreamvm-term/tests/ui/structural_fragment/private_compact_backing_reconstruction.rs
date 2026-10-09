use dreamvm_term::FragmentBackingV1;

fn reconstruct() {
    let _backing = FragmentBackingV1 {
        segments: Vec::new().into_boxed_slice().into(),
    };
}

fn main() {}
