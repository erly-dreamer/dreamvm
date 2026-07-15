// A borrowed term view cannot cross a thread boundary. Only a detached owner
// may do so. `assert_send` isolates the `Send` bound; `thread::spawn` would also
// require `'static` and obscure the contract this test checks.

use dreamvm_nif::TermRef;
use dreamvm_term::Term;

fn assert_send<T: Send>(_t: T) {}

fn leak_view(t: &Term) {
    let view: TermRef<'_> = TermRef::new(t);
    assert_send(view); // ERROR: TermRef<'_> is !Send
}

fn main() {}
