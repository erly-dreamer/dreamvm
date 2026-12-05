#![deny(unexpected_cfgs)]

struct Typo;

#[rustler::resource_impl(register = false)]
impl rustler::Resource for Typo {
    fn destructor(self, _env: rustler::Env<'_>) {
        #[cfg(dreamvm_dev_reloda)]
        let _ = ();
    }
}

fn main() {}
