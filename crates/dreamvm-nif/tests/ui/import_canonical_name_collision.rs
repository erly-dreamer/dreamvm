use dreamvm_nif::beam_module;

#[allow(non_snake_case)]
#[beam_module("wire_names")]
mod wire_names {
    #[import]
    fn HTTPStatus(code: u16) -> bool;

    #[import]
    fn HttpStatus(code: u16) -> bool;
}

fn main() {}
