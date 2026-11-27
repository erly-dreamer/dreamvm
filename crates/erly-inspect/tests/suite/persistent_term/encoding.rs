use dreamvm_test_support::otp_harness::mock::atom_term;
use erly_etf::Term;
use erly_inspect::persistent_term::{
    RpcEnvelope, encode_erase_call, encode_get_all_call, encode_get_call, encode_get_default_call,
    encode_info_call, encode_put_call, encode_put_new_call,
};

/// Expose the argument elements of a proper list. An improper tail must
/// fail the helper (and therefore the test) rather than present the head
/// elements as a well-formed argument list.
fn extract_list_elements(t: &Term) -> &[Term] {
    match t {
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => elements.as_slice(),
        Term::Nil => &[],
        _ => panic!("expected proper list, got {t:?}"),
    }
}

// ---------------------------------------------------------------------------
// get/0
// ---------------------------------------------------------------------------

#[test]
fn get_all_module_and_function() {
    let env = encode_get_all_call();
    assert_eq!(env.module.as_str(), "persistent_term");
    assert_eq!(env.function.as_str(), "get");
}

#[test]
fn get_all_args_is_empty() {
    let env = encode_get_all_call();
    assert_eq!(
        env.args,
        Term::Nil,
        "get/0 takes no args; args should be Nil"
    );
}

#[test]
fn get_all_label() {
    let env = encode_get_all_call();
    assert_eq!(env.label, "persistent_term:get/0");
}

// ---------------------------------------------------------------------------
// get/1
// ---------------------------------------------------------------------------

/// Extract the elements of the 1-element key frame `[Key]` (the outer
/// argument list element at `idx` must be that proper list).
fn frame_of(env: &RpcEnvelope, idx: usize) -> Vec<Term> {
    let elems = extract_list_elements(&env.args);
    extract_list_elements(&elems[idx]).to_vec()
}

#[test]
fn get_module_and_function() {
    let env = encode_get_call(atom_term("my_key"));
    assert_eq!(env.module.as_str(), "lists");
    assert_eq!(env.function.as_str(), "map");
}

#[test]
fn get_args_has_two_elements() {
    let env = encode_get_call(atom_term("my_key"));
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 2, "get/1 probe carries (fun, [key])");
}

#[test]
fn get_fun_is_external_persistent_term_get_1() {
    let env = encode_get_call(atom_term("my_key"));
    let elems = extract_list_elements(&env.args);
    let Term::Export(export) = &elems[0] else {
        panic!("first arg must be the EXPORT_EXT fun, got {:?}", elems[0]);
    };
    assert_eq!(export.module.as_str(), "persistent_term");
    assert_eq!(export.function.as_str(), "get");
    assert_eq!(export.arity, 1);
}

#[test]
fn get_passes_key_through_in_frame() {
    let key = atom_term("config_key");
    let env = encode_get_call(key.clone());
    assert_eq!(frame_of(&env, 1), vec![key]);
}

#[test]
fn get_with_tuple_key() {
    let key = Term::Tuple(vec![atom_term("my_app"), atom_term("config")]);
    let env = encode_get_call(key.clone());
    assert_eq!(frame_of(&env, 1), vec![key]);
}

#[test]
fn get_label() {
    let env = encode_get_call(atom_term("k"));
    assert_eq!(env.label, "lists:map(persistent_term:get/1)");
}

// ---------------------------------------------------------------------------
// get/2
// ---------------------------------------------------------------------------

#[test]
fn get_default_module_and_function() {
    let env = encode_get_default_call(atom_term("key"), atom_term("default"));
    assert_eq!(env.module.as_str(), "lists");
    assert_eq!(env.function.as_str(), "zipwith");
}

#[test]
fn get_default_args_has_three_elements() {
    let env = encode_get_default_call(atom_term("key"), atom_term("default"));
    let elems = extract_list_elements(&env.args);
    assert_eq!(
        elems.len(),
        3,
        "get/2 probe carries (fun, [key], [default])"
    );
}

#[test]
fn get_default_fun_is_external_persistent_term_get_2() {
    let env = encode_get_default_call(atom_term("key"), atom_term("default"));
    let elems = extract_list_elements(&env.args);
    let Term::Export(export) = &elems[0] else {
        panic!("first arg must be the EXPORT_EXT fun, got {:?}", elems[0]);
    };
    assert_eq!(export.module.as_str(), "persistent_term");
    assert_eq!(export.function.as_str(), "get");
    assert_eq!(export.arity, 2);
}

#[test]
fn get_default_passes_key_and_default_through_in_frames() {
    let key = atom_term("my_key");
    let default = Term::SmallInteger(42);
    let env = encode_get_default_call(key.clone(), default.clone());
    assert_eq!(frame_of(&env, 1), vec![key]);
    assert_eq!(frame_of(&env, 2), vec![default]);
}

#[test]
fn get_default_label() {
    let env = encode_get_default_call(atom_term("k"), atom_term("d"));
    assert_eq!(env.label, "lists:zipwith(persistent_term:get/2)");
}

// ---------------------------------------------------------------------------
// info/0
// ---------------------------------------------------------------------------

#[test]
fn info_module_and_function() {
    let env = encode_info_call();
    assert_eq!(env.module.as_str(), "persistent_term");
    assert_eq!(env.function.as_str(), "info");
}

#[test]
fn info_args_is_empty() {
    let env = encode_info_call();
    assert_eq!(
        env.args,
        Term::Nil,
        "info/0 takes no args; args should be Nil"
    );
}

#[test]
fn info_label() {
    let env = encode_info_call();
    assert_eq!(env.label, "persistent_term:info");
}

// ---------------------------------------------------------------------------
// put/2
// ---------------------------------------------------------------------------

#[test]
fn put_module_and_function() {
    let env = encode_put_call(atom_term("key"), Term::SmallInteger(1));
    assert_eq!(env.module.as_str(), "persistent_term");
    assert_eq!(env.function.as_str(), "put");
}

#[test]
fn put_args_has_two_elements() {
    let env = encode_put_call(atom_term("key"), atom_term("value"));
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 2, "put/2 takes 2 args (key, value)");
}

#[test]
fn put_passes_key_and_value_through() {
    let key = Term::Tuple(vec![atom_term("my_app"), atom_term("cfg")]);
    let value = Term::SmallInteger(7);
    let env = encode_put_call(key.clone(), value.clone());
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems[0], key);
    assert_eq!(elems[1], value);
}

#[test]
fn put_label() {
    let env = encode_put_call(atom_term("k"), atom_term("v"));
    assert_eq!(env.label, "persistent_term:put/2");
}

// ---------------------------------------------------------------------------
// put_new/2
// ---------------------------------------------------------------------------

#[test]
fn put_new_module_function_args_and_label() {
    let key = Term::Tuple(vec![atom_term("my_app"), atom_term("cfg")]);
    let value = Term::List {
        elements: vec![Term::SmallInteger(1), Term::SmallInteger(2)],
        tail: Box::new(Term::Nil),
    };
    let env = encode_put_new_call(key.clone(), value.clone());
    let elems = extract_list_elements(&env.args);

    assert_eq!(env.module.as_str(), "persistent_term");
    assert_eq!(env.function.as_str(), "put_new");
    assert_eq!(env.label, "persistent_term:put_new/2");
    assert_eq!(elems, [key, value]);
}

// ---------------------------------------------------------------------------
// erase/1
// ---------------------------------------------------------------------------

#[test]
fn erase_module_and_function() {
    let env = encode_erase_call(atom_term("key"));
    assert_eq!(env.module.as_str(), "persistent_term");
    assert_eq!(env.function.as_str(), "erase");
}

#[test]
fn erase_args_has_one_element() {
    let env = encode_erase_call(atom_term("key"));
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 1, "erase/1 takes 1 arg (key)");
}

#[test]
fn erase_passes_key_through() {
    let key = atom_term("config_key");
    let env = encode_erase_call(key.clone());
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems[0], key);
}

#[test]
fn erase_label() {
    let env = encode_erase_call(atom_term("k"));
    assert_eq!(env.label, "persistent_term:erase/1");
}

// ---------------------------------------------------------------------------
// All encoders produce distinct labels
// ---------------------------------------------------------------------------

#[test]
fn encoders_produce_distinct_labels() {
    let labels = [
        encode_get_all_call().label,
        encode_get_call(atom_term("k")).label,
        encode_get_default_call(atom_term("k"), atom_term("d")).label,
        encode_info_call().label,
        encode_put_call(atom_term("k"), atom_term("v")).label,
        encode_put_new_call(atom_term("k"), atom_term("v")).label,
        encode_erase_call(atom_term("k")).label,
    ];
    for i in 0..labels.len() {
        for j in (i + 1)..labels.len() {
            assert_ne!(labels[i], labels[j], "labels[{i}] == labels[{j}]");
        }
    }
}

// ---------------------------------------------------------------------------
// RpcEnvelope is Clone
// ---------------------------------------------------------------------------

#[test]
fn rpc_envelope_is_clone() {
    let env: RpcEnvelope = encode_get_all_call();
    let _clone = env.clone();
}

#[test]
fn get_envelope_is_clone() {
    let env: RpcEnvelope = encode_get_call(atom_term("k"));
    let _clone = env.clone();
}

#[test]
fn info_envelope_is_clone() {
    let env: RpcEnvelope = encode_info_call();
    let _clone = env.clone();
}
