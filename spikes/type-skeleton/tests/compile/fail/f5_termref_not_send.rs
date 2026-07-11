// F5 -- a borrowed view crossing a thread boundary. 02's law: "the only term
// shape that may cross threads is OwnedTerm." TermRef<'a> is !Send; asserting
// Send on it must fail. (assert_send isolates the Send bound; a raw thread::spawn
// would also trip 'static, muddying which law fired.)

use dreamvm_native::*;

fn assert_send<T: Send>(_t: T) {}

fn leak_view(d: &Delivery<Raw>) {
    let view: TermRef<'_> = d.borrow().unwrap();
    assert_send(view); // ERROR: TermRef<'_> is !Send
}

fn main() {}
