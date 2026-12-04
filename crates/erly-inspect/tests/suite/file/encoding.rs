use erly_etf::Term;
use erly_inspect::file::{
    FileDateTime, FileInfoOptions, FileTimeFormat, RpcEnvelope, WriteFileOption,
    encode_change_mode_call, encode_change_owner_call, encode_change_time_call,
    encode_del_dir_call, encode_delete_call, encode_list_dir_call, encode_make_dir_call,
    encode_make_link_call, encode_make_symlink_call, encode_read_file_call,
    encode_read_file_info_call, encode_read_file_info_with_options_call,
    encode_read_file_info_with_opts_call, encode_read_link_call, encode_read_link_info_call,
    encode_read_link_info_with_options_call, encode_rename_call, encode_write_file_call,
    encode_write_file_with_options_call,
};

fn extract_list_elements(t: &Term) -> &[Term] {
    match t {
        // A proper list is required: an improper tail would mean the
        // encoded argument is not the complete term the predicates claim
        // to check.
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => elements.as_slice(),
        Term::Nil => &[],
        other => panic!("expected proper list, got {other:?}"),
    }
}

fn charlist_to_str(t: &Term) -> String {
    match t {
        Term::Nil => String::new(),
        // A charlist must be properly terminated; an improper tail means
        // the encoded filename is not the complete term under test.
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => elements
            .iter()
            .map(|e| match e {
                Term::Integer(n) => char::from_u32(*n as u32).expect("valid codepoint"),
                Term::SmallInteger(n) => char::from_u32(u32::from(*n)).expect("valid codepoint"),
                other => panic!("expected integer in charlist, got {other:?}"),
            })
            .collect(),
        other => panic!("expected proper charlist, got {other:?}"),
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
            Term::Atom(erly_symbols::Atom::from_utf8(b"local").unwrap())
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
            Term::Atom(erly_symbols::Atom::from_utf8(b"universal").unwrap())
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

#[test]
fn write_file_encodes_path_and_binary() {
    let env = encode_write_file_call("/tmp/data", b"abc");
    assert_eq!(env.function.as_str(), "write_file");
    assert_eq!(env.label, "file:write_file/2");
    let args = extract_list_elements(&env.args);
    assert_eq!(charlist_to_str(&args[0]), "/tmp/data");
    assert_eq!(args[1], Term::Binary(b"abc".to_vec()));
}

#[test]
fn write_file_options_encode_every_supported_mode() {
    let env = encode_write_file_with_options_call(
        "/tmp/data",
        b"x",
        &[
            WriteFileOption::Append,
            WriteFileOption::Exclusive,
            WriteFileOption::Raw,
            WriteFileOption::Sync,
            WriteFileOption::DelayedWrite,
            WriteFileOption::DelayedWriteWith {
                size: u64::from(i32::MAX as u32) + 1,
                delay: 250,
            },
            WriteFileOption::Compressed,
            WriteFileOption::CompressedOne,
        ],
    );
    assert_eq!(env.label, "file:write_file/3");
    let args = extract_list_elements(&env.args);
    let options = extract_list_elements(&args[2]);
    assert_eq!(options.len(), 8);
    let atom_names: Vec<_> = options[..5]
        .iter()
        .map(|term| match term {
            Term::Atom(atom) => atom.as_str(),
            other => panic!("expected atom mode, got {other:?}"),
        })
        .collect();
    assert_eq!(
        atom_names,
        ["append", "exclusive", "raw", "sync", "delayed_write"]
    );
    match &options[5] {
        Term::Tuple(fields) => {
            assert_eq!(fields.len(), 3);
            assert!(matches!(&fields[1], Term::BigInt(_)));
            assert_eq!(fields[2], Term::Integer(250));
        }
        other => panic!("expected delayed_write tuple, got {other:?}"),
    }
    assert!(matches!(&options[6], Term::Atom(atom) if atom.as_str() == "compressed"));
    assert!(matches!(&options[7], Term::Atom(atom) if atom.as_str() == "compressed_one"));
}

#[test]
fn file_info_options_encode_time_and_raw() {
    for encode in [
        encode_read_file_info_with_options_call,
        encode_read_link_info_with_options_call,
    ] {
        let env = encode(
            "/tmp/link",
            FileInfoOptions {
                time_format: FileTimeFormat::Posix,
                raw: true,
            },
        );
        let args = extract_list_elements(&env.args);
        let options = extract_list_elements(&args[1]);
        assert_eq!(options.len(), 2);
        assert!(matches!(&options[0], Term::Tuple(fields)
            if matches!(&fields[1], Term::Atom(atom) if atom.as_str() == "posix")));
        assert!(matches!(&options[1], Term::Atom(atom) if atom.as_str() == "raw"));
    }
}

#[test]
fn unary_path_mutations_and_link_queries_have_exact_labels() {
    let calls = [
        (encode_delete_call("/x"), "delete", "file:delete/1"),
        (encode_make_dir_call("/x"), "make_dir", "file:make_dir/1"),
        (encode_del_dir_call("/x"), "del_dir", "file:del_dir/1"),
        (encode_read_link_call("/x"), "read_link", "file:read_link/1"),
        (
            encode_read_link_info_call("/x"),
            "read_link_info",
            "file:read_link_info/1",
        ),
    ];
    for (env, function, label) in calls {
        assert_eq!(env.function.as_str(), function);
        assert_eq!(env.label, label);
        assert_eq!(charlist_to_str(&extract_list_elements(&env.args)[0]), "/x");
    }
}

#[test]
fn two_path_operations_preserve_argument_order() {
    for env in [
        encode_rename_call("/from", "/to"),
        encode_make_link_call("/from", "/to"),
        encode_make_symlink_call("/from", "/to"),
    ] {
        let args = extract_list_elements(&env.args);
        assert_eq!(charlist_to_str(&args[0]), "/from");
        assert_eq!(charlist_to_str(&args[1]), "/to");
    }
}

#[test]
fn owner_mode_and_time_encode_typed_values() {
    let owner = encode_change_owner_call("/x", 1001);
    let owner_args = extract_list_elements(&owner.args);
    assert_eq!(owner_args[1], Term::Integer(1001));

    let mode = encode_change_mode_call("/x", 0o640);
    let mode_args = extract_list_elements(&mode.args);
    assert_eq!(mode_args[1], Term::Integer(0o640));

    let time = encode_change_time_call("/x", FileDateTime::new(2026, 7, 30, 12, 34, 56));
    let time_args = extract_list_elements(&time.args);
    assert_eq!(
        time_args[1],
        Term::Tuple(vec![
            Term::Tuple(vec![
                Term::Integer(2026),
                Term::Integer(7),
                Term::Integer(30),
            ]),
            Term::Tuple(vec![
                Term::Integer(12),
                Term::Integer(34),
                Term::Integer(56),
            ]),
        ])
    );
}
