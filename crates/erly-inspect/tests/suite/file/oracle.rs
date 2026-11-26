use std::collections::BTreeSet;

use erly_etf::{Term, decode_with_prefix};
use erly_inspect::file::{
    FileError, FileTime, FileType, PosixError, parse_file_info_reply, parse_list_dir_reply,
    parse_mutation_reply, parse_read_file_reply, parse_read_link_reply,
};

const ORACLE: &str = include_str!("../../fixtures/file_oracle.toml");

const EXPECTED_SCENARIOS: [&str; 24] = [
    "read_file_present",
    "read_file_absent",
    "list_dir_present",
    "list_dir_absent",
    "file_info_local",
    "file_info_posix",
    "file_info_raw",
    "file_info_absent",
    "write_file_ok",
    "write_file_append",
    "write_file_exclusive",
    "make_dir_ok",
    "make_dir_exists",
    "rename_ok",
    "make_link_ok",
    "make_symlink_ok",
    "read_link_ok",
    "read_link_not_link",
    "read_link_info",
    "change_mode_ok",
    "change_time_ok",
    "delete_ok",
    "delete_absent",
    "del_dir_nonempty",
];

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Oracle {
    entry: Vec<Entry>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    description: String,
    scenario: String,
    reply_hex: String,
}

fn decode_hex(value: &str) -> Vec<u8> {
    assert!(value.len().is_multiple_of(2));
    (0..value.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&value[index..index + 2], 16).unwrap())
        .collect()
}

fn reply(entry: &Entry) -> Term {
    decode_with_prefix(&decode_hex(&entry.reply_hex))
        .unwrap_or_else(|error| panic!("{}: invalid ETF: {error}", entry.description))
}

fn assert_posix(result: Result<(), FileError>, expected: PosixError, description: &str) {
    assert!(
        matches!(
            &result,
            Err(FileError::Posix { reason, .. }) if *reason == expected
        ),
        "{description}: unexpected result {result:?}"
    );
}

#[test]
fn file_decoders_match_otp() {
    let oracle: Oracle = toml::from_str(ORACLE).expect("file oracle parses");
    let mut seen = BTreeSet::new();
    for entry in &oracle.entry {
        assert!(
            seen.insert(entry.scenario.as_str()),
            "duplicate file oracle scenario {:?}",
            entry.scenario
        );
    }
    let expected: BTreeSet<&str> = EXPECTED_SCENARIOS.into_iter().collect();
    assert_eq!(seen, expected, "file oracle scenario roster mismatch");
    for entry in &oracle.entry {
        let term = reply(entry);
        match entry.scenario.as_str() {
            "read_file_present" => {
                assert_eq!(
                    parse_read_file_reply(term.clone(), None).unwrap(),
                    b"oracle bytes"
                );
                assert!(matches!(
                    parse_read_file_reply(term, Some(5)),
                    Err(FileError::FileTooLarge {
                        size: 12,
                        cap: 5,
                        ..
                    })
                ));
            }
            "read_file_absent" => assert!(matches!(
                parse_read_file_reply(term, None),
                Err(FileError::Posix {
                    reason: PosixError::Enoent,
                    ..
                })
            )),
            "list_dir_present" => {
                let names = parse_list_dir_reply(term).unwrap();
                assert_eq!(names.len(), 2);
                assert!(names.iter().any(|name| name == "source.bin"));
                assert!(names.iter().any(|name| name == "rename-source.bin"));
            }
            "list_dir_absent" => assert!(matches!(
                parse_list_dir_reply(term),
                Err(FileError::Posix {
                    reason: PosixError::Enoent,
                    ..
                })
            )),
            "file_info_local" => {
                let info = parse_file_info_reply(term, "file:read_file_info/1").expect("file info");
                assert_eq!(info.size, Some(12));
                assert_eq!(info.file_type, Some(FileType::Regular));
                assert_eq!(
                    info.mtime,
                    Some(FileTime::Calendar {
                        year: 2020,
                        month: 1,
                        day: 2,
                        hour: 3,
                        minute: 4,
                        second: 5,
                    })
                );
            }
            "file_info_posix" | "file_info_raw" => {
                // Note: the committed OTP probe normalized all three time fields
                // to the same timestamp (`1_577_934_245`). Distinct atime/mtime/ctime
                // slot projection is verified directly in `file/decoding.rs`.
                let info = parse_file_info_reply(term, "file:read_file_info/2").expect("file info");
                assert_eq!(info.file_type, Some(FileType::Regular));
                assert_eq!(
                    info.atime,
                    Some(FileTime::Posix {
                        seconds: 1_577_934_245
                    })
                );
                assert_eq!(
                    info.mtime,
                    Some(FileTime::Posix {
                        seconds: 1_577_934_245
                    })
                );
                assert_eq!(
                    info.ctime,
                    Some(FileTime::Posix {
                        seconds: 1_577_934_245
                    })
                );
                assert_eq!(info.major_device, Some(1));
                assert_eq!(info.minor_device, Some(2));
                assert_eq!(info.inode, Some(3));
                assert_eq!(info.uid, Some(4));
                assert_eq!(info.gid, Some(5));
            }
            "file_info_absent" => assert!(matches!(
                parse_file_info_reply(term, "file:read_file_info/1"),
                Err(FileError::Posix {
                    reason: PosixError::Enoent,
                    ..
                })
            )),
            "write_file_ok" => {
                parse_mutation_reply(term, "file:write_file/2").unwrap();
            }
            "write_file_append" => {
                parse_mutation_reply(term, "file:write_file/3").unwrap();
            }
            "write_file_exclusive" => assert_posix(
                parse_mutation_reply(term, "file:write_file/3"),
                PosixError::Eexist,
                &entry.description,
            ),
            "make_dir_ok" => parse_mutation_reply(term, "file:make_dir/1").unwrap(),
            "make_dir_exists" => assert_posix(
                parse_mutation_reply(term, "file:make_dir/1"),
                PosixError::Eexist,
                &entry.description,
            ),
            "rename_ok" => parse_mutation_reply(term, "file:rename/2").unwrap(),
            "make_link_ok" => parse_mutation_reply(term, "file:make_link/2").unwrap(),
            "make_symlink_ok" => parse_mutation_reply(term, "file:make_symlink/2").unwrap(),
            "read_link_ok" => {
                assert_eq!(parse_read_link_reply(term).unwrap(), "source.bin");
            }
            "read_link_not_link" => assert!(matches!(
                parse_read_link_reply(term),
                Err(FileError::Posix {
                    reason: PosixError::Einval,
                    ..
                })
            )),
            "read_link_info" => {
                let info = parse_file_info_reply(term, "file:read_link_info/2").expect("link info");
                assert_eq!(info.file_type, Some(FileType::Symlink));
                assert_eq!(
                    info.mtime,
                    Some(FileTime::Posix {
                        seconds: 1_577_934_245
                    })
                );
            }
            "change_mode_ok" => parse_mutation_reply(term, "file:change_mode/2").unwrap(),
            "change_time_ok" => parse_mutation_reply(term, "file:change_time/2").unwrap(),
            "delete_ok" => parse_mutation_reply(term, "file:delete/1").unwrap(),
            "delete_absent" => assert_posix(
                parse_mutation_reply(term, "file:delete/1"),
                PosixError::Enoent,
                &entry.description,
            ),
            "del_dir_nonempty" => assert_posix(
                parse_mutation_reply(term, "file:del_dir/1"),
                PosixError::Eexist,
                &entry.description,
            ),
            other => panic!("unknown file oracle scenario {other:?}"),
        }
    }
}
