//! One `instructions:u` A/B cell for the large-map storage kernel decision.
//!
//! Usage: `map_kernel_ab <imbl|otp> <insert|get|update|iterate|remove> <size> <rounds>`.
//! Run each cell under `perf stat -e instructions:u` and compare backends.

use dreamvm_term::map_kernel_ab::{Backend, Operation, run};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [backend, operation, size, rounds] = args.as_slice() else {
        eprintln!("usage: map_kernel_ab <imbl|otp> <op> <size> <rounds>");
        std::process::exit(2);
    };

    let backend = match backend.as_str() {
        "imbl" => Backend::Imbl,
        "otp" => Backend::OtpHamt,
        other => panic!("unknown backend {other}"),
    };
    let operation = match operation.as_str() {
        "insert" => Operation::Insert,
        "get" => Operation::Get,
        "update" => Operation::Update,
        "iterate" => Operation::Iterate,
        "remove" => Operation::Remove,
        other => panic!("unknown operation {other}"),
    };
    let size: usize = size.parse().expect("size");
    let rounds: usize = rounds.parse().expect("rounds");

    println!("{}", run(backend, operation, size, rounds));
}
