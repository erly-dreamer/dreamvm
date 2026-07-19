struct Counter(u64);

impl rustler::Resource for Counter {}

fn construct(value: u64) -> rustler::ResourceArc<Counter> {
    Counter(value).into()
}

fn clone_and_read(resource: rustler::ResourceArc<Counter>) -> u64 {
    let clone = resource.clone();
    clone.0
}

fn encode<'call>(
    resource: &rustler::ResourceArc<Counter>,
    env: rustler::Env<'call>,
) -> rustler::Term<'call> {
    rustler::Encoder::encode(resource, env)
}

fn decode_owned<'call>(
    term: rustler::Term<'call>,
) -> rustler::NifResult<rustler::ResourceArc<Counter>> {
    rustler::Decoder::decode(term)
}

fn decode_borrowed<'call>(term: rustler::Term<'call>) -> Option<&'call Counter> {
    term.try_get_resource::<Counter>()
}

fn main() {}
