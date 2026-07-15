use dreamvm_nif::app_env;

#[app_env("my_app")]
mod config {
    #[env]
    fn retries() -> Result<u32, String>;
}

fn main() {}
