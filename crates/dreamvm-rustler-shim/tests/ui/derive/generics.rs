use rustler::{NifMap, NifTuple};

#[derive(NifMap)]
struct GenericMap<'a, T, const N: usize>
where
    T: Clone,
{
    label: &'a str,
    value: T,
}

#[derive(NifTuple)]
struct GenericTuple<T>(T);

fn require_codec<T>()
where
    T: rustler::Encoder,
    for<'a> T: rustler::Decoder<'a>,
{
}

fn require_borrowed_codec<'a>()
where
    GenericMap<'a, i64, 3>: rustler::Encoder + rustler::Decoder<'a>,
{
}

fn main() {
    require_borrowed_codec();
    require_codec::<GenericTuple<String>>();
}
