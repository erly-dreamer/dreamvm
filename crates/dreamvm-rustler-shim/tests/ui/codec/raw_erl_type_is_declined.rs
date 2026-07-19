use rustler::Term;

fn raw_type(term: Term<'_>) {
    let _ = term.get_erl_type();
}

fn main() {}
