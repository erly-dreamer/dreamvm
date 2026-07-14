//! examples/embedded_main.rs -- DREAM linked INTO a Rust binary (14-embedding).
//! The host owns main(); DREAM is a value whose stop() runs the supervision-tree
//! shutdown. Compiles via `cargo build --example embedded_main`.

use dreamvm_native::*;

fn main() -> Result<(), BootError> {
    // Full cluster citizen (or DreamConfig::new() for the Lua mode).
    let dream = Dream::start_blocking(DreamConfig::node("gateway@10.0.0.7", "cookie").schedulers(4))?;

    let node = dream.node(); // the same Node handle as 04

    // Spawn one native process -- a fiber that echoes.
    let _pid = node
        .spawn(ProcessSpec::sync("echo", |fib: &mut Fiber<'_>| -> Result<(), ExitReason> {
            loop {
                match fib.recv::<Ping>() {
                    Delivery::Call { msg: _, from } => {
                        from.reply(fib.env(), Pong)?;
                    }
                    _ => {}
                }
            }
        }))
        .map_err(|_| BootError)?;

    // ... host app runs ...

    dream.stop_blocking() // graceful: supervision-tree shutdown, dist disconnect
}

// minimal protocol for the echo process
struct Ping;
impl Decode for Ping {
    fn decode(_t: TermRef<'_>) -> Result<Self, ConvError> {
        todo!()
    }
}
struct Pong;
impl Encode for Pong {
    fn encode(&self, _b: &mut TermBuilder) {
        todo!()
    }
}
