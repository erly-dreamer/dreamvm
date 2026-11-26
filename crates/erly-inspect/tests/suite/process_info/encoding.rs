use erly_etf::Term;
use erly_inspect::process_info::{
    Item, RpcEnvelope, encode_process_flag_save_calls_call, encode_process_info_call,
    encode_process_info_items_call, encode_processes_call,
};
use erly_symbols::{Atom, Pid};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom_term(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

fn synthetic_pid() -> Pid {
    Pid::new(Atom::known("nonode@nohost"), 42, 0, 1)
}

fn list_elements(env: &RpcEnvelope) -> &Vec<Term> {
    match &env.args {
        Term::List { elements, tail } => {
            assert!(
                matches!(tail.as_ref(), Term::Nil),
                "expected proper args list with Nil tail, got {tail:?}"
            );
            elements
        }
        other => panic!("expected list args, got {other:?}"),
    }
}

/// Extract the item list (second arg) from a process_info call.
fn items_arg(env: &RpcEnvelope) -> &Vec<Term> {
    let elems = list_elements(env);
    assert_eq!(elems.len(), 2, "process_info/2 args should have 2 elements");
    match &elems[1] {
        Term::List { elements, tail } => {
            assert!(
                matches!(tail.as_ref(), Term::Nil),
                "expected proper item list with Nil tail, got {tail:?}"
            );
            elements
        }
        other => panic!("expected item list as second arg, got {other:?}"),
    }
}

fn single_item_term(item: Item) -> Term {
    let pid = synthetic_pid();
    let env = encode_process_info_items_call(pid, &[item]);
    let args = items_arg(&env);
    assert_eq!(args.len(), 1, "expected one item in list");
    args[0].clone()
}

// ---------------------------------------------------------------------------
// Process-info/1 (no item list)
// ---------------------------------------------------------------------------

#[test]
fn encode_process_info_no_items_has_single_pid_arg() {
    let pid = synthetic_pid();
    let expected = pid.clone();
    let env = encode_process_info_call(pid);
    assert_eq!(env.module.as_str(), "erlang");
    assert_eq!(env.function.as_str(), "process_info");
    assert_eq!(env.label, "erlang:process_info");
    let elems = list_elements(&env);
    assert_eq!(elems.len(), 1, "process_info/1 takes one arg (the pid)");
    assert!(matches!(&elems[0], Term::Pid(actual) if actual == &expected));
}

// ---------------------------------------------------------------------------
// erlang:processes/0
// ---------------------------------------------------------------------------

#[test]
fn encode_processes_call_has_nil_args() {
    let env = encode_processes_call();
    assert_eq!(env.module.as_str(), "erlang");
    assert_eq!(env.function.as_str(), "processes");
    assert_eq!(env.label, "erlang:processes");
    assert_eq!(env.args, Term::Nil);
}

// ---------------------------------------------------------------------------
// Item encoding: all 41 variants
// ---------------------------------------------------------------------------

#[test]
fn item_registered_name() {
    assert_eq!(
        single_item_term(Item::RegisteredName),
        atom_term("registered_name")
    );
}

#[test]
fn item_current_function() {
    assert_eq!(
        single_item_term(Item::CurrentFunction),
        atom_term("current_function")
    );
}

#[test]
fn item_initial_call() {
    assert_eq!(
        single_item_term(Item::InitialCall),
        atom_term("initial_call")
    );
}

#[test]
fn item_status() {
    assert_eq!(single_item_term(Item::Status), atom_term("status"));
}

#[test]
fn item_messages() {
    assert_eq!(single_item_term(Item::Messages), atom_term("messages"));
}

#[test]
fn item_message_queue_len() {
    assert_eq!(
        single_item_term(Item::MessageQueueLen),
        atom_term("message_queue_len")
    );
}

#[test]
fn item_links() {
    assert_eq!(single_item_term(Item::Links), atom_term("links"));
}

#[test]
fn item_monitors() {
    assert_eq!(single_item_term(Item::Monitors), atom_term("monitors"));
}

#[test]
fn item_monitored_by() {
    assert_eq!(
        single_item_term(Item::MonitoredBy),
        atom_term("monitored_by")
    );
}

#[test]
fn item_dictionary() {
    assert_eq!(single_item_term(Item::Dictionary), atom_term("dictionary"));
}

#[test]
fn item_trap_exit() {
    assert_eq!(single_item_term(Item::TrapExit), atom_term("trap_exit"));
}

#[test]
fn item_error_handler() {
    assert_eq!(
        single_item_term(Item::ErrorHandler),
        atom_term("error_handler")
    );
}

#[test]
fn item_heap_size() {
    assert_eq!(single_item_term(Item::HeapSize), atom_term("heap_size"));
}

#[test]
fn item_stack_size() {
    assert_eq!(single_item_term(Item::StackSize), atom_term("stack_size"));
}

#[test]
fn item_memory() {
    assert_eq!(single_item_term(Item::Memory), atom_term("memory"));
}

#[test]
fn item_garbage_collection() {
    assert_eq!(
        single_item_term(Item::GarbageCollection),
        atom_term("garbage_collection")
    );
}

#[test]
fn item_group_leader() {
    assert_eq!(
        single_item_term(Item::GroupLeader),
        atom_term("group_leader")
    );
}

#[test]
fn item_reductions() {
    assert_eq!(single_item_term(Item::Reductions), atom_term("reductions"));
}

#[test]
fn item_priority() {
    assert_eq!(single_item_term(Item::Priority), atom_term("priority"));
}

#[test]
fn item_trace() {
    assert_eq!(single_item_term(Item::Trace), atom_term("trace"));
}

#[test]
fn item_binary() {
    assert_eq!(single_item_term(Item::Binary), atom_term("binary"));
}

#[test]
fn item_sequential_trace_token() {
    assert_eq!(
        single_item_term(Item::SequentialTraceToken),
        atom_term("sequential_trace_token")
    );
}

#[test]
fn item_catchlevel() {
    assert_eq!(single_item_term(Item::Catchlevel), atom_term("catchlevel"));
}

#[test]
fn item_backtrace() {
    assert_eq!(single_item_term(Item::Backtrace), atom_term("backtrace"));
}

#[test]
fn item_last_calls() {
    assert_eq!(single_item_term(Item::LastCalls), atom_term("last_calls"));
}

#[test]
fn item_total_heap_size() {
    assert_eq!(
        single_item_term(Item::TotalHeapSize),
        atom_term("total_heap_size")
    );
}

#[test]
fn item_suspending() {
    assert_eq!(single_item_term(Item::Suspending), atom_term("suspending"));
}

#[test]
fn item_min_heap_size() {
    assert_eq!(
        single_item_term(Item::MinHeapSize),
        atom_term("min_heap_size")
    );
}

#[test]
fn item_min_bin_vheap_size() {
    assert_eq!(
        single_item_term(Item::MinBinVheapSize),
        atom_term("min_bin_vheap_size")
    );
}

#[test]
fn item_max_heap_size() {
    assert_eq!(
        single_item_term(Item::MaxHeapSize),
        atom_term("max_heap_size")
    );
}

#[test]
fn item_current_location() {
    assert_eq!(
        single_item_term(Item::CurrentLocation),
        atom_term("current_location")
    );
}

#[test]
fn item_current_stacktrace() {
    assert_eq!(
        single_item_term(Item::CurrentStacktrace),
        atom_term("current_stacktrace")
    );
}

#[test]
fn item_message_queue_data() {
    assert_eq!(
        single_item_term(Item::MessageQueueData),
        atom_term("message_queue_data")
    );
}

#[test]
fn item_garbage_collection_info() {
    assert_eq!(
        single_item_term(Item::GarbageCollectionInfo),
        atom_term("garbage_collection_info")
    );
}

#[test]
fn item_magic_ref() {
    assert_eq!(single_item_term(Item::MagicRef), atom_term("magic_ref"));
}

#[test]
fn item_fullsweep_after() {
    assert_eq!(
        single_item_term(Item::FullsweepAfter),
        atom_term("fullsweep_after")
    );
}

#[test]
fn item_parent() {
    assert_eq!(single_item_term(Item::Parent), atom_term("parent"));
}

#[test]
fn item_async_dist() {
    assert_eq!(single_item_term(Item::AsyncDist), atom_term("async_dist"));
}

#[test]
fn item_label() {
    assert_eq!(single_item_term(Item::Label), atom_term("label"));
}

#[test]
fn item_priority_messages() {
    assert_eq!(
        single_item_term(Item::PriorityMessages),
        atom_term("priority_messages")
    );
}

// ---------------------------------------------------------------------------
// DictionaryKey: tuple form
// ---------------------------------------------------------------------------

#[test]
fn item_dictionary_key_produces_tuple() {
    let key = atom_term("my_key");
    let t = single_item_term(Item::DictionaryKey(key.clone()));
    assert_eq!(
        t,
        Term::Tuple(vec![atom_term("dictionary"), key]),
        "DictionaryKey should encode as {{dictionary, Key}}"
    );
}

#[test]
fn item_dictionary_key_integer_key() {
    let key = Term::SmallInteger(42);
    let t = single_item_term(Item::DictionaryKey(key.clone()));
    assert_eq!(t, Term::Tuple(vec![atom_term("dictionary"), key]));
}

#[test]
fn multiple_dictionary_keys_produce_distinct_tuples() {
    let pid = synthetic_pid();
    let k1 = atom_term("key_one");
    let k2 = atom_term("key_two");
    let env = encode_process_info_items_call(
        pid,
        &[
            Item::DictionaryKey(k1.clone()),
            Item::DictionaryKey(k2.clone()),
        ],
    );
    let items = items_arg(&env);
    assert_eq!(items.len(), 2);
    assert_eq!(items[0], Term::Tuple(vec![atom_term("dictionary"), k1]));
    assert_eq!(items[1], Term::Tuple(vec![atom_term("dictionary"), k2]));
}

// ---------------------------------------------------------------------------
// Multi-item ordering
// ---------------------------------------------------------------------------

#[test]
fn multi_item_call_preserves_order() {
    let pid = synthetic_pid();
    let items = &[Item::Status, Item::Memory, Item::Reductions];
    let env = encode_process_info_items_call(pid, items);
    let args = items_arg(&env);
    assert_eq!(args.len(), 3);
    assert_eq!(args[0], atom_term("status"));
    assert_eq!(args[1], atom_term("memory"));
    assert_eq!(args[2], atom_term("reductions"));
}

#[test]
fn empty_item_list_produces_nil_items_list() {
    let pid = synthetic_pid();
    let env = encode_process_info_items_call(pid, &[]);
    let elems = list_elements(&env);
    assert_eq!(elems.len(), 2);
    assert_eq!(elems[1], Term::Nil, "empty items -> Term::Nil");
}

// ---------------------------------------------------------------------------
// process_flag/3 (save_calls)
// ---------------------------------------------------------------------------

#[test]
fn encode_process_flag_save_calls_has_module_and_function() {
    let pid = synthetic_pid();
    let env = encode_process_flag_save_calls_call(pid, 5);
    assert_eq!(env.module.as_str(), "erlang");
    assert_eq!(env.function.as_str(), "process_flag");
    assert_eq!(env.label, "erlang:process_flag/3");
}

#[test]
fn encode_process_flag_save_calls_has_three_args_pid_atom_value() {
    let pid = synthetic_pid();
    let env = encode_process_flag_save_calls_call(pid.clone(), 5);
    let elems = list_elements(&env);
    assert_eq!(elems.len(), 3, "process_flag/3 args should have 3 elements");
    assert_eq!(elems[0], Term::Pid(pid));
    assert_eq!(elems[1], atom_term("save_calls"));
    assert_eq!(elems[2], Term::Integer(5));
}

#[test]
fn encode_process_flag_save_calls_zero_disables() {
    let pid = synthetic_pid();
    let env = encode_process_flag_save_calls_call(pid, 0);
    let elems = list_elements(&env);
    assert_eq!(elems[2], Term::Integer(0));
}

#[test]
fn encode_process_flag_save_calls_max_value() {
    let pid = synthetic_pid();
    // u16::MAX exceeds OTP's documented 10000 cap; the encoder does not
    // pre-validate (OTP surfaces out-of-range values as badarg -> BadRpc
    // via the decoder), it only guarantees an infallible wire encoding.
    let env = encode_process_flag_save_calls_call(pid, u16::MAX);
    let elems = list_elements(&env);
    assert_eq!(elems[2], Term::Integer(i32::from(u16::MAX)));
}

#[test]
fn encode_process_flag_save_calls_moves_pid_into_envelope() {
    // Use a >22-byte node name so `Atom` is `Shared(Arc<str>)` rather than
    // stack-inlined, letting `.as_ptr()` verify zero heap reallocation.
    let pid = Pid::new(Atom::known("long_canonical_peer_node@127.0.0.1"), 42, 0, 1);
    let node_ptr = pid.node().as_str().as_ptr();

    let env = encode_process_flag_save_calls_call(pid, 5);
    let Term::Pid(encoded) = &list_elements(&env)[0] else {
        panic!("expected pid argument");
    };

    assert_eq!(encoded.node().as_str().as_ptr(), node_ptr);
}
