use rustler::{NifTaggedEnum, NifUntaggedEnum};

#[derive(NifTaggedEnum)]
enum GenericTagged<'a, T, const N: usize>
where
    T: Clone,
{
    Borrowed(&'a str),
    Value(T),
}

#[derive(NifUntaggedEnum)]
enum GenericUntagged<'a, T>
where
    T: Clone,
{
    Borrowed(&'a str),
    Value(T),
}

fn require_borrowed_codec<'a>()
where
    GenericTagged<'a, i64, 3>: rustler::Encoder + rustler::Decoder<'a>,
    GenericUntagged<'a, i64>: rustler::Encoder + rustler::Decoder<'a>,
{
}

fn main() {
    require_borrowed_codec();
}
