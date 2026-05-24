//! Unit tests for `file` BIF RPC envelope encoding.
//!
//! Verifies that each encoder produces the correct `(module, function, args)`
//! `RpcEnvelope`. Per ADR 0017's test-allocation discipline, these tests are
//! pure-function sans-io; no `Adapter`, no live client.

use rizer_etf::Term;
use rizer_file::{
    FileTimeFormat, RpcEnvelope, encode_list_dir_call, encode_read_file_call,
    encode_read_file_info_call, encode_read_file_info_with_opts_call,
};

fn extract_list_elements(t: &Term) -> &[Term] {
    match t {
        Term::List { elements, .. } => elements.as_slice(),
        Term::Nil => &[],
        _ => panic!("expected list, got {t:?}"),
    }
}

fn charlist_to_str(t: &Term) -> String {
    match t {
        Term::Nil => String::new(),
        Term::List { elements, .. } => elements
            .iter()
            .map(|e| match e {
                Term::Integer(n) => char::from_u32(*n as u32).expect("valid codepoint"),
                Term::SmallInteger(n) => char::from_u32(u32::from(*n)).expect("valid codepoint"),
                other => panic!("expected integer in charlist, got {other:?}"),
            })
            .collect(),
        other => panic!("expected charlist, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// file:read_file/1
// ---------------------------------------------------------------------------

#[test]
fn read_file_module_and_function() {
    let env: RpcEnvelope = encode_read_file_call("/etc/hostname");
    assert_eq!(env.module.as_str(), "file");
    assert_eq!(env.function.as_str(), "read_file");
}

#[test]
fn read_file_label() {
    let env = encode_read_file_call("/etc/hostname");
    assert_eq!(env.label, "file:read_file/1");
}

#[test]
fn read_file_args_is_single_element_list() {
    let env = encode_read_file_call("/etc/hostname");
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems.len(), 1, "read_file/1 takes exactly one argument");
}

#[test]
fn read_file_path_encoded_as_charlist() {
    let path = "/etc/hostname";
    let env = encode_read_file_call(path);
    let elems = extract_list_elements(&env.args);
    let decoded = charlist_to_str(&elems[0]);
    assert_eq!(
        decoded, path,
        "path must round-trip through charlist encoding"
    );
}

#[test]
fn read_file_unicode_path_encodes_as_charlist() {
    let path = "/tmp/caf\u{00E9}";
    let env = encode_read_file_call(path);
    let elems = extract_list_elements(&env.args);
    let decoded = charlist_to_str(&elems[0]);
    assert_eq!(decoded, path);
}

#[test]
fn read_file_empty_path_encodes_as_nil() {
    let env = encode_read_file_call("");
    let elems = extract_list_elements(&env.args);
    assert_eq!(elems[0], Term::Nil, "empty string encodes as Nil charlist");
}

// ---------------------------------------------------------------------------
// file:list_dir/1
// ---------------------------------------------------------------------------

#[test]
fn list_dir_module_and_function() {
    let env = encode_list_dir_call("/tmp");
    assert_eq!(env.module.as_str(), "file");
    assert_eq!(env.function.as_str(), "list_dir");
}

#[test]
fn list_dir_label() {
    let env = encode_list_dir_call("/tmp");
    assert_eq!(env.label, "file:list_dir/1");
}

#[test]
fn list_dir_path_encoded_as_charlist() {
    let path = "/var/log";
    let env = encode_list_dir_call(path);
    let elems = extract_list_elements(&env.args);
    let decoded = charlist_to_str(&elems[0]);
    assert_eq!(decoded, path);
}

// ---------------------------------------------------------------------------
// file:read_file_info/1
// ---------------------------------------------------------------------------

#[test]
fn read_file_info_module_and_function() {
    let env = encode_read_file_info_call("/etc/hostname");
    assert_eq!(env.module.as_str(), "file");
    assert_eq!(env.function.as_str(), "read_file_info");
}

#[test]
fn read_file_info_label() {
    let env = encode_read_file_info_call("/etc/hostname");
    assert_eq!(env.label, "file:read_file_info/1");
}

#[test]
fn read_file_info_path_encoded_as_charlist() {
    let path = "/etc/hosts";
    let env = encode_read_file_info_call(path);
    let elems = extract_list_elements(&env.args);
    let decoded = charlist_to_str(&elems[0]);
    assert_eq!(decoded, path);
}

// ---------------------------------------------------------------------------
// file:read_file_info/2 (with opts)
// ---------------------------------------------------------------------------

/// `encode_read_file_info_with_opts_call` targets `file:read_file_info/2`.
#[test]
fn read_file_info_with_opts_label_is_arity_two() {
    let env = encode_read_file_info_with_opts_call("/etc/hostname", FileTimeFormat::Posix);
    assert_eq!(env.label, "file:read_file_info/2");
}

/// The opts encoder puts two elements in the args list:
/// `[Path, [{time, posix}]]`.
#[test]
fn read_file_info_with_opts_args_are_path_and_opts_list() {
    let path = "/etc/hostname";
    let env = encode_read_file_info_with_opts_call(path, FileTimeFormat::Posix);
    let args = extract_list_elements(&env.args);
    assert_eq!(
        args.len(),
        2,
        "args must have exactly two elements (path, opts)"
    );
    // arg[0]: path as charlist
    let decoded_path = charlist_to_str(&args[0]);
    assert_eq!(decoded_path, path);
    // arg[1]: options list containing one element [{time, posix}]
    let opts = extract_list_elements(&args[1]);
    assert_eq!(opts.len(), 1, "opts list must have one element");
    // The option is a {time, posix} 2-tuple.
    match &opts[0] {
        Term::Tuple(fields) if fields.len() == 2 => match (&fields[0], &fields[1]) {
            (Term::Atom(k), Term::Atom(v)) => {
                assert_eq!(k.as_str(), "time");
                assert_eq!(v.as_str(), "posix");
            }
            other => panic!("expected {{time, posix}}, got {other:?}"),
        },
        other => panic!("expected 2-tuple option, got {other:?}"),
    }
}

/// `{time, local}` encodes correctly.
#[test]
fn read_file_info_with_opts_local_format() {
    let env = encode_read_file_info_with_opts_call("/tmp/x", FileTimeFormat::Local);
    let args = extract_list_elements(&env.args);
    let opts = extract_list_elements(&args[1]);
    if let Term::Tuple(fields) = &opts[0] {
        assert_eq!(
            fields[1],
            Term::Atom(rizer_symbols::Atom::from_utf8(b"local").unwrap())
        );
    } else {
        panic!("expected tuple option");
    }
}

/// `{time, universal}` encodes correctly.
#[test]
fn read_file_info_with_opts_universal_format() {
    let env = encode_read_file_info_with_opts_call("/tmp/x", FileTimeFormat::Universal);
    let args = extract_list_elements(&env.args);
    let opts = extract_list_elements(&args[1]);
    if let Term::Tuple(fields) = &opts[0] {
        assert_eq!(
            fields[1],
            Term::Atom(rizer_symbols::Atom::from_utf8(b"universal").unwrap())
        );
    } else {
        panic!("expected tuple option");
    }
}

// ---------------------------------------------------------------------------
// Shared invariants
// ---------------------------------------------------------------------------

/// The three encoders all target module `file`.
#[test]
fn all_encoders_target_file_module() {
    let paths = ["/a", "/b", "/c"];
    let envs = [
        encode_read_file_call(paths[0]),
        encode_list_dir_call(paths[1]),
        encode_read_file_info_call(paths[2]),
    ];
    for env in &envs {
        assert_eq!(env.module.as_str(), "file", "all encoders target 'file'");
    }
}

/// `RpcEnvelope` is `Clone`.
#[test]
fn rpc_envelope_is_clone() {
    let env: RpcEnvelope = encode_read_file_call("/tmp");
    let _clone = env.clone();
}
