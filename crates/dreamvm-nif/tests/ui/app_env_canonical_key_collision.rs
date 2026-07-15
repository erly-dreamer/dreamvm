use dreamvm_nif::app_env;

#[allow(non_snake_case)]
#[app_env("wire_names")]
mod wire_names {
    #[env]
    fn HTTPPort() -> u16;

    #[env]
    fn HttpPort() -> u16;
}

fn main() {}
