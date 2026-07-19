type SerdeAlias<T> = rustler::SerdeTerm<T>;

#[rustler::nif(schedule = "DirtyCpu")]
fn dirty_serde_alias(value: SerdeAlias<String>) -> usize {
    value.0.len()
}

rustler::init!("Elixir.InvalidDirtySerdeAlias");

fn main() {}
