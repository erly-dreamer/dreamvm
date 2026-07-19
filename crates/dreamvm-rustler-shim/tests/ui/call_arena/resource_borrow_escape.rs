struct Counter;

impl rustler::Resource for Counter {}

fn escape(term: rustler::Term<'_>) -> &'static Counter {
    term.try_get_resource::<Counter>().unwrap()
}

fn main() {}
