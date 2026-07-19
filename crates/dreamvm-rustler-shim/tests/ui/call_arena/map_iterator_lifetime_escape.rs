fn escape<'call>(term: rustler::Term<'call>) -> rustler::MapIterator<'static> {
    rustler::MapIterator::new(term).unwrap()
}

fn main() {}
