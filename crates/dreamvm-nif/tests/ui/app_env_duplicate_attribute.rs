use dreamvm_nif::app_env;

#[app_env("my_app")]
mod config {
    #[env]
    #[env("other")]
    fn retries() -> u32;
}

fn main() {}
