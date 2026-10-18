//! Fixed-work real-BEAM consumer for prepared ordinary-send trace retries.

#[cfg(all(target_os = "linux", not(loom)))]
fn main() {
    use std::fs::{self, File};
    use std::io::{BufReader, Read};
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    use dreamvm_test_harness::{Harness, Term};
    use erly_symbols::Atom;

    const _: () = assert!(cfg!(feature = "prepared-send-trace-cursor-bench"));
    const _: () = assert!(!cfg!(feature = "test-observability"));

    const FILL_BYTE: u8 = 0x5a;
    const MAX_SENDS: usize = 8192;
    const MAX_PAYLOAD_BYTES: usize = 65_536;
    const MAX_TOTAL_PAYLOAD_BYTES: usize = 64 * 1024 * 1024;
    const FRAME_OVERHEAD_BYTES: usize = 1024;
    const DIGEST_MODULUS: u64 = 2_147_483_647;

    struct TracePath(PathBuf);

    impl TracePath {
        fn new() -> Self {
            let temp = std::env::var_os("TMPDIR")
                .map(PathBuf::from)
                .expect("TMPDIR must point to the guarded on-disk target scratch");
            let temp = fs::canonicalize(temp).expect("canonicalize guarded TMPDIR");
            assert!(temp.is_absolute());
            assert!(!temp.starts_with("/tmp"), "trace file must stay off tmpfs");
            assert!(
                !temp.starts_with("/dev/shm"),
                "trace file must stay off shared memory"
            );
            assert_eq!(temp.file_name().and_then(|part| part.to_str()), Some("tmp"));
            assert!(
                temp.parent()
                    .and_then(Path::file_name)
                    .and_then(|part| part.to_str())
                    .is_some_and(|name| name.starts_with("dream-"))
            );
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("system clock after UNIX epoch")
                .as_nanos();
            let path = temp.join(format!(
                "prepared-send-trace-{}-{nonce}.trace",
                std::process::id()
            ));
            assert!(!path.exists(), "fresh trace path already exists: {path:?}");
            Self(path)
        }

        fn as_ascii_list(&self) -> Vec<Term> {
            let path = self.0.to_str().expect("trace path is valid UTF-8");
            assert!(path.is_ascii(), "Port driver path must be ASCII");
            path.bytes().map(Term::SmallInteger).collect()
        }

        fn remove(&self) {
            fs::remove_file(&self.0)
                .unwrap_or_else(|error| panic!("remove trace file {:?}: {error}", self.0));
            assert!(
                !self.0.exists(),
                "trace file remains after removal: {:?}",
                self.0
            );
        }
    }

    impl Drop for TracePath {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    fn env_value(name: &str) -> String {
        std::env::var(name).unwrap_or_else(|error| panic!("read {name}: {error}"))
    }

    fn read_usize(name: &str) -> usize {
        env_value(name)
            .parse()
            .unwrap_or_else(|error| panic!("parse {name}: {error}"))
    }

    fn integer(term: &Term, name: &str) -> i64 {
        match term {
            Term::SmallInteger(value) => i64::from(*value),
            Term::Integer(value) => i64::from(*value),
            other => panic!("{name} must be an integer, got {other:?}"),
        }
    }

    fn digest_step(digest: u64, sequence: u64) -> u64 {
        (digest + (sequence + 1) * 104_729) % DIGEST_MODULUS
    }

    fn expected_digest(sends: usize) -> i64 {
        (0..sends).fold(0, |digest, sequence| digest_step(digest, sequence as u64)) as i64
    }

    fn validate_frame(
        event: &Term,
        expected_sequence: usize,
        payload_bytes: usize,
        sender: &Term,
        sink: &Term,
    ) {
        let Term::Tuple(fields) = event else {
            panic!("trace frame must be a tuple, got {event:?}");
        };
        assert_eq!(fields.len(), 5, "trace event tuple shape");
        assert_eq!(fields[0], Term::Atom(Atom::known("trace")));
        assert_eq!(&fields[1], sender, "trace sender PID");
        assert_eq!(fields[2], Term::Atom(Atom::known("send")));
        let Term::Tuple(message) = &fields[3] else {
            panic!("trace message shape must be a tuple, got {:?}", fields[3]);
        };
        assert_eq!(message.len(), 2, "trace message tuple shape");
        assert_eq!(
            message[0],
            Term::Atom(Atom::known("prepared_send_cursor_payload"))
        );
        assert_eq!(&fields[4], sink, "trace destination PID");
        let Term::Binary(payload) = &message[1] else {
            panic!("trace payload must be a binary, got {:?}", message[1]);
        };
        assert_eq!(payload.len(), payload_bytes, "complete payload byte count");
        let sequence_bytes: [u8; 8] = payload[..8]
            .try_into()
            .expect("payload includes its eight-byte sequence header");
        assert_eq!(
            u64::from_be_bytes(sequence_bytes),
            expected_sequence as u64,
            "trace payload sequence"
        );
        assert!(
            payload[8..].iter().all(|byte| *byte == FILL_BYTE),
            "trace payload fill bytes"
        );
    }

    fn read_trace_file(
        path: &Path,
        sends: usize,
        payload_bytes: usize,
        sender: &Term,
        sink: &Term,
    ) -> (usize, i64) {
        let frame_limit = payload_bytes
            .checked_add(FRAME_OVERHEAD_BYTES)
            .expect("frame bound");
        let file_limit = sends
            .checked_mul(frame_limit.checked_add(5).expect("frame header bound"))
            .expect("trace file bound");
        let file_bytes = fs::metadata(path)
            .unwrap_or_else(|error| panic!("stat trace file {path:?}: {error}"))
            .len();
        assert!(
            file_bytes <= file_limit as u64,
            "trace file exceeds declared bound: {file_bytes} > {file_limit}"
        );

        let file = File::open(path).unwrap_or_else(|error| panic!("open {path:?}: {error}"));
        let mut reader = BufReader::new(file);
        let mut frame = Vec::with_capacity(frame_limit);
        let mut digest = 0;
        for sequence in 0..sends {
            let mut header = [0; 5];
            reader
                .read_exact(&mut header)
                .unwrap_or_else(|error| panic!("read trace frame {sequence} header: {error}"));
            assert_eq!(header[0], 0, "trace file event frame tag");
            let frame_bytes = u32::from_be_bytes(header[1..].try_into().unwrap()) as usize;
            assert!(
                (payload_bytes..=frame_limit).contains(&frame_bytes),
                "frame {sequence} length {frame_bytes} outside declared bounds"
            );
            frame.clear();
            frame.resize(frame_bytes, 0);
            reader
                .read_exact(&mut frame)
                .unwrap_or_else(|error| panic!("read trace frame {sequence} body: {error}"));
            let event = erly_etf::decode_with_prefix(&frame)
                .unwrap_or_else(|error| panic!("decode trace frame {sequence}: {error}"));
            validate_frame(&event, sequence, payload_bytes, sender, sink);
            digest = digest_step(digest, sequence as u64);
        }
        let mut trailing = [0; 1];
        let trailing_bytes = reader
            .read(&mut trailing)
            .unwrap_or_else(|error| panic!("check trace file EOF: {error}"));
        assert_eq!(
            trailing_bytes, 0,
            "trace file has bytes after the Nth frame"
        );
        (sends, digest as i64)
    }

    let mode = env_value("DREAM_TRACE_CURSOR_MODE");
    assert!(matches!(
        mode.as_str(),
        "untraced" | "process" | "receive" | "port" | "mixed"
    ));
    let sends = read_usize("DREAM_TRACE_CURSOR_SENDS");
    let payload_bytes = read_usize("DREAM_TRACE_CURSOR_PAYLOAD_BYTES");
    assert!((1..=MAX_SENDS).contains(&sends));
    assert!((8..=MAX_PAYLOAD_BYTES).contains(&payload_bytes));
    assert!(
        sends
            .checked_mul(payload_bytes)
            .is_some_and(|total| total <= MAX_TOTAL_PAYLOAD_BYTES),
        "declared payload population exceeds the fixed-work cap"
    );
    let process_trace = matches!(mode.as_str(), "process" | "mixed");
    let receive_trace = mode == "receive";
    let port_trace = matches!(mode.as_str(), "port" | "mixed");
    let trace_path = port_trace.then(TracePath::new);
    let path_term = trace_path
        .as_ref()
        .map(TracePath::as_ascii_list)
        .unwrap_or_default();
    let mode_term = Term::Atom(Atom::known(&mode));
    let integer_term = |value: usize| {
        if let Ok(value) = u8::try_from(value) {
            Term::SmallInteger(value)
        } else {
            Term::Integer(i32::try_from(value).expect("bounded workload integer"))
        }
    };
    let args = [
        mode_term,
        integer_term(sends),
        integer_term(payload_bytes),
        Term::List {
            elements: path_term,
            tail: Box::new(Term::Nil),
        },
    ];

    let mut harness = Harness::new();
    harness
        .load_fixture("trace_session_smoke")
        .expect("load committed trace-session workload");
    let result = std::hint::black_box(&harness)
        .call(
            "trace_session_smoke",
            "prepared_send_cursor_workload",
            &args,
        )
        .expect_ok();
    let result = dreamvm_etf::owned_to_etf(result).expect("project workload summary");
    let Term::Tuple(summary) = &result else {
        panic!("workload summary must be a tuple, got {result:?}");
    };
    assert_eq!(summary.len(), 6, "workload summary shape");
    assert_eq!(integer(&summary[0], "send count"), sends as i64);
    let expected = expected_digest(sends);
    let ack_digest = integer(&summary[1], "ack digest");
    assert_eq!(ack_digest, expected, "receiver acknowledgment digest");
    let trace_count = integer(&summary[2], "selected trace count") as usize;
    let trace_digest = integer(&summary[3], "selected trace digest");
    assert_eq!(
        trace_count,
        if process_trace || receive_trace {
            sends
        } else {
            0
        }
    );
    assert_eq!(
        trace_digest,
        if process_trace || receive_trace {
            expected
        } else {
            0
        }
    );
    let process_count = if process_trace { trace_count } else { 0 };
    let process_digest = if process_trace { trace_digest } else { 0 };
    let receive_count = if receive_trace { trace_count } else { 0 };
    let receive_digest = if receive_trace { trace_digest } else { 0 };
    let sender = &summary[4];
    let sink = &summary[5];
    assert!(matches!(sender, Term::Pid(_)));
    assert!(matches!(sink, Term::Pid(_)));

    let (port_count, port_digest) = match trace_path.as_ref() {
        Some(path) => read_trace_file(&path.0, sends, payload_bytes, sender, sink),
        None => (0, 0),
    };
    assert_eq!(port_count, if port_trace { sends } else { 0 });
    assert_eq!(port_digest, if port_trace { expected } else { 0 });
    if let Some(path) = &trace_path {
        path.remove();
    }
    let work_digest =
        ack_digest as u64 + process_digest as u64 + receive_digest as u64 + port_digest as u64;

    if receive_trace {
        println!(
            "mode={mode} sends={sends} payload_bytes={payload_bytes} receive_events={receive_count} port_frames={port_count} ack_digest={ack_digest} receive_digest={receive_digest} port_digest={port_digest}"
        );
    } else {
        println!(
            "mode={mode} sends={sends} payload_bytes={payload_bytes} process_events={process_count} port_frames={port_count} ack_digest={ack_digest} process_digest={process_digest} port_digest={port_digest}"
        );
    }
    println!("work_digest={work_digest}");
}

#[cfg(not(all(target_os = "linux", not(loom))))]
fn main() {
    panic!("prepared-send trace workload requires Linux without loom");
}
