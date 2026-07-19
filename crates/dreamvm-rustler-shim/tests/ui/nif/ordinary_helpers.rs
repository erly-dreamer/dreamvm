use std::collections::HashMap;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};

rustler::init!("Elixir.Nif.OrdinaryHelpers");

#[rustler::nif]
fn option(value: Option<i64>) -> Option<i64> {
    value
}

#[rustler::nif]
fn optional_term(
    value: Option<rustler::Term<'_>>,
) -> Option<rustler::Term<'_>> {
    value
}

#[rustler::nif]
fn tagged(value: Result<i64, String>) -> Result<i64, String> {
    value
}

#[rustler::nif]
fn map_codec(value: HashMap<i64, String>) -> HashMap<i64, String> {
    value
}

#[rustler::nif]
fn map_iterator_root(iterator: rustler::MapIterator<'_>) -> usize {
    iterator.count()
}

#[rustler::nif]
fn map_iterator_module(iterator: rustler::types::map::MapIterator<'_>) -> usize {
    iterator.rev().count()
}

#[rustler::nif]
fn range(value: RangeInclusive<i64>) -> (i64, i64) {
    (*value.start(), *value.end())
}

#[rustler::nif]
fn path(value: &Path) -> PathBuf {
    value.to_owned()
}

#[rustler::nif]
fn truthy(value: rustler::types::truthy::Truthy) -> rustler::types::truthy::Truthy {
    value
}

#[rustler::nif]
fn erl_option(value: rustler::ErlOption<i64>) -> rustler::ErlOption<i64> {
    value
}

#[rustler::nif]
fn helpers<'a>(env: rustler::Env<'a>, term: rustler::Term<'a>) -> rustler::NifResult<rustler::Term<'a>> {
    let map = rustler::types::map::map_new(env).map_put("key", 1_i64)?;
    let map = map.map_update("key", 2_i64)?.map_remove("missing")?;
    let _ = map.map_get("key")?;
    let _ = map.map_size()?;
    let _ = rustler::Term::map_from_arrays(env, &["a"], &[1_i64])?;
    let _ = rustler::Term::map_from_pairs(env, &[("a", 1_i64)])?;

    let _ = term.get_type();
    let _ = rustler::dynamic::get_type(term);
    let _ = term.is_atom() || term.is_binary() || term.is_list() || term.is_tuple();
    let _external = term.to_binary();
    let _internal = term.hash_internal(17);
    let _portable = term.hash_phash2();
    let _truthy = rustler::types::atom::is_truthy(term);
    let ready = rustler::types::atom::ok();
    let _one_way_equality = ready == term;

    let structure = rustler::types::elixir_struct::make_ex_struct(
        env,
        "Elixir.Nif.OrdinaryHelpers",
    )?;
    let _module = rustler::types::elixir_struct::get_ex_struct_name(structure)?;

    let list = term.list_prepend(0_i64);
    let _ = list.list_get_cell()?;
    let _ = list.into_list_iterator()?;
    let tuple = rustler::types::tuple::make_tuple(env, &[term, map]);
    let _ = rustler::types::tuple::get_tuple(tuple)?;

    let binary = term.decode_as_binary()?;
    let owned = binary.to_owned().ok_or(rustler::Error::BadArg)?;
    let binary = owned.release(env);
    Ok(binary.to_term(env))
}

#[rustler::nif]
fn normal_env_helpers<'a>(env: rustler::Env<'a>) -> rustler::NifResult<rustler::Term<'a>> {
    fn assert_ord<T: Ord>() {}

    let pid = env.pid();
    let _alive = pid.clone().is_alive(env);
    assert_ord::<rustler::LocalPid>();

    let atom = rustler::Atom::from_bytes(env, &[0xe9])?;
    let _same = rustler::Atom::from_str(env, "é")?;
    let _existing = rustler::Atom::try_from_bytes(env, &[0xe9])?;
    let term = atom.clone().to_term(env);
    let _name = term.atom_to_string()?;
    let _decoded = rustler::Atom::from_term(term)?;

    Ok(env.error_tuple(pid))
}

fn main() {}
