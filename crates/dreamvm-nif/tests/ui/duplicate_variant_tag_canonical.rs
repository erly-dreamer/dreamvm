use dreamvm_nif::Encode;

#[allow(clippy::upper_case_acronyms)]
#[derive(Encode)]
enum DuplicateCanonicalTag {
    HTTPReady,
    HttpReady,
}

fn main() {}
