fn requires_optional_serde(value: rustler::SerdeTerm<String>) -> usize {
    value.0.len()
}

fn main() {}
