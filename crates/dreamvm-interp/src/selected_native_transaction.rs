//! Source-qualified operations for a scoped native transaction.
use super::*;
use dreamvm_native_statepoint::TransactionFrontier as Frontier;

impl Dispatcher<'_, '_, '_> {
    /// Execute the one primitive selected by the bound source plan. The caller
    /// qualifies source, original cost and publication before entering here.
    /// A mismatched instruction refuses before invoking any primitive.
    fn dispatch_transaction_frontier(
        &mut self,
        frontier: Frontier,
        instruction: &Instruction,
        module: &ExecutionModuleDispatchBorrow,
        ip: &mut usize,
        fcalls: &mut i32,
        before: i32,
    ) -> Result<Result<(), DispatchStop>, NativeLocalCallEntryRefusal> {
        Ok(match (frontier, instruction) {
            (Frontier::Allocate, Instruction::Allocate { stack_need, live }) => {
                self.op_allocate_local(stack_need, live, ip)
            }
            (
                Frontier::AllocateHeap,
                Instruction::AllocateHeap {
                    stack_need,
                    heap_need,
                    live,
                },
            ) => self.op_allocate_heap_local(stack_need, heap_need, live, ip),
            (Frontier::Deallocate, Instruction::Deallocate { n }) => {
                self.op_deallocate_local(n, module, ip)
            }
            (Frontier::TestHeap, Instruction::TestHeap { heap_need, live }) => {
                self.op_test_heap_local(heap_need, live, ip)
            }
            (Frontier::IsEqExact, Instruction::IsEqExact { fail, a, b }) => {
                self.op_is_eq_exact_local(fail, a, b, module, ip, fcalls)
            }
            (Frontier::IsNeExact, Instruction::IsNeExact { fail, a, b }) => {
                self.op_is_ne_exact_local(fail, a, b, module, ip, fcalls)
            }
            (Frontier::IsGe, Instruction::IsGe { fail, a, b }) => {
                self.op_is_ge_local(fail, a, b, module, ip, fcalls)
            }
            (Frontier::IsLt, Instruction::IsLt { fail, a, b }) => {
                self.op_is_lt_local(fail, a, b, module, ip, fcalls)
            }
            (Frontier::IsInteger, Instruction::IsInteger { fail, src }) => {
                self.op_is_integer_local(fail, src, module, ip)
            }
            (Frontier::IsNil, Instruction::IsNil { fail, src }) => {
                self.op_is_nil_local(fail, src, module, ip)
            }
            (Frontier::IsNonemptyList, Instruction::IsNonemptyList { fail, src }) => {
                self.op_is_nonempty_list_local(fail, src, module, ip)
            }
            (Frontier::CallExt, Instruction::CallExt { arity, dest }) => {
                self.op_call_ext_local(arity, dest, module, ip, fcalls)
            }
            (Frontier::Return, Instruction::Return) => {
                self.with_canonical_dispatch(ip, fcalls, |s| s.op_return())
            }
            (Frontier::Call, Instruction::Call { arity, label }) => {
                self.with_canonical_dispatch(ip, fcalls, |s| s.op_call(arity, label, module))
            }
            (Frontier::CallOnly, Instruction::CallOnly { arity, label }) => {
                self.with_canonical_dispatch(ip, fcalls, |s| s.op_call_only(arity, label, module))
            }
            (Frontier::CallExtOnly, Instruction::CallExtOnly { arity, dest }) => self
                .with_canonical_dispatch(ip, fcalls, |s| s.op_call_ext_only(arity, dest, module)),
            (Frontier::IsAtom, Instruction::IsAtom { fail, src }) => {
                self.with_canonical_dispatch(ip, fcalls, |s| s.op_is_atom(fail, src, module))
            }
            (Frontier::IsPid, Instruction::IsPid { fail, src }) => {
                self.with_canonical_dispatch(ip, fcalls, |s| s.op_is_pid(fail, src, module))
            }
            (Frontier::IsTuple, Instruction::IsTuple { fail, src }) => {
                self.with_canonical_dispatch(ip, fcalls, |s| s.op_is_tuple(fail, src, module))
            }
            (
                Frontier::IsTaggedTuple,
                Instruction::IsTaggedTuple {
                    fail,
                    src,
                    arity,
                    tag,
                },
            ) => self.with_canonical_dispatch(ip, fcalls, |s| {
                s.op_is_tagged_tuple(fail, src, arity, tag, module)
            }),
            (Frontier::TestArity, Instruction::TestArity { fail, src, arity }) => self
                .with_canonical_dispatch(ip, fcalls, |s| s.op_test_arity(fail, src, arity, module)),
            (Frontier::GetList, Instruction::GetList { src, hd, tl }) => {
                self.with_canonical_dispatch(ip, fcalls, |s| s.op_get_list(src, hd, tl, module))
            }
            (Frontier::GetTl, Instruction::GetTl { src, dst }) => {
                self.with_canonical_dispatch(ip, fcalls, |s| s.op_get_tl(src, dst, module))
            }
            (Frontier::GetTupleElement, Instruction::GetTupleElement { src, index, dst }) => self
                .with_canonical_dispatch(ip, fcalls, |s| {
                    s.op_get_tuple_element(src, index, dst, module)
                }),
            (Frontier::SelectVal, Instruction::SelectVal { src, fail, cases }) => self
                .with_canonical_dispatch(ip, fcalls, |s| s.op_select_val(src, fail, cases, module)),
            (Frontier::SelectTupleArity, Instruction::SelectTupleArity { src, fail, cases }) => {
                self.with_canonical_dispatch(ip, fcalls, |s| {
                    s.op_select_tuple_arity(src, fail, cases, module)
                })
            }
            (Frontier::PutList, Instruction::PutList { head, tail, dst }) => self
                .with_canonical_dispatch(ip, fcalls, |s| {
                    s.op_put_list(head, tail, dst, module, before)
                }),
            (Frontier::PutTuple, Instruction::PutTuple { dst, elements }) => self
                .with_canonical_dispatch(ip, fcalls, |s| {
                    s.op_put_tuple(dst, elements, module, before)
                }),
            (Frontier::Trim, Instruction::Trim { words, .. }) => {
                self.with_canonical_dispatch(ip, fcalls, |s| s.op_trim(words, module))
            }
            (Frontier::Send, Instruction::Send) => {
                self.with_canonical_dispatch(ip, fcalls, |s| s.op_send(module))
            }
            (Frontier::LoopRec, Instruction::LoopRec { fail, dst }) => {
                self.with_canonical_dispatch(ip, fcalls, |s| s.op_loop_rec(fail, dst, module))
            }
            (Frontier::LoopRecEnd, Instruction::LoopRecEnd { start }) => {
                self.with_canonical_dispatch(ip, fcalls, |s| s.op_loop_rec_end(start, module))
            }
            (Frontier::RemoveMessage, Instruction::RemoveMessage) => {
                self.with_canonical_dispatch(ip, fcalls, |s| s.op_remove_message(module))
            }
            (Frontier::Wait, Instruction::Wait { start }) => {
                self.with_canonical_dispatch(ip, fcalls, |s| s.op_wait(start, module))
            }
            (Frontier::WaitTimeout, Instruction::WaitTimeout { start, timeout }) => self
                .with_canonical_dispatch(ip, fcalls, |s| s.op_wait_timeout(start, timeout, module)),
            (Frontier::Timeout, Instruction::Timeout) => {
                self.with_canonical_dispatch(ip, fcalls, |s| s.op_timeout(module))
            }
            (Frontier::Catch, Instruction::Catch { y, fail }) => {
                self.with_canonical_dispatch(ip, fcalls, |s| s.op_catch(y, fail, module))
            }
            (Frontier::CatchEnd, Instruction::CatchEnd { y }) => {
                self.with_canonical_dispatch(ip, fcalls, |s| s.op_catch_end(y, module))
            }
            (Frontier::Try, Instruction::Try { y, fail }) => {
                self.with_canonical_dispatch(ip, fcalls, |s| s.op_try(y, fail, module))
            }
            (Frontier::TryCase, Instruction::TryCase { y }) => {
                self.with_canonical_dispatch(ip, fcalls, |s| s.op_try_case(y, module))
            }
            (Frontier::TryEnd, Instruction::TryEnd { y }) => {
                self.with_canonical_dispatch(ip, fcalls, |s| s.op_try_end(y, module))
            }
            (Frontier::RecvMarkerReserve, Instruction::RecvMarkerReserve { dst }) => {
                self.with_canonical_dispatch(ip, fcalls, |s| s.op_recv_marker_reserve(dst, module))
            }
            (Frontier::RecvMarkerBind, Instruction::RecvMarkerBind { marker, reference }) => self
                .with_canonical_dispatch(ip, fcalls, |s| {
                    s.op_recv_marker_bind(marker, reference, module)
                }),
            (Frontier::RecvMarkerClear, Instruction::RecvMarkerClear { reference }) => self
                .with_canonical_dispatch(ip, fcalls, |s| s.op_recv_marker_clear(reference, module)),
            (Frontier::RecvMarkerUse, Instruction::RecvMarkerUse { reference }) => self
                .with_canonical_dispatch(ip, fcalls, |s| s.op_recv_marker_use(reference, module)),
            (Frontier::CallFun, Instruction::CallFun { arity }) => {
                self.with_canonical_dispatch(ip, fcalls, |s| s.op_call_fun(arity, module))
            }
            (Frontier::CallFun2, Instruction::CallFun2 { arity, fun_reg }) => {
                self.with_canonical_dispatch(ip, fcalls, |s| s.op_call_fun2(arity, fun_reg, module))
            }
            (Frontier::CallFunLast, Instruction::CallFunLast { arity, dealloc }) => self
                .with_canonical_dispatch(ip, fcalls, |s| {
                    s.op_call_fun_last(arity, dealloc, module)
                }),
            (
                Frontier::CallFun2Last,
                Instruction::CallFun2Last {
                    arity,
                    fun_reg,
                    dealloc,
                },
            ) => self.with_canonical_dispatch(ip, fcalls, |s| {
                s.op_call_fun2_last(arity, fun_reg, dealloc, module)
            }),
            (Frontier::LiteralMove, Instruction::Move { src, dst }) => {
                self.op_move_local(src, dst, module, ip)
            }
            (Frontier::Bif0, Instruction::Bif0 { dest, dst }) => {
                self.with_canonical_dispatch(ip, fcalls, |s| s.op_bif0(dest, dst, module))
            }
            (Frontier::Bif1, Instruction::Bif1 { fail, bif, a, dst }) => {
                self.with_canonical_dispatch(ip, fcalls, |s| s.op_bif1(fail, bif, a, dst, module))
            }
            (
                Frontier::GcBif1,
                Instruction::GcBif1 {
                    fail,
                    live,
                    bif,
                    a,
                    dst,
                },
            ) => self.with_canonical_dispatch(ip, fcalls, |s| {
                s.op_gc_bif1(fail, live, bif, a, dst, module)
            }),
            (
                Frontier::GcBif3,
                Instruction::GcBif3 {
                    fail,
                    live,
                    bif,
                    a,
                    b,
                    c,
                    dst,
                },
            ) => self.with_canonical_dispatch(ip, fcalls, |s| {
                s.op_gc_bif3(fail, live, bif, a, b, c, dst, module)
            }),
            (Frontier::MakeFun3, Instruction::MakeFun3(args)) => {
                self.with_canonical_dispatch(ip, fcalls, |s| {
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
            }
            (Frontier::Badmatch, Instruction::Badmatch { src }) => {
                self.with_canonical_dispatch(ip, fcalls, |s| s.op_badmatch(src, module))
            }
            (Frontier::CaseEnd, Instruction::CaseEnd { src }) => {
                self.with_canonical_dispatch(ip, fcalls, |s| s.op_case_end(src, module))
            }
            (Frontier::BuildStacktrace, Instruction::BuildStacktrace) => {
                self.with_canonical_dispatch(ip, fcalls, |s| s.op_build_stacktrace(module))
            }
            (Frontier::Raise, Instruction::Raise { trace, reason }) => {
                self.with_canonical_dispatch(ip, fcalls, |s| s.op_raise(trace, reason, module))
            }
            _ => return Err(NativeLocalCallEntryRefusal::Publication),
        })
    }
}
