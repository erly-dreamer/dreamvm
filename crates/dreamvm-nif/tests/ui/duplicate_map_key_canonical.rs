use dreamvm_nif::Encode;

#[allow(non_snake_case)]
#[derive(Encode)]
struct DuplicateCanonicalKey {
    HTTPStatus: u16,
    HttpStatus: u16,
}

fn main() {}
