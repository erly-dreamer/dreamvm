use rustler::{NifException, NifMap, NifRecord, NifStruct, NifTuple};

#[derive(NifMap)]
struct NamedMap {
    r#override: i64,
    label: String,
}

#[derive(NifMap)]
struct EmptyMap;

#[derive(NifTuple)]
struct NamedTuple {
    left: i64,
    right: String,
}

#[derive(NifTuple)]
struct TupleStruct(i64, String);

#[derive(NifTuple)]
struct EmptyTuple;

#[derive(NifRecord)]
#[tag = "named_record"]
struct NamedRecord {
    value: i64,
}

#[derive(NifRecord)]
#[tag = "tuple_record"]
struct TupleRecord(i64, String);

#[derive(NifRecord)]
#[tag = "empty_record"]
struct EmptyRecord;

#[derive(NifStruct)]
#[module = "Fixture.Struct"]
struct ElixirStruct {
    value: i64,
}

#[derive(NifStruct)]
#[module = "Fixture.EmptyStruct"]
struct EmptyStruct;

#[derive(NifException)]
#[module = "Fixture.Exception"]
struct ElixirException {
    message: String,
}

#[derive(NifException)]
#[module = "Fixture.EmptyException"]
struct EmptyException;

fn require_codec<T>()
where
    T: rustler::Encoder,
    for<'a> T: rustler::Decoder<'a>,
{
}

fn main() {
    require_codec::<NamedMap>();
    require_codec::<EmptyMap>();
    require_codec::<NamedTuple>();
    require_codec::<TupleStruct>();
    require_codec::<EmptyTuple>();
    require_codec::<NamedRecord>();
    require_codec::<TupleRecord>();
    require_codec::<EmptyRecord>();
    require_codec::<ElixirStruct>();
    require_codec::<EmptyStruct>();
    require_codec::<ElixirException>();
    require_codec::<EmptyException>();
}
