rustler::init!("Elixir.Nif.NamePrecedence");

#[rustler::nif(name = "discarded_雪", name = "valid_final")]
fn name_precedence() {}

fn main() {
    assert_eq!(NAME_PRECEDENCE_NAME, "valid_final");
}
