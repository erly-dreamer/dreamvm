//! Repeated TTB pid-info resolution over realistic multi-node metadata.

use criterion::{Criterion, criterion_group, criterion_main};
use erly_etf::Term;
use erly_symbols::{Atom, Pid};

fn frame(term: &Term) -> Vec<u8> {
    let encoded = erly_etf::encode_with_prefix(term);
    assert!(
        encoded.len() <= u8::MAX as usize,
        "synthetic metadata term fits the short TTB frame"
    );
    let mut frame = Vec::with_capacity(encoded.len() + 1);
    frame.push(encoded.len() as u8);
    frame.extend_from_slice(&encoded);
    frame
}

fn pid(number: u32) -> Pid {
    Pid::new(Atom::known("nonode@nohost"), number, 0, 1)
}

fn synthetic_session(
    node_count: usize,
    pids_per_node: usize,
) -> (tempfile::TempDir, erly_trace::ttb::TtbSession, Vec<Pid>) {
    let directory = tempfile::tempdir().expect("create benchmark session directory");
    let mut pids = Vec::with_capacity(node_count * pids_per_node);

    for node_index in 0..node_count {
        let node_name: Atom = format!("node_{node_index}@host")
            .parse()
            .expect("synthetic node atom is valid");
        let stem = format!("node_{node_index}@host-log");
        let mut metadata = frame(&Term::Tuple(vec![
            Term::Atom(Atom::known("node")),
            Term::Atom(node_name),
        ]));
        for entry_index in 0..pids_per_node {
            let number = u32::try_from(node_index * pids_per_node + entry_index)
                .expect("benchmark pid number fits u32");
            let entry_pid = pid(number);
            pids.push(entry_pid.clone());
            metadata.extend_from_slice(&frame(&Term::Tuple(vec![
                Term::Atom(Atom::known("pid")),
                Term::Tuple(vec![
                    Term::Pid(entry_pid),
                    Term::Atom(
                        format!("worker_{number}")
                            .parse()
                            .expect("synthetic registered-name atom is valid"),
                    ),
                ]),
            ])));
        }
        std::fs::write(directory.path().join(format!("{stem}.ti")), metadata)
            .expect("write benchmark metadata");
        std::fs::write(directory.path().join(stem), []).expect("write benchmark trace");
    }

    let session = erly_trace::ttb::open(directory.path()).expect("open benchmark session");
    (directory, session, pids)
}

fn bench_pid_resolution(c: &mut Criterion) {
    let (_directory, session, pids) = synthetic_session(4, 512);
    let mut group = c.benchmark_group("ttb_pid_resolution_2048");
    group.sample_size(20);

    group.bench_function("indexed", |b| {
        b.iter(|| {
            for pid in &pids {
                std::hint::black_box(
                    session
                        .resolve_pid(std::hint::black_box(pid))
                        .expect("benchmark pid is present"),
                );
            }
        });
    });

    group.bench_function("linear_reference", |b| {
        b.iter(|| {
            for pid in &pids {
                let mut found = None;
                for node in session.nodes() {
                    for (candidate, info) in &node.metadata.pid_info {
                        if candidate == pid {
                            found = Some(info);
                        }
                    }
                }
                std::hint::black_box(found.expect("benchmark pid is present"));
            }
        });
    });

    group.finish();
}

criterion_group!(benches, bench_pid_resolution);
criterion_main!(benches);
