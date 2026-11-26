rustler::init!("Elixir.Fixture.NestedItemLifetime");

#[rustler::nif]
fn echo_with_nested_lifetimes<'a>(term: rustler::Term<'a>) -> rustler::Term<'a> {
    fn helper<'a>(s: &'a str) -> &'a str {
        s
    }

    struct Local<'a>(&'a str);

    let local = Local(helper("ok"));
    let hrtb: for<'b> fn(&'b str) -> &'b str = helper;
    let _ = hrtb(local.0);

    'a: loop {
        break 'a;
    }

    term
}

fn main() {}
