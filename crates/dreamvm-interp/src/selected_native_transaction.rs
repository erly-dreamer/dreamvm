//! Source-qualified operations for a scoped native transaction.
use super::*;
use dreamvm_native_statepoint::TransactionFrontier as Frontier;

type OperationFn =
    for<'a, 'b, 'c> fn(
        &mut Dispatcher<'a, 'b, 'c>,
        &Instruction,
        &ExecutionModuleDispatchBorrow,
        &mut usize,
        &mut i32,
        i32,
    ) -> Result<Result<(), DispatchStop>, NativeLocalCallEntryRefusal>;

/// One original primitive selected while binding a transaction source.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct NativeTransactionOperation(OperationFn);

// Each invocation validates only its already-selected variant. The full
// frontier match occurs once during binding, before native execution.
macro_rules! transaction_operations {
    ($( $frontier:ident, $name:ident, $pattern:pat =>
       |$dispatcher:ident, $module:ident, $ip:ident, $fcalls:ident, $before:ident| $body:expr; )*) => {
        $(
            #[allow(unused_variables)]
            fn $name(
                $dispatcher: &mut Dispatcher<'_, '_, '_>, instruction: &Instruction,
                $module: &ExecutionModuleDispatchBorrow, $ip: &mut usize,
                $fcalls: &mut i32, $before: i32,
            ) -> Result<Result<(), DispatchStop>, NativeLocalCallEntryRefusal> {
                let $pattern = instruction else {
                    return Err(NativeLocalCallEntryRefusal::Publication);
                };
                Ok($body)
            }
        )*

        /// Bind one source to its exact canonical primitive before entry.
        #[doc(hidden)]
        #[allow(unused_variables)]
        pub fn bind_native_transaction_operation(
            frontier: Frontier, instruction: &Instruction,
        ) -> Option<NativeTransactionOperation> {
            Some(NativeTransactionOperation(match (frontier, instruction) {
                $((Frontier::$frontier, $pattern) => $name,)*
                _ => return None,
            }))
        }
    }
}

transaction_operations! {
    Label, transaction_label, Instruction::Label { .. } => |dispatcher, module, ip, fcalls, before| {
        if dispatcher.process.gates.resident_stateless_bif().as_ref().is_some_and(|holder| {
            holder.resume_ip == *ip
                && (holder.site == ResidentStatelessBifSite::NifStartBifIntercept
                    || holder.target == ResidentBifTarget::RuntimeDebuggerNotify)
        }) || dispatcher.debugger_entry_pending() {
            dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_marker(module))
        } else {
            module.activated_module().record_function_coverage_at_entry_ip(*ip);
            *ip += 1;
            Ok(())
        }
    };
    Line, transaction_line, Instruction::Line { .. } => |dispatcher, module, ip, fcalls, before| {
        dispatcher.op_line_marker(module, ip)
    };
    DebugLine, transaction_debug_line, Instruction::DebugLine { live, .. } => |dispatcher, module, ip, fcalls, before| {
        dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_debug_line(module, *live))
    };
    Allocate, transaction_allocate, Instruction::Allocate { stack_need, live } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.op_allocate_local(stack_need, live, ip)
            };
    AllocateHeap, transaction_allocate_heap, Instruction::AllocateHeap {
                    stack_need,
                    heap_need,
                    live,
                } => |dispatcher, module, ip, fcalls, before| dispatcher.op_allocate_heap_local(stack_need, heap_need, live, ip);
    Deallocate, transaction_deallocate, Instruction::Deallocate { n } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.op_deallocate_local(n, module, ip)
            };
    TestHeap, transaction_test_heap, Instruction::TestHeap { heap_need, live } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.op_test_heap_local(heap_need, live, ip)
            };
    IsEqExact, transaction_is_eq_exact, Instruction::IsEqExact { fail, a, b } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.op_is_eq_exact_local(fail, a, b, module, ip, fcalls)
            };
    IsNeExact, transaction_is_ne_exact, Instruction::IsNeExact { fail, a, b } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.op_is_ne_exact_local(fail, a, b, module, ip, fcalls)
            };
    IsGe, transaction_is_ge, Instruction::IsGe { fail, a, b } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.op_is_ge_local(fail, a, b, module, ip, fcalls)
            };
    IsLt, transaction_is_lt, Instruction::IsLt { fail, a, b } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.op_is_lt_local(fail, a, b, module, ip, fcalls)
            };
    IsInteger, transaction_is_integer, Instruction::IsInteger { fail, src } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.op_is_integer_local(fail, src, module, ip)
            };
    IsNil, transaction_is_nil, Instruction::IsNil { fail, src } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.op_is_nil_local(fail, src, module, ip)
            };
    IsNonemptyList, transaction_is_nonempty_list, Instruction::IsNonemptyList { fail, src } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.op_is_nonempty_list_local(fail, src, module, ip)
            };
    CallExt, transaction_call_ext, Instruction::CallExt { arity, dest } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.op_call_ext_local(arity, dest, module, ip, fcalls)
            };
    Return, transaction_return, Instruction::Return => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_return())
            };
    Call, transaction_call, Instruction::Call { arity, label } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_call(arity, label, module))
            };
    CallOnly, transaction_call_only, Instruction::CallOnly { arity, label } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_call_only(arity, label, module))
            };
    CallExtOnly, transaction_call_ext_only, Instruction::CallExtOnly { arity, dest } => |dispatcher, module, ip, fcalls, before| dispatcher
                .with_canonical_dispatch(ip, fcalls, |s| s.op_call_ext_only(arity, dest, module));
    IsAtom, transaction_is_atom, Instruction::IsAtom { fail, src } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_is_atom(fail, src, module))
            };
    IsPid, transaction_is_pid, Instruction::IsPid { fail, src } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_is_pid(fail, src, module))
            };
    IsTuple, transaction_is_tuple, Instruction::IsTuple { fail, src } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_is_tuple(fail, src, module))
            };
    IsTaggedTuple, transaction_is_tagged_tuple, Instruction::IsTaggedTuple {
                    fail,
                    src,
                    arity,
                    tag,
                } => |dispatcher, module, ip, fcalls, before| dispatcher.with_canonical_dispatch(ip, fcalls, |s| {
                s.op_is_tagged_tuple(fail, src, arity, tag, module)
            });
    TestArity, transaction_test_arity, Instruction::TestArity { fail, src, arity } => |dispatcher, module, ip, fcalls, before| dispatcher
                .with_canonical_dispatch(ip, fcalls, |s| s.op_test_arity(fail, src, arity, module));
    GetList, transaction_get_list, Instruction::GetList { src, hd, tl } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_get_list(src, hd, tl, module))
            };
    GetTl, transaction_get_tl, Instruction::GetTl { src, dst } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_get_tl(src, dst, module))
            };
    GetTupleElement, transaction_get_tuple_element, Instruction::GetTupleElement { src, index, dst } => |dispatcher, module, ip, fcalls, before| dispatcher
                .with_canonical_dispatch(ip, fcalls, |s| {
                    s.op_get_tuple_element(src, index, dst, module)
                });
    SelectVal, transaction_select_val, Instruction::SelectVal { src, fail, cases } => |dispatcher, module, ip, fcalls, before| dispatcher
                .with_canonical_dispatch(ip, fcalls, |s| s.op_select_val(src, fail, cases, module));
    SelectTupleArity, transaction_select_tuple_arity, Instruction::SelectTupleArity { src, fail, cases } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| {
                    s.op_select_tuple_arity(src, fail, cases, module)
                })
            };
    PutList, transaction_put_list, Instruction::PutList { head, tail, dst } => |dispatcher, module, ip, fcalls, before| dispatcher
                .with_canonical_dispatch(ip, fcalls, |s| {
                    s.op_put_list(head, tail, dst, module, before)
                });
    PutTuple, transaction_put_tuple, Instruction::PutTuple { dst, elements } => |dispatcher, module, ip, fcalls, before| dispatcher
                .with_canonical_dispatch(ip, fcalls, |s| {
                    s.op_put_tuple(dst, elements, module, before)
                });
    Trim, transaction_trim, Instruction::Trim { words, .. } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_trim(words, module))
            };
    Send, transaction_send, Instruction::Send => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_send(module))
            };
    LoopRec, transaction_loop_rec, Instruction::LoopRec { fail, dst } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_loop_rec(fail, dst, module))
            };
    LoopRecEnd, transaction_loop_rec_end, Instruction::LoopRecEnd { start } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_loop_rec_end(start, module))
            };
    RemoveMessage, transaction_remove_message, Instruction::RemoveMessage => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_remove_message(module))
            };
    Wait, transaction_wait, Instruction::Wait { start } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_wait(start, module))
            };
    WaitTimeout, transaction_wait_timeout, Instruction::WaitTimeout { start, timeout } => |dispatcher, module, ip, fcalls, before| dispatcher
                .with_canonical_dispatch(ip, fcalls, |s| s.op_wait_timeout(start, timeout, module));
    Timeout, transaction_timeout, Instruction::Timeout => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_timeout(module))
            };
    Catch, transaction_catch, Instruction::Catch { y, fail } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_catch(y, fail, module))
            };
    CatchEnd, transaction_catch_end, Instruction::CatchEnd { y } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_catch_end(y, module))
            };
    Try, transaction_try, Instruction::Try { y, fail } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_try(y, fail, module))
            };
    TryCase, transaction_try_case, Instruction::TryCase { y } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_try_case(y, module))
            };
    TryEnd, transaction_try_end, Instruction::TryEnd { y } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_try_end(y, module))
            };
    RecvMarkerReserve, transaction_recv_marker_reserve, Instruction::RecvMarkerReserve { dst } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_recv_marker_reserve(dst, module))
            };
    RecvMarkerBind, transaction_recv_marker_bind, Instruction::RecvMarkerBind { marker, reference } => |dispatcher, module, ip, fcalls, before| dispatcher
                .with_canonical_dispatch(ip, fcalls, |s| {
                    s.op_recv_marker_bind(marker, reference, module)
                });
    RecvMarkerClear, transaction_recv_marker_clear, Instruction::RecvMarkerClear { reference } => |dispatcher, module, ip, fcalls, before| dispatcher
                .with_canonical_dispatch(ip, fcalls, |s| s.op_recv_marker_clear(reference, module));
    RecvMarkerUse, transaction_recv_marker_use, Instruction::RecvMarkerUse { reference } => |dispatcher, module, ip, fcalls, before| dispatcher
                .with_canonical_dispatch(ip, fcalls, |s| s.op_recv_marker_use(reference, module));
    CallFun, transaction_call_fun, Instruction::CallFun { arity } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_call_fun(arity, module))
            };
    CallFun2, transaction_call_fun2, Instruction::CallFun2 { arity, fun_reg } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_call_fun2(arity, fun_reg, module))
            };
    CallFunLast, transaction_call_fun_last, Instruction::CallFunLast { arity, dealloc } => |dispatcher, module, ip, fcalls, before| dispatcher
                .with_canonical_dispatch(ip, fcalls, |s| {
                    s.op_call_fun_last(arity, dealloc, module)
                });
    CallFun2Last, transaction_call_fun2_last, Instruction::CallFun2Last {
                    arity,
                    fun_reg,
                    dealloc,
                } => |dispatcher, module, ip, fcalls, before| dispatcher.with_canonical_dispatch(ip, fcalls, |s| {
                s.op_call_fun2_last(arity, fun_reg, dealloc, module)
            });
    LiteralMove, transaction_literal_move, Instruction::Move { src, dst } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.op_move_local(src, dst, module, ip)
            };
    Bif0, transaction_bif0, Instruction::Bif0 { dest, dst } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_bif0(dest, dst, module))
            };
    Bif1, transaction_bif1, Instruction::Bif1 { fail, bif, a, dst } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_bif1(fail, bif, a, dst, module))
            };
    GcBif1, transaction_gc_bif1, Instruction::GcBif1 {
                    fail,
                    live,
                    bif,
                    a,
                    dst,
                } => |dispatcher, module, ip, fcalls, before| dispatcher.with_canonical_dispatch(ip, fcalls, |s| {
                s.op_gc_bif1(fail, live, bif, a, dst, module)
            });
    GcBif3, transaction_gc_bif3, Instruction::GcBif3 {
                    fail,
                    live,
                    bif,
                    a,
                    b,
                    c,
                    dst,
                } => |dispatcher, module, ip, fcalls, before| dispatcher.with_canonical_dispatch(ip, fcalls, |s| {
                s.op_gc_bif3(fail, live, bif, a, b, c, dst, module)
            });
    MakeFun3, transaction_make_fun3, Instruction::MakeFun3(args) => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| {
                    s.op_make_fun3(
                        &args.module,
                        &args.function,
                        &args.arity,
                        &args.fun_label,
                        &args.num_free,
                        &args.dst,
                        &args.env,
                        &args.index,
                        &args.old_index,
                        &args.old_uniq,
                        module,
                    )
                })
            };
    Badmatch, transaction_badmatch, Instruction::Badmatch { src } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_badmatch(src, module))
            };
    CaseEnd, transaction_case_end, Instruction::CaseEnd { src } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_case_end(src, module))
            };
    BuildStacktrace, transaction_build_stacktrace, Instruction::BuildStacktrace => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_build_stacktrace(module))
            };
    Raise, transaction_raise, Instruction::Raise { trace, reason } => |dispatcher, module, ip, fcalls, before| {
                dispatcher.with_canonical_dispatch(ip, fcalls, |s| s.op_raise(trace, reason, module))
            };
}
