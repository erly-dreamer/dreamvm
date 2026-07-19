use rustler::{NifTaggedEnum, NifUnitEnum, NifUntaggedEnum};

#[allow(non_camel_case_types)]
#[derive(NifUnitEnum)]
enum UnitChoice {
    HttpReady,
    r#type,
}

#[allow(non_snake_case)]
#[derive(NifTaggedEnum)]
enum TaggedChoice {
    Ready,
    Pair(i64, String),
    EmptyTuple(),
    Detail { HttpCode: i64, r#type: String },
    EmptyMap {},
}

#[derive(NifUntaggedEnum)]
enum UntaggedChoice {
    Signed(i64),
    Unsigned(u64),
    Text(String),
}

fn require_codec<T>()
where
    T: rustler::Encoder,
    for<'a> T: rustler::Decoder<'a>,
{
}

fn main() {
    require_codec::<UnitChoice>();
    require_codec::<TaggedChoice>();
    require_codec::<UntaggedChoice>();
}
