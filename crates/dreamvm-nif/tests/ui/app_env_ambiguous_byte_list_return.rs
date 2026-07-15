use dreamvm_nif::app_env;

#[app_env("my_app")]
mod config {
    #[env]
    fn byte_values() -> Vec<u8>;
}

fn main() {}
