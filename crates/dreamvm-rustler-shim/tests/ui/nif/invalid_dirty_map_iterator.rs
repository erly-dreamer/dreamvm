rustler::init!("Elixir.Nif.InvalidDirtyMapIterator");

#[rustler::nif(schedule = "DirtyCpu")]
fn invalid(iterator: rustler::MapIterator<'_>) -> usize {
    iterator.count()
}

fn main() {}
