use dreamvm_nif::Decode;

#[derive(Decode)]
enum DuplicateTag {
    Ready(u32),
    #[term(rename = "ready")]
    AlsoReady(String),
}

fn main() {}
