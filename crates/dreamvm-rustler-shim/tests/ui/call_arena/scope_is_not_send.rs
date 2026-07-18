#[path = "../../../src/call_arena.rs"]
mod call_arena;

use call_arena::with_call_scope;

fn assert_send<T: Send>(_: T) {}

fn main() {
    with_call_scope::<String, _>(|scope, _| {
        assert_send(scope);
    });
}
