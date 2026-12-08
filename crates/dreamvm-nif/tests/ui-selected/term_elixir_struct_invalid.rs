use dreamvm_nif::{Decode, Encode};

#[derive(Encode)]
#[term(elixir_struct = "MyApp.User", tuple)]
struct Tuple {
    name: String,
}

#[derive(Decode)]
#[term(keys = "binary", elixir_struct = "MyApp.User")]
struct BinaryKeys {
    name: String,
}

#[derive(Encode)]
#[term(elixir_struct = "MyApp.User")]
struct ReservedField {
    __struct__: String,
}

#[derive(Decode)]
#[term(elixir_struct = "MyApp.User")]
struct ReservedRename {
    #[term(rename = "__struct__")]
    name: String,
}

#[derive(Encode)]
#[term(elixir_struct = "MyApp.User")]
struct Positional(String);

#[derive(Decode)]
#[term(elixir_struct = "my_app.User")]
struct BadModule {}

#[derive(Encode)]
#[term(elixir_struct = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA")]
struct TooLongAfterPrefix {}

fn main() {}
