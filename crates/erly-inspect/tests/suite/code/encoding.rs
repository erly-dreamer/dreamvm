use dreamvm_test_support::otp_harness::mock::atom;
use erly_etf::Term;
use erly_inspect::code::{
    PathCache, PathNameOrDir, RpcEnvelope, encode_add_path_cache_call, encode_add_path_call,
    encode_add_patha_cache_call, encode_add_patha_call, encode_add_paths_cache_call,
    encode_add_paths_call, encode_add_pathsa_cache_call, encode_add_pathsa_call,
    encode_add_pathsz_cache_call, encode_add_pathsz_call, encode_add_pathz_cache_call,
    encode_add_pathz_call, encode_all_loaded_call, encode_clear_cache_call, encode_del_path_call,
    encode_del_paths_call, encode_delete_call, encode_ensure_loaded_call,
    encode_ensure_modules_loaded_call, encode_get_mode_call, encode_get_path_call,
    encode_is_loaded_call, encode_load_abs_call, encode_load_abs2_call, encode_load_binary_call,
    encode_load_file_call, encode_module_status_all_call, encode_module_status_call,
    encode_module_status_list_call, encode_purge_call, encode_replace_path_cache_call,
    encode_replace_path_call, encode_set_path_cache_call, encode_set_path_call,
    encode_soft_purge_call, encode_where_is_file_call, encode_which_call,
};

/// Mirror of the production `str_to_charlist` encoding: byte-valued
/// scalars as `Term::SmallInteger` (so ETF writes them compactly) and
/// wider scalars as `Term::Integer`.
fn charlist(s: &str) -> Term {
    let elems: Vec<Term> = s
        .chars()
        .map(|c| {
            let n = c as u32;
            if n <= u8::MAX as u32 {
                Term::SmallInteger(n as u8)
            } else {
                Term::Integer(n as i32)
            }
        })
        .collect();
    if elems.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements: elems,
            tail: Box::new(Term::Nil),
        }
    }
}

fn extract_list_elements(t: &Term) -> &[Term] {
    match t {
        Term::List { elements, tail } => {
            assert_eq!(
                tail.as_ref(),
                &Term::Nil,
                "expected proper list with Nil tail, got tail {tail:?}"
            );
            elements.as_slice()
        }
        Term::Nil => &[],
        _ => panic!("expected list, got {t:?}"),
    }
}

// ---------------------------------------------------------------------------
// code:all_loaded/0
// ---------------------------------------------------------------------------

#[test]
fn all_loaded_module_and_function() {
    let env: RpcEnvelope = encode_all_loaded_call();
    assert_eq!(env.module.as_str(), "code");
    assert_eq!(env.function.as_str(), "all_loaded");
}

#[test]
fn all_loaded_args_is_nil() {
    let env = encode_all_loaded_call();
    assert_eq!(env.args, Term::Nil, "all_loaded/0 takes no arguments");
}

#[test]
fn all_loaded_label() {
    let env = encode_all_loaded_call();
    assert_eq!(env.label, "code:all_loaded");
}

// ---------------------------------------------------------------------------
// code:which/1
// ---------------------------------------------------------------------------

#[test]
fn which_module_and_function() {
    let m = atom("kernel");
    let env = encode_which_call(&m);
    assert_eq!(env.module.as_str(), "code");
    assert_eq!(env.function.as_str(), "which");
}

#[test]
fn which_args_contains_module_atom() {
    let m = atom("kernel");
    let env = encode_which_call(&m);
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 1, "which/1 takes 1 arg (the module)");
    assert!(
        matches!(&elems[0], Term::Atom(a) if a.as_str() == "kernel"),
        "first arg should be atom `kernel`, got {:?}",
        elems[0]
    );
}

#[test]
fn which_label() {
    let m = atom("kernel");
    let env = encode_which_call(&m);
    assert_eq!(env.label, "code:which");
}

// ---------------------------------------------------------------------------
// code:module_status/1
// ---------------------------------------------------------------------------

#[test]
fn module_status_module_and_function() {
    let m = atom("kernel");
    let env = encode_module_status_call(&m);
    assert_eq!(env.module.as_str(), "code");
    assert_eq!(env.function.as_str(), "module_status");
}

#[test]
fn module_status_args_contains_module_atom() {
    let m = atom("stdlib");
    let env = encode_module_status_call(&m);
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 1, "module_status/1 takes 1 arg");
    assert!(
        matches!(&elems[0], Term::Atom(a) if a.as_str() == "stdlib"),
        "first arg should be atom `stdlib`, got {:?}",
        elems[0]
    );
}

#[test]
fn module_status_label() {
    let m = atom("stdlib");
    let env = encode_module_status_call(&m);
    assert_eq!(env.label, "code:module_status");
}

// ---------------------------------------------------------------------------
// code:purge/1
// ---------------------------------------------------------------------------

#[test]
fn purge_module_and_function() {
    let m = atom("mymod");
    let env = encode_purge_call(&m);
    assert_eq!(env.module.as_str(), "code");
    assert_eq!(env.function.as_str(), "purge");
}

#[test]
fn purge_args_contains_module_atom() {
    let m = atom("mymod");
    let env = encode_purge_call(&m);
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 1, "purge/1 takes 1 arg");
    assert!(
        matches!(&elems[0], Term::Atom(a) if a.as_str() == "mymod"),
        "first arg should be atom `mymod`, got {:?}",
        elems[0]
    );
}

#[test]
fn purge_label() {
    let m = atom("mymod");
    let env = encode_purge_call(&m);
    assert_eq!(env.label, "code:purge");
}

// ---------------------------------------------------------------------------
// code:soft_purge/1
// ---------------------------------------------------------------------------

#[test]
fn soft_purge_module_and_function() {
    let m = atom("mymod");
    let env = encode_soft_purge_call(&m);
    assert_eq!(env.module.as_str(), "code");
    assert_eq!(env.function.as_str(), "soft_purge");
}

#[test]
fn soft_purge_args_contains_module_atom() {
    let m = atom("mymod");
    let env = encode_soft_purge_call(&m);
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 1, "soft_purge/1 takes 1 arg");
    assert!(
        matches!(&elems[0], Term::Atom(a) if a.as_str() == "mymod"),
        "first arg should be atom `mymod`, got {:?}",
        elems[0]
    );
}

#[test]
fn soft_purge_label() {
    let m = atom("mymod");
    let env = encode_soft_purge_call(&m);
    assert_eq!(env.label, "code:soft_purge");
}

// ---------------------------------------------------------------------------
// code:module_status/1 (list form)
// ---------------------------------------------------------------------------

#[test]
fn module_status_list_module_and_function() {
    let modules = [atom("kernel"), atom("stdlib"), atom("myapp")];
    let env = encode_module_status_list_call(modules);
    assert_eq!(env.module.as_str(), "code");
    assert_eq!(env.function.as_str(), "module_status");
}

#[test]
fn module_status_list_args_wraps_module_list() {
    let modules = [atom("kernel"), atom("stdlib"), atom("myapp")];
    let env = encode_module_status_list_call(modules);
    // args is [Modules] -- the outer list contains the single argument (the module list).
    let outer = extract_list_elements(&env.args);
    assert_eq!(
        outer.len(),
        1,
        "module_status/1 list form passes one argument"
    );
    // The inner element is the proper list of atoms.
    let inner = extract_list_elements(&outer[0]);
    assert_eq!(inner.len(), 3, "inner list has one entry per module");
    assert!(
        matches!(&inner[0], Term::Atom(a) if a.as_str() == "kernel"),
        "first module: {:?}",
        inner[0]
    );
    assert!(
        matches!(&inner[1], Term::Atom(a) if a.as_str() == "stdlib"),
        "second module: {:?}",
        inner[1]
    );
    assert!(
        matches!(&inner[2], Term::Atom(a) if a.as_str() == "myapp"),
        "third module: {:?}",
        inner[2]
    );
}

#[test]
fn module_status_list_label() {
    let modules = [atom("kernel")];
    let env = encode_module_status_list_call(modules);
    assert_eq!(env.label, "code:module_status/1[list]");
}

#[test]
fn module_status_list_empty_iterator_encodes_nil_inner_list() {
    let env = encode_module_status_list_call(std::iter::empty());
    // args = [[]] = [Nil]; the outer arg-list has one element which is Nil.
    let outer = extract_list_elements(&env.args);
    assert_eq!(outer.len(), 1);
    assert_eq!(outer[0], Term::Nil, "empty module list encodes as Nil");
}

// ---------------------------------------------------------------------------
// code:module_status/0 (no-arg form)
// ---------------------------------------------------------------------------

#[test]
fn module_status_all_module_and_function() {
    let env = encode_module_status_all_call();
    assert_eq!(env.module.as_str(), "code");
    assert_eq!(env.function.as_str(), "module_status");
}

#[test]
fn module_status_all_args_is_nil() {
    let env = encode_module_status_all_call();
    assert_eq!(env.args, Term::Nil, "module_status/0 takes no arguments");
}

#[test]
fn module_status_all_label() {
    let env = encode_module_status_all_call();
    assert_eq!(env.label, "code:module_status/0");
}

// ---------------------------------------------------------------------------
// code:get_path/0
// ---------------------------------------------------------------------------

#[test]
fn get_path_module_and_function() {
    let env = encode_get_path_call();
    assert_eq!(env.module.as_str(), "code");
    assert_eq!(env.function.as_str(), "get_path");
}

#[test]
fn get_path_args_is_nil() {
    let env = encode_get_path_call();
    assert_eq!(env.args, Term::Nil, "get_path/0 takes no arguments");
}

#[test]
fn get_path_label() {
    let env = encode_get_path_call();
    assert_eq!(env.label, "code:get_path");
}

// ---------------------------------------------------------------------------
// code:get_mode/0
// ---------------------------------------------------------------------------

#[test]
fn get_mode_module_and_function() {
    let env = encode_get_mode_call();
    assert_eq!(env.module.as_str(), "code");
    assert_eq!(env.function.as_str(), "get_mode");
}

#[test]
fn get_mode_args_is_nil() {
    let env = encode_get_mode_call();
    assert_eq!(env.args, Term::Nil, "get_mode/0 takes no arguments");
}

#[test]
fn get_mode_label() {
    let env = encode_get_mode_call();
    assert_eq!(env.label, "code:get_mode");
}

// ---------------------------------------------------------------------------
// Structural: the which/module_status/purge/soft_purge callers target "code"
// ---------------------------------------------------------------------------

#[test]
fn selected_callers_target_code_module() {
    let m = atom("kernel");
    let envs = [
        encode_which_call(&m),
        encode_module_status_call(&m),
        encode_purge_call(&m),
        encode_soft_purge_call(&m),
    ];
    for env in &envs {
        assert_eq!(
            env.module.as_str(),
            "code",
            "{}:{} should target `code` module",
            env.module.as_str(),
            env.function.as_str()
        );
    }
}

/// `RpcEnvelope` is `Clone`.
#[test]
fn rpc_envelope_is_clone() {
    let env: RpcEnvelope = encode_all_loaded_call();
    let _clone = env.clone();
}

// ---------------------------------------------------------------------------
// code:add_path/1, code:add_patha/1, code:add_pathz/1
// ---------------------------------------------------------------------------

#[test]
fn add_path_module_function_and_args() {
    let env = encode_add_path_call("/tmp");
    assert_eq!(env.module.as_str(), "code");
    assert_eq!(env.function.as_str(), "add_path");
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 1, "add_path/1 takes 1 arg");
    assert_eq!(env.label, "code:add_path");
}

#[test]
fn add_path_encodes_dir_as_charlist() {
    let env = encode_add_path_call("/a");
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems[0], charlist("/a"));
}

#[test]
fn add_patha_module_function_and_args() {
    let env = encode_add_patha_call("/tmp");
    assert_eq!(env.module.as_str(), "code");
    assert_eq!(env.function.as_str(), "add_patha");
    assert_eq!(extract_list_elements(&env.args).len(), 1);
    assert_eq!(env.label, "code:add_patha");
}

#[test]
fn add_pathz_module_function_and_args() {
    let env = encode_add_pathz_call("/tmp");
    assert_eq!(env.module.as_str(), "code");
    assert_eq!(env.function.as_str(), "add_pathz");
    assert_eq!(extract_list_elements(&env.args).len(), 1);
    assert_eq!(env.label, "code:add_pathz");
}

#[test]
fn add_path_cache_args_carries_cache_atom() {
    let env = encode_add_path_cache_call("/tmp", PathCache::Cache);
    assert_eq!(env.module.as_str(), "code");
    assert_eq!(env.function.as_str(), "add_path");
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 2, "add_path/2 takes 2 args");
    assert_eq!(elems[0], charlist("/tmp"));
    assert!(matches!(&elems[1], Term::Atom(a) if a.as_str() == "cache"));
    assert_eq!(env.label, "code:add_path/2");
}

#[test]
fn add_patha_cache_args_carries_nocache_atom() {
    let env = encode_add_patha_cache_call("/tmp", PathCache::NoCache);
    assert_eq!(env.module.as_str(), "code");
    assert_eq!(env.function.as_str(), "add_patha");
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 2, "add_patha/2 takes 2 args");
    assert_eq!(elems[0], charlist("/tmp"));
    assert!(matches!(&elems[1], Term::Atom(a) if a.as_str() == "nocache"));
    assert_eq!(env.label, "code:add_patha/2");
}

#[test]
fn add_pathz_cache_args_carries_cache_atom() {
    let env = encode_add_pathz_cache_call("/tmp", PathCache::Cache);
    assert_eq!(env.module.as_str(), "code");
    assert_eq!(env.function.as_str(), "add_pathz");
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 2, "add_pathz/2 takes 2 args");
    assert_eq!(elems[0], charlist("/tmp"));
    assert!(matches!(&elems[1], Term::Atom(a) if a.as_str() == "cache"));
    assert_eq!(env.label, "code:add_pathz/2");
}

// ---------------------------------------------------------------------------
// code:del_path/1
// ---------------------------------------------------------------------------

#[test]
fn del_path_dir_variant_encodes_charlist() {
    let env = encode_del_path_call(PathNameOrDir::Dir("/tmp".to_owned()));
    assert_eq!(env.module.as_str(), "code");
    assert_eq!(env.function.as_str(), "del_path");
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 1);
    assert_eq!(elems[0], charlist("/tmp"));
    assert_eq!(env.label, "code:del_path");
}

#[test]
fn del_path_name_variant_encodes_atom() {
    let name = atom("mnesia");
    let env = encode_del_path_call(PathNameOrDir::Name(name));
    assert_eq!(env.module.as_str(), "code");
    assert_eq!(env.function.as_str(), "del_path");
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 1);
    assert!(
        matches!(&elems[0], Term::Atom(a) if a.as_str() == "mnesia"),
        "expected atom `mnesia`, got {:?}",
        elems[0]
    );
    assert_eq!(env.label, "code:del_path");
}

#[test]
fn del_path_name_keeps_atom_backing_identity() {
    // Use a >22-byte application name so `Atom` is `Shared(Arc<str>)` rather
    // than stack-inlined, letting `.as_ptr()` verify the encoded atom shares
    // the source string's backing allocation (no copy of the name bytes),
    // whether the handle was moved or the `Arc` cloned.
    let name = atom("long_application_name_over_inline_limit");
    let name_ptr = name.as_str().as_ptr();

    let env = encode_del_path_call(PathNameOrDir::Name(name));
    let elems = extract_list_elements(&env.args);
    let Term::Atom(encoded) = &elems[0] else {
        panic!("expected application-name atom");
    };

    assert_eq!(encoded.as_str().as_ptr(), name_ptr);
}

// ---------------------------------------------------------------------------
// code:set_path/1
// ---------------------------------------------------------------------------

#[test]
fn set_path_module_function_and_args() {
    let env = encode_set_path_call(&["/a".to_owned(), "/b".to_owned()]);
    assert_eq!(env.module.as_str(), "code");
    assert_eq!(env.function.as_str(), "set_path");
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 1, "set_path/1 takes 1 arg (the path list)");
    let inner = extract_list_elements(&elems[0]);
    assert_eq!(inner, &[charlist("/a"), charlist("/b")]);
    assert_eq!(env.label, "code:set_path");
}

#[test]
fn set_path_empty_list_encodes_nil_inner_list() {
    let env = encode_set_path_call(&[]);
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems[0], Term::Nil);
}

#[test]
fn set_path_cache_args_carries_cache_atom() {
    let env = encode_set_path_cache_call(&["/tmp".to_owned()], PathCache::Cache);
    assert_eq!(env.module.as_str(), "code");
    assert_eq!(env.function.as_str(), "set_path");
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 2, "set_path/2 takes 2 args");
    assert_eq!(elems[0], charlist_list(&["/tmp".to_owned()]));
    assert!(matches!(&elems[1], Term::Atom(a) if a.as_str() == "cache"));
    assert_eq!(env.label, "code:set_path/2");
}

// ---------------------------------------------------------------------------
// code:replace_path/2,3
// ---------------------------------------------------------------------------

#[test]
fn replace_path_module_function_and_args() {
    let name = atom("mnesia");
    let env = encode_replace_path_call(&name, "/new/mnesia/ebin");
    assert_eq!(env.module.as_str(), "code");
    assert_eq!(env.function.as_str(), "replace_path");
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 2, "replace_path/2 takes 2 args");
    assert!(matches!(&elems[0], Term::Atom(a) if a.as_str() == "mnesia"));
    assert_eq!(elems[1], charlist("/new/mnesia/ebin"));
    assert_eq!(env.label, "code:replace_path/2");
}

#[test]
fn replace_path_cache_module_function_and_args() {
    for (cache, dir, cache_flag) in [
        (PathCache::Cache, "/new/mnesia/ebin", "cache"),
        (PathCache::NoCache, "/replacement/x", "nocache"),
    ] {
        let name = atom("mnesia");
        let env = encode_replace_path_cache_call(&name, dir, cache);
        assert_eq!(env.module.as_str(), "code");
        assert_eq!(env.function.as_str(), "replace_path");
        let elems = extract_list_elements(&env.args);
        assert_eq!(elems.len(), 3, "replace_path/3 takes 3 args");
        assert!(matches!(&elems[0], Term::Atom(a) if a.as_str() == "mnesia"));
        assert_eq!(elems[1], charlist(dir));
        assert!(matches!(&elems[2], Term::Atom(a) if a.as_str() == cache_flag));
        assert_eq!(env.label, "code:replace_path/3");
    }
}

// ---------------------------------------------------------------------------
// code:load_file/1
// ---------------------------------------------------------------------------

#[test]
fn load_file_module_function_and_args() {
    let m = atom("oracle_eph");
    let env = encode_load_file_call(&m);
    assert_eq!(env.module.as_str(), "code");
    assert_eq!(env.function.as_str(), "load_file");
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 1);
    assert!(matches!(&elems[0], Term::Atom(a) if a.as_str() == "oracle_eph"));
    assert_eq!(env.label, "code:load_file");
}

// ---------------------------------------------------------------------------
// code:load_abs/1,2
// ---------------------------------------------------------------------------

#[test]
fn load_abs_module_function_and_args() {
    let env = encode_load_abs_call("/tmp/oracle_eph");
    assert_eq!(env.module.as_str(), "code");
    assert_eq!(env.function.as_str(), "load_abs");
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 1);
    assert_eq!(elems[0], charlist("/tmp/oracle_eph"));
    assert_eq!(env.label, "code:load_abs/1");
}

#[test]
fn load_abs2_module_function_and_args() {
    let m = atom("oracle_eph");
    let env = encode_load_abs2_call("/tmp/oracle_eph", &m);
    assert_eq!(env.function.as_str(), "load_abs");
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 2, "load_abs/2 takes 2 args");
    assert_eq!(elems[0], charlist("/tmp/oracle_eph"));
    assert!(matches!(&elems[1], Term::Atom(a) if a.as_str() == "oracle_eph"));
    assert_eq!(env.label, "code:load_abs/2");
}

// ---------------------------------------------------------------------------
// code:load_binary/3
// ---------------------------------------------------------------------------

#[test]
fn load_binary_module_function_and_args() {
    let m = atom("oracle_lb");
    let bytes = vec![1u8, 2, 3, 4];
    let allocation = bytes.as_ptr();
    let env = encode_load_binary_call(&m, "oracle_lb.beam", bytes);
    assert_eq!(env.module.as_str(), "code");
    assert_eq!(env.function.as_str(), "load_binary");
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 3, "load_binary/3 takes 3 args");
    assert!(matches!(&elems[0], Term::Atom(a) if a.as_str() == "oracle_lb"));
    assert_eq!(elems[1], charlist("oracle_lb.beam"));
    let binary = match &elems[2] {
        Term::Binary(binary) => binary,
        other => panic!("expected binary, got {other:?}"),
    };
    assert_eq!(binary, &[1, 2, 3, 4]);
    assert_eq!(
        binary.as_ptr(),
        allocation,
        "owned binary allocation must move into the envelope"
    );
    assert_eq!(env.label, "code:load_binary");
}

// ---------------------------------------------------------------------------
// code:ensure_loaded/1
// ---------------------------------------------------------------------------

#[test]
fn ensure_loaded_module_function_and_args() {
    let m = atom("lists");
    let env = encode_ensure_loaded_call(&m);
    assert_eq!(env.module.as_str(), "code");
    assert_eq!(env.function.as_str(), "ensure_loaded");
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 1);
    assert!(matches!(&elems[0], Term::Atom(a) if a.as_str() == "lists"));
    assert_eq!(env.label, "code:ensure_loaded");
}

// ---------------------------------------------------------------------------
// code:ensure_modules_loaded/1
// ---------------------------------------------------------------------------

#[test]
fn ensure_modules_loaded_module_function_and_args() {
    let mods = [atom("lists"), atom("kernel")];
    let env = encode_ensure_modules_loaded_call(mods);
    assert_eq!(env.module.as_str(), "code");
    assert_eq!(env.function.as_str(), "ensure_modules_loaded");
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 1, "ensure_modules_loaded/1 takes 1 arg");
    let inner = extract_list_elements(&elems[0]);
    assert_eq!(inner.len(), 2);
    assert!(matches!(&inner[0], Term::Atom(a) if a.as_str() == "lists"));
    assert!(matches!(&inner[1], Term::Atom(a) if a.as_str() == "kernel"));
    assert_eq!(env.label, "code:ensure_modules_loaded");
}

#[test]
fn ensure_modules_loaded_empty_iterator_encodes_nil_inner_list() {
    let env = encode_ensure_modules_loaded_call(std::iter::empty());
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 1, "ensure_modules_loaded/1 takes 1 arg");
    assert_eq!(elems[0], Term::Nil);
}

// ---------------------------------------------------------------------------
// code:delete/1
// ---------------------------------------------------------------------------

#[test]
fn delete_module_function_and_args() {
    let m = atom("oracle_lb");
    let env = encode_delete_call(&m);
    assert_eq!(env.module.as_str(), "code");
    assert_eq!(env.function.as_str(), "delete");
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 1);
    assert!(matches!(&elems[0], Term::Atom(a) if a.as_str() == "oracle_lb"));
    assert_eq!(env.label, "code:delete");
}

// ---------------------------------------------------------------------------
// code:where_is_file/1, code:is_loaded/1, code:clear_cache/0
// ---------------------------------------------------------------------------

#[test]
fn where_is_file_encodes_filename_charlist() {
    let env = encode_where_is_file_call("kernel.app");
    assert_eq!(env.module.as_str(), "code");
    assert_eq!(env.function.as_str(), "where_is_file");
    assert_eq!(extract_list_elements(&env.args), &[charlist("kernel.app")]);
    assert_eq!(env.label, "code:where_is_file/1");
}

#[test]
fn is_loaded_encodes_module_atom() {
    let env = encode_is_loaded_call(&atom("kernel"));
    assert_eq!(env.module.as_str(), "code");
    assert_eq!(env.function.as_str(), "is_loaded");
    assert!(matches!(
        extract_list_elements(&env.args),
        [Term::Atom(module)] if module.as_str() == "kernel"
    ));
    assert_eq!(env.label, "code:is_loaded/1");
}

#[test]
fn clear_cache_encodes_no_arguments() {
    let env = encode_clear_cache_call();
    assert_eq!(env.module.as_str(), "code");
    assert_eq!(env.function.as_str(), "clear_cache");
    assert_eq!(env.args, Term::Nil);
    assert_eq!(env.label, "code:clear_cache/0");
}

// ---------------------------------------------------------------------------
// Bulk code-path mutations
// ---------------------------------------------------------------------------

#[test]
fn add_paths_encodes_path_list_in_input_order() {
    let dirs = vec!["/first".to_owned(), "/second".to_owned()];
    let env = encode_add_paths_call(&dirs);
    let args = extract_list_elements(&env.args);
    assert_eq!(args.len(), 1, "add_paths/1 takes 1 arg (the path list)");
    assert_eq!(
        extract_list_elements(&args[0]),
        &[charlist("/first"), charlist("/second")]
    );
    assert_eq!(env.module.as_str(), "code");
    assert_eq!(env.function.as_str(), "add_paths");
    assert_eq!(env.label, "code:add_paths/1");
}

#[test]
fn empty_bulk_path_list_encodes_nil() {
    for env in [
        encode_add_paths_call(&[]),
        encode_add_pathsa_call(&[]),
        encode_add_pathsz_call(&[]),
    ] {
        assert_eq!(extract_list_elements(&env.args), &[Term::Nil]);
    }
}

#[test]
fn bulk_path_cache_options_encode_exact_atoms_and_arities() {
    let dirs = vec!["/tmp".to_owned()];
    let cases = [
        (
            encode_add_paths_cache_call(&dirs, PathCache::Cache),
            "add_paths",
            "cache",
            "code:add_paths/2",
        ),
        (
            encode_add_pathsa_cache_call(&dirs, PathCache::NoCache),
            "add_pathsa",
            "nocache",
            "code:add_pathsa/2",
        ),
        (
            encode_add_pathsz_cache_call(&dirs, PathCache::Cache),
            "add_pathsz",
            "cache",
            "code:add_pathsz/2",
        ),
    ];
    for (env, function, cache, label) in cases {
        let args = extract_list_elements(&env.args);
        assert_eq!(args.len(), 2);
        assert_eq!(
            args[0],
            charlist_list(&dirs),
            "first argument carries the directory list"
        );
        assert!(matches!(&args[1], Term::Atom(atom) if atom.as_str() == cache));
        assert_eq!(env.module.as_str(), "code");
        assert_eq!(env.function.as_str(), function);
        assert_eq!(env.label, label);
    }
}

/// The bulk path builders wrap directory charlists in one inner list.
fn charlist_list(items: &[String]) -> Term {
    let elems: Vec<Term> = items.iter().map(|s| charlist(s)).collect();
    if elems.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements: elems,
            tail: Box::new(Term::Nil),
        }
    }
}

#[test]
fn bulk_path_variants_keep_distinct_function_names() {
    let dirs = vec!["/tmp".to_owned()];
    assert_eq!(
        encode_add_pathsa_call(&dirs).function.as_str(),
        "add_pathsa"
    );
    assert_eq!(
        encode_add_pathsz_call(&dirs).function.as_str(),
        "add_pathsz"
    );
}

#[test]
fn del_paths_encodes_mixed_names_and_directories() {
    let values = vec![
        PathNameOrDir::Name(atom("kernel")),
        PathNameOrDir::Dir("/tmp/custom".to_owned()),
    ];
    let env = encode_del_paths_call(&values);
    let args = extract_list_elements(&env.args);
    assert_eq!(args.len(), 1, "del_paths/1 takes 1 arg (the name/dir list)");
    let values = extract_list_elements(&args[0]);
    assert_eq!(values.len(), 2, "one entry per requested name or directory");
    assert!(matches!(&values[0], Term::Atom(name) if name.as_str() == "kernel"));
    assert_eq!(values[1], charlist("/tmp/custom"));
    assert_eq!(env.function.as_str(), "del_paths");
    assert_eq!(env.label, "code:del_paths/1");
}
