//! CLAIM 4: Stack behavior.
//!
//! - default stack size
//! - what happens on overflow (guard-page abort?)
//! - whether stacks are virtual-memory-lazy: RSS of 1000 idle 128KB fibers
//!
//! Run modes:
//!   (no arg)   -> default-size probe + RSS probe
//!   overflow   -> drive a coroutine into stack overflow (expect signal death)

use corosensei::stack::DefaultStack;
use corosensei::Coroutine;

fn read_vmrss_kb() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let kb: u64 = rest
                .trim()
                .trim_end_matches(" kB")
                .trim()
                .parse()
                .unwrap_or(0);
            return kb;
        }
    }
    0
}

fn read_vmsize_kb() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmSize:") {
            return rest.trim().trim_end_matches(" kB").trim().parse().unwrap_or(0);
        }
    }
    0
}

fn scenario_default_size() {
    println!("- scenario: default stack size (DefaultStack::default)");
    // MIN_STACK_SIZE is exported; DefaultStack::default() allocates a fixed
    // size. We can't read its size directly via public API, so we report the
    // documented value and confirm min.
    println!("  MIN_STACK_SIZE = {} bytes", corosensei::stack::MIN_STACK_SIZE);
    // Construct default and a 128KB stack; both must succeed.
    let _d = DefaultStack::default();
    let small = DefaultStack::new(128 * 1024);
    println!("  DefaultStack::new(128*1024) ok = {}", small.is_ok());
    assert!(small.is_ok());
    println!("  (source: unix.rs DefaultStack::default = 1024*1024 = 1 MiB)\n");
}

fn scenario_rss_1000_idle() {
    const N: usize = 1000;
    const STACK: usize = 128 * 1024;
    println!("- scenario: RSS of {N} idle fibers with {}KB stacks", STACK / 1024);

    let rss_before = read_vmrss_kb();
    let vsz_before = read_vmsize_kb();

    // Create N coroutines, each with a 128KB stack, resume each ONCE so it
    // enters its body and suspends (touching only a little of its stack), then
    // hold them all idle. This is the "thousands of parked fibers" scenario.
    let mut fibers: Vec<Coroutine<(), (), (), DefaultStack>> = Vec::with_capacity(N);
    for _ in 0..N {
        let stack = DefaultStack::new(STACK).expect("stack alloc");
        let mut co: Coroutine<(), (), (), DefaultStack> =
            Coroutine::with_stack(stack, |yielder, ()| {
                // small live footprint: a few words on the stack
                let x = [0u8; 256];
                std::hint::black_box(&x);
                yielder.suspend(());
            });
        co.resume(()); // enter + suspend
        fibers.push(co);
    }

    let rss_after = read_vmrss_kb();
    let vsz_after = read_vmsize_kb();

    let rss_delta = rss_after.saturating_sub(rss_before);
    let vsz_delta = vsz_after.saturating_sub(vsz_before);
    let virt_reserved_kb = (N * STACK / 1024) as u64;

    println!("  VmRSS  before={rss_before} KB  after={rss_after} KB  delta={rss_delta} KB");
    println!("  VmSize before={vsz_before} KB  after={vsz_after} KB  delta={vsz_delta} KB");
    println!("  virtual stack reserved (N*128KB) = {virt_reserved_kb} KB");
    let rss_per = rss_delta as f64 / N as f64;
    let virt_per = vsz_delta as f64 / N as f64;
    println!("  => ~{rss_per:.1} KB RSS committed per idle fiber (vs {}KB virtual reserved)", STACK / 1024);
    println!("  => ~{virt_per:.1} KB virtual per fiber");
    // The keystone claim: RSS committed << 128KB virtual, i.e. lazy pages.
    if rss_per < (STACK as f64 / 1024.0) * 0.9 {
        println!("  PASS: idle-fiber RSS is far below reserved virtual -> stacks are VM-lazy\n");
    } else {
        println!("  NOTE: RSS ~= reserved; stacks may be eagerly committed on this platform\n");
    }
    // keep fibers alive until here
    std::hint::black_box(&fibers);
    // On drop, each force_unwinds its suspended body.
}

fn scenario_overflow() {
    println!("- scenario: stack overflow inside a fiber (expect guard-page signal)");
    // Deep uncontrolled recursion on a small fiber stack. The guard page at
    // the end of the mmap'd stack should trap -> SIGSEGV/SIGBUS -> the
    // process dies by signal. This models the v1 "guard-page hit ABORTS".
    #[inline(never)]
    fn recurse(depth: u64) -> u64 {
        let buf = [depth; 512]; // 4KB per frame, defeat TCO
        std::hint::black_box(&buf);
        if depth == 0 {
            0
        } else {
            recurse(depth - 1).wrapping_add(buf[0])
        }
    }
    let stack = DefaultStack::new(128 * 1024).unwrap();
    let mut co: Coroutine<(), (), u64, DefaultStack> = Coroutine::with_stack(stack, |_y, ()| {
        recurse(u64::MAX) // never terminates -> overflow
    });
    println!("  [main] resuming a fiber that will overflow its 128KB stack...");
    let r = co.resume(());
    // If we get here, no overflow happened (unexpected).
    println!("  [main] UNEXPECTED: resume returned without overflow: {:?}", r.as_return());
}

fn main() {
    let mode = std::env::args().nth(1).unwrap_or_default();
    if mode == "overflow" {
        scenario_overflow();
        return;
    }
    println!("=== CLAIM 4: stack behavior ===\n");
    scenario_default_size();
    scenario_rss_1000_idle();
    println!("(run `claim4_stack overflow` in a child process for the overflow probe)");
    println!("=== CLAIM 4 DONE ===");
}
