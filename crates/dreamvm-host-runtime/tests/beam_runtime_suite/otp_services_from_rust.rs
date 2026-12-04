//! A Rust process uses OTP's own runtime services, which kernel starts as BEAM
//! processes: `code_server`, `file_server_2` and its file devices (through
//! `file` and `io`), and `erpc`. There is no Rust stand-in for any of them.

use std::sync::mpsc;
use std::time::Duration;

use dreamvm_host_runtime::{ProcessSpec, Vm, VmConfig, atom};
use dreamvm_nif::core_codec::OwnedTerm;
use erly_symbols::Atom;

const TIMEOUT: Duration = Duration::from_secs(10);

fn term<T: dreamvm_nif::core_codec::BeamEncode>(value: &T) -> OwnedTerm {
    OwnedTerm::encode(value).expect("term encodes")
}

#[test]
fn a_rust_process_uses_code_file_io_and_erpc() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let vm = Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .start_application("kernel"),
    )
    .expect("VM boots kernel");
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("note.txt").to_string_lossy().into_owned();
    // The object code must be the pinned stdlib's actual `lists.beam`.
    let lists_beam = otp
        .ebin_dirs()
        .expect("OTP ebin dirs")
        .into_iter()
        .map(|dir| dir.join("lists.beam"))
        .find(|path| path.is_file())
        .expect("pinned stdlib lists.beam");
    let expected_bytes = std::fs::read(&lists_beam).expect("read lists.beam");
    let (tx, rx) = mpsc::channel();
    vm.node()
        .spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
            let path = term(&path);

            // code_server answers code:get_object_code/1 with the module's bytes.
            let (module, beam, file): (Atom, OwnedTerm, OwnedTerm) = ctx
                .apply("code", "get_object_code", &[term(&atom("lists"))])
                .expect("code:get_object_code/1");
            let beam_bytes: dreamvm_nif::Bytes = beam.decode().expect("object code is a binary");
            let beam_matches = beam_bytes.as_ref() == expected_bytes.as_slice();
            let file_codes: Vec<u32> = file.decode().expect("object code file is a charlist");
            let file_name: String = file_codes
                .into_iter()
                .map(char::from_u32)
                .collect::<Option<_>>()
                .expect("the filename charlist is entirely valid");

            // io:format/3 writes through a file device that file:open/2 starts.
            let (opened, device): (Atom, OwnedTerm) = ctx
                .apply("file", "open", &[path.clone(), term(&vec![atom("write")])])
                .expect("file:open/2");
            let formatted: Atom = ctx
                .apply(
                    "io",
                    "format",
                    &[device.clone(), term(&"x=~p~n"), term(&vec![42_i64])],
                )
                .expect("io:format/3");
            let closed: Atom = ctx.apply("file", "close", &[device]).expect("file:close/1");
            let (read, contents): (Atom, String) = ctx
                .apply("file", "read_file", &[path])
                .expect("file:read_file/1");

            // erpc:call/4 runs the call in a process it spawns on this node.
            let node: Atom = ctx
                .apply("erlang", "node", &[] as &[OwnedTerm])
                .expect("erlang:node/0");
            let abs: i64 = ctx
                .apply(
                    "erpc",
                    "call",
                    &[
                        term(&node),
                        term(&atom("erlang")),
                        term(&atom("abs")),
                        term(&vec![-7_i64]),
                    ],
                )
                .expect("erpc:call/4");

            let _ = tx.send((
                module,
                beam_matches,
                file_name,
                opened,
                formatted,
                closed,
                read,
                contents,
                abs,
            ));
            Ok(())
        }))
        .expect("Rust process starts");
    let (module, beam_matches, file_name, opened, formatted, closed, read, contents, abs) =
        rx.recv_timeout(TIMEOUT).expect("Rust process reports");
    assert_eq!(module, atom("lists"));
    assert!(
        beam_matches,
        "code_server returns stdlib's actual lists.beam bytes"
    );
    assert_eq!(
        file_name,
        lists_beam.to_string_lossy(),
        "object code names the file it loaded"
    );
    assert_eq!(
        (opened, formatted, closed, read),
        (atom("ok"), atom("ok"), atom("ok"), atom("ok"))
    );
    assert_eq!(contents, "x=42\n");
    assert_eq!(abs, 7);
    let _ = vm.stop_blocking();
}
