//! Iterative HIR-to-bytecode compiler for `erly-pcre2`.
//!
//! Translates a [`ParsedPattern`] into a flat indexed [`Code`] using an explicit
//! heap work stack (zero OS-stack recursion). Performs literal-byte coalescing,
//! nullable-group (`SBRA`) empty-match loop guarding, counted-loop emission for
//! `{m,n}` quantifiers, and branch-preserving lookbehind stepping.

use std::collections::HashMap;

use crate::ast::{
    CharClass, ClassItem, CondKind, ExtClassAstOp, GroupKind, HirArena, HirId, HirNode,
    ParsedPattern, PosixClass, RecurseTarget, RepeatMode, Shorthand, VerbKind,
};
use crate::ir::{BitSet, Code, ExtClass, ExtClassOp, Insn, VerbOp, XClass};
use crate::options::CompileOptions;
use crate::study::{auto_possess_pass, match_ascii_posix, study_pattern};
use crate::ucd::{self, UnicodeProperty};

/// Compile a [`ParsedPattern`] into an immutable [`Code`].
pub(crate) fn compile_pattern(mut parsed: ParsedPattern) -> Code {
    auto_possess_pass(&mut parsed);
    let study = study_pattern(&parsed);
    let utf = parsed.options.contains(CompileOptions::UTF);
    let nullable = compute_nullable(&parsed.arena, parsed.root);
    let char_bounds = compute_char_bounds(&parsed.arena, parsed.root);
    let has_then = parsed.arena.nodes.iter().any(|n| {
        matches!(
            n,
            HirNode::Verb {
                kind: VerbKind::Then,
                ..
            }
        )
    });

    let mut compiler = Compiler {
        arena: &parsed.arena,
        utf,
        has_then,
        nullable: &nullable,
        char_bounds: &char_bounds,
        insns: Vec::new(),
        literals: Vec::new(),
        bitsets: Vec::new(),
        xclasses: Vec::new(),
        ext_classes: Vec::new(),
        marks: Vec::new(),
        mark_intern: HashMap::new(),
        group_entry_pcs: vec![0u32; parsed.capture_count as usize + 1],
        group_entry_seen: vec![false; parsed.capture_count as usize + 1],
        scan_lists: Vec::new(),
        progress_slots: 0,
        counter_slots: 0,
    };
    compiler.group_entry_seen[0] = true;

    compiler.compile_root(parsed.root);
    compiler.emit(Insn::Match);

    Code {
        insns: compiler.insns,
        literals: compiler.literals,
        bitsets: compiler.bitsets,
        xclasses: compiler.xclasses,
        ext_classes: compiler.ext_classes,
        marks: compiler.marks,
        group_entry_pcs: compiler.group_entry_pcs,
        scan_lists: compiler.scan_lists,
        capture_count: parsed.capture_count,
        progress_slot_count: compiler.progress_slots,
        counter_slot_count: compiler.counter_slots,
        options: parsed.options,
        newline: parsed.newline,
        bsr: parsed.bsr,
        default_notempty: parsed.default_notempty,
        default_notempty_atstart: parsed.default_notempty_atstart,
        limit_match: parsed.limit_match,
        limit_depth: parsed.limit_depth,
        limit_heap: parsed.limit_heap,
        names: parsed.names,
        named_groups: parsed.named_groups,
        max_lookbehind: parsed.max_lookbehind,
        study,
    }
}

struct Compiler<'a> {
    arena: &'a HirArena,
    utf: bool,
    has_then: bool,
    nullable: &'a [bool],
    char_bounds: &'a [Option<(u16, u16)>],
    insns: Vec<Insn>,
    literals: Vec<u8>,
    bitsets: Vec<BitSet>,
    xclasses: Vec<XClass>,
    ext_classes: Vec<ExtClass>,
    marks: Vec<Vec<u8>>,
    mark_intern: HashMap<Vec<u8>, u32>,
    group_entry_pcs: Vec<u32>,
    group_entry_seen: Vec<bool>,
    scan_lists: Vec<Vec<u32>>,
    progress_slots: u32,
    counter_slots: u32,
}

/// Explicit compilation task pushed onto the heap stack.
enum Task {
    Node(HirId),
    /// Emit a single instruction directly.
    Emit(Insn),
    /// Patch a placeholder `Jump` at `pc` to jump to current `insns.len()`.
    PatchJumpHere(usize),
    /// Patch a `Split` instruction's `first` field at `pc` to current `insns.len()`.
    PatchSplitFirstHere(usize),
    /// Patch a `Split` instruction's `second` field at `pc` to current `insns.len()`.
    PatchSplitSecondHere(usize),
    /// Patch a `LookaroundStart`'s `after` field at `pc` to current `insns.len()`.
    PatchLookaroundAfterHere(usize),
    /// Patch a `ScanSubStart`'s `after` field at `pc` to current `insns.len()`.
    PatchScanSubAfterHere(usize),
    /// Patch conditional `yes_pc` field to current `insns.len()`.
    PatchCondYesHere(usize),
    /// Patch conditional `no_pc` field to current `insns.len()`.
    PatchCondNoHere(usize),
    /// Emit `Jump(after)` after a conditional's yes-branch, then emit `no_branch` and patch `Jump`.
    CondAfterYes {
        cond_pc: usize,
        no_branch: HirId,
    },
    /// Compile a bounded/unbounded repeat starting at current `insns.len()`.
    RepeatStart {
        child: HirId,
        min: u32,
        max: Option<u32>,
        mode: RepeatMode,
    },
    /// Compile an alternation branch, optionally preceded by a per-branch `StepBack`.
    AltNext {
        branches: Vec<HirId>,
        step_backs: Option<Vec<(u16, u16)>>,
        idx: usize,
        end_jumps: Vec<usize>,
    },
    /// Emit a jump to end after a branch, then patch the previous split and advance to `next_idx`.
    AltFinishBranch {
        branches: Vec<HirId>,
        step_backs: Option<Vec<(u16, u16)>>,
        next_idx: usize,
        prev_split_pc: usize,
        end_jumps: Vec<usize>,
    },
    /// Compile a lookbehind body (preserving per-branch `StepBack` for top-level alternations).
    LookbehindBody {
        body: HirId,
        fallback_bounds: (u16, u16),
    },
    /// Record `loop_pc = current pc` and schedule the rest of a loop.
    StarLoop {
        child: HirId,
        greedy: bool,
    },
    PlusLoop {
        child: HirId,
        greedy: bool,
    },
    PlusLoopTail {
        body_pc: u32,
        greedy: bool,
        progress_check_pc: Option<usize>,
    },
    CountedMandatoryLoop {
        child: HirId,
        min: u32,
    },
    CountedOptionalLoop {
        child: HirId,
        extra: u32,
        greedy: bool,
    },
    EmitBackJump {
        target_pc: u32,
        patch_after_pc: usize,
        progress_check_pc: Option<usize>,
        is_counter_opt: bool,
    },
    EmitMandCounterTail {
        slot: u32,
        target_count: u32,
        loop_pc: u32,
    },
    /// Emit a `CheckProgressOrExit` placeholder and record its PC into a shared slot?
    /// Simpler: emit `CheckProgressOrExit` with a known exit placeholder patched right after!
    EmitProgressCheck {
        slot: u32,
        patch_list_pc: usize,
    },
}

impl<'a> Compiler<'a> {
    #[inline]
    fn here(&self) -> u32 {
        self.insns.len() as u32
    }

    #[inline]
    fn emit(&mut self, insn: Insn) -> usize {
        let pc = self.insns.len();
        self.insns.push(insn);
        pc
    }

    fn alloc_progress_slot(&mut self) -> u32 {
        let s = self.progress_slots;
        self.progress_slots += 1;
        s
    }

    fn alloc_counter_slot(&mut self) -> u32 {
        let s = self.counter_slots;
        self.counter_slots += 1;
        s
    }

    fn compile_root(&mut self, root: HirId) {
        let mut stack: Vec<Task> = vec![Task::Node(root)];

        while let Some(task) = stack.pop() {
            match task {
                Task::Emit(insn) => {
                    self.emit(insn);
                }
                Task::PatchJumpHere(pc) => {
                    let target = self.here();
                    if let Insn::Jump(ref mut dst) = self.insns[pc] {
                        *dst = target;
                    }
                }
                Task::PatchSplitFirstHere(pc) => {
                    let target = self.here();
                    if let Insn::Split { ref mut first, .. } = self.insns[pc] {
                        *first = target;
                    }
                }
                Task::PatchSplitSecondHere(pc) => {
                    let target = self.here();
                    if let Insn::Split { ref mut second, .. } = self.insns[pc] {
                        *second = target;
                    }
                }
                Task::PatchLookaroundAfterHere(pc) => {
                    let target = self.here();
                    if let Insn::LookaroundStart { ref mut after, .. } = self.insns[pc] {
                        *after = target;
                    }
                }
                Task::PatchScanSubAfterHere(pc) => {
                    let target = self.here();
                    if let Insn::ScanSubStart { ref mut after, .. } = self.insns[pc] {
                        *after = target;
                    }
                }
                Task::PatchCondYesHere(pc) => {
                    let target = self.here();
                    match self.insns[pc] {
                        Insn::CondGroup { ref mut yes_pc, .. }
                        | Insn::CondNamed { ref mut yes_pc, .. }
                        | Insn::CondInRecursion { ref mut yes_pc, .. }
                        | Insn::CondInRecursionNamed { ref mut yes_pc, .. }
                        | Insn::CondAssertStart { ref mut yes_pc, .. } => *yes_pc = target,
                        _ => {}
                    }
                }
                Task::PatchCondNoHere(pc) => {
                    let target = self.here();
                    match self.insns[pc] {
                        Insn::CondGroup { ref mut no_pc, .. }
                        | Insn::CondNamed { ref mut no_pc, .. }
                        | Insn::CondInRecursion { ref mut no_pc, .. }
                        | Insn::CondInRecursionNamed { ref mut no_pc, .. }
                        | Insn::CondAssertStart { ref mut no_pc, .. } => *no_pc = target,
                        _ => {}
                    }
                }
                Task::CondAfterYes { cond_pc, no_branch } => {
                    let jmp_pc = self.emit(Insn::Jump(0));
                    let no_target = self.here();
                    match self.insns[cond_pc] {
                        Insn::CondGroup { ref mut no_pc, .. }
                        | Insn::CondNamed { ref mut no_pc, .. }
                        | Insn::CondInRecursion { ref mut no_pc, .. }
                        | Insn::CondInRecursionNamed { ref mut no_pc, .. }
                        | Insn::CondAssertStart { ref mut no_pc, .. } => *no_pc = no_target,
                        _ => {}
                    }
                    stack.push(Task::PatchJumpHere(jmp_pc));
                    stack.push(Task::Node(no_branch));
                }
                Task::EmitProgressCheck {
                    slot,
                    patch_list_pc,
                } => {
                    let check_pc = self.emit(Insn::CheckProgressOrExit { slot, exit_pc: 0 });
                    // Store `check_pc` inside the pending `EmitBackJump` or `PlusLoopTail` on the stack!
                    for t in stack.iter_mut().rev() {
                        match t {
                            Task::EmitBackJump {
                                progress_check_pc,
                                patch_after_pc,
                                ..
                            } if *patch_after_pc == patch_list_pc => {
                                *progress_check_pc = Some(check_pc);
                                break;
                            }
                            Task::PlusLoopTail {
                                progress_check_pc,
                                body_pc,
                                ..
                            } if *body_pc as usize == patch_list_pc => {
                                *progress_check_pc = Some(check_pc);
                                break;
                            }
                            _ => {}
                        }
                    }
                }
                Task::Node(id) => {
                    self.compile_node(id, &mut stack);
                }
                Task::AltNext {
                    branches,
                    step_backs,
                    idx,
                    end_jumps,
                } => {
                    if idx + 1 == branches.len() {
                        for jpc in end_jumps {
                            stack.push(Task::PatchJumpHere(jpc));
                        }
                        if let Some(ref sbs) = step_backs {
                            let (mn, mx) = sbs[idx];
                            self.emit(Insn::StepBack {
                                min_chars: mn,
                                max_chars: mx,
                            });
                        }
                        stack.push(Task::Node(branches[idx]));
                    } else {
                        let split_pc = self.emit(Insn::AltSplit {
                            first: self.here() + 1,
                            second: 0,
                        });
                        if let Some(ref sbs) = step_backs {
                            let (mn, mx) = sbs[idx];
                            self.emit(Insn::StepBack {
                                min_chars: mn,
                                max_chars: mx,
                            });
                        }
                        stack.push(Task::AltFinishBranch {
                            branches: branches.clone(),
                            step_backs,
                            next_idx: idx + 1,
                            prev_split_pc: split_pc,
                            end_jumps,
                        });
                        stack.push(Task::Node(branches[idx]));
                    }
                }
                Task::AltFinishBranch {
                    branches,
                    step_backs,
                    next_idx,
                    prev_split_pc,
                    mut end_jumps,
                } => {
                    if self.has_then {
                        self.emit(Insn::AltEnd);
                    }
                    let jmp_pc = self.emit(Insn::Jump(0));
                    end_jumps.push(jmp_pc);
                    let next_pc = self.here();
                    if let Insn::AltSplit { ref mut second, .. } = self.insns[prev_split_pc] {
                        *second = next_pc;
                    }
                    stack.push(Task::AltNext {
                        branches,
                        step_backs,
                        idx: next_idx,
                        end_jumps,
                    });
                }
                Task::LookbehindBody {
                    body,
                    fallback_bounds,
                } => {
                    if let HirNode::Alt(branches) = self.arena.get(body)
                        && branches.len() > 1
                    {
                        let sbs: Vec<(u16, u16)> = branches
                            .iter()
                            .map(|&b| self.char_bounds[b.0 as usize].unwrap_or(fallback_bounds))
                            .collect();
                        stack.push(Task::AltNext {
                            branches: branches.clone(),
                            step_backs: Some(sbs),
                            idx: 0,
                            end_jumps: Vec::new(),
                        });
                        continue;
                    }
                    self.emit(Insn::StepBack {
                        min_chars: fallback_bounds.0,
                        max_chars: fallback_bounds.1,
                    });
                    stack.push(Task::Node(body));
                }
                Task::RepeatStart {
                    child,
                    min,
                    max,
                    mode,
                } => {
                    self.schedule_repeat(child, min, max, mode, &mut stack);
                }
                Task::StarLoop { child, greedy } => {
                    let loop_pc = self.here();
                    let body_pc = loop_pc + 1;
                    let split_pc = self.emit(if greedy {
                        Insn::Split {
                            first: body_pc,
                            second: 0,
                        }
                    } else {
                        Insn::Split {
                            first: 0,
                            second: body_pc,
                        }
                    });
                    let child_nullable = self.nullable[child.0 as usize];
                    stack.push(Task::EmitBackJump {
                        target_pc: loop_pc,
                        patch_after_pc: split_pc,
                        progress_check_pc: None,
                        is_counter_opt: false,
                    });
                    if child_nullable {
                        let slot = self.alloc_progress_slot();
                        self.emit(Insn::SaveProgress { slot });
                        stack.push(Task::EmitProgressCheck {
                            slot,
                            patch_list_pc: split_pc,
                        });
                    }
                    stack.push(Task::Node(child));
                }
                Task::PlusLoop { child, greedy } => {
                    let body_pc = self.here();
                    let child_nullable = self.nullable[child.0 as usize];
                    stack.push(Task::PlusLoopTail {
                        body_pc,
                        greedy,
                        progress_check_pc: None,
                    });
                    if child_nullable {
                        let slot = self.alloc_progress_slot();
                        self.emit(Insn::SaveProgress { slot });
                        stack.push(Task::EmitProgressCheck {
                            slot,
                            patch_list_pc: body_pc as usize,
                        });
                    }
                    stack.push(Task::Node(child));
                }
                Task::PlusLoopTail {
                    body_pc,
                    greedy,
                    progress_check_pc,
                } => {
                    let after_pc = self.here() + 1;
                    self.emit(if greedy {
                        Insn::Split {
                            first: body_pc,
                            second: after_pc,
                        }
                    } else {
                        Insn::Split {
                            first: after_pc,
                            second: body_pc,
                        }
                    });
                    if let Some(chk_pc) = progress_check_pc
                        && let Insn::CheckProgressOrExit {
                            ref mut exit_pc, ..
                        } = self.insns[chk_pc]
                    {
                        *exit_pc = after_pc;
                    }
                }
                Task::CountedMandatoryLoop { child, min } => {
                    let slot = self.alloc_counter_slot();
                    self.emit(Insn::CounterInit { slot });
                    let loop_pc = self.here();
                    stack.push(Task::EmitMandCounterTail {
                        slot,
                        target_count: min,
                        loop_pc,
                    });
                    stack.push(Task::Node(child));
                }
                Task::EmitMandCounterTail {
                    slot,
                    target_count,
                    loop_pc,
                } => {
                    self.emit(Insn::CounterIncLtJump {
                        slot,
                        target_count,
                        loop_pc,
                    });
                }
                Task::CountedOptionalLoop {
                    child,
                    extra,
                    greedy,
                } => {
                    let slot = self.alloc_counter_slot();
                    self.emit(Insn::CounterInit { slot });
                    let opt_pc = self.here();
                    let body_pc = opt_pc + 1;
                    let opt_insn_pc = self.emit(Insn::CounterOptSplit {
                        slot,
                        max_extra: extra,
                        body_pc,
                        after_pc: 0,
                        greedy,
                    });
                    let child_nullable = self.nullable[child.0 as usize];
                    stack.push(Task::EmitBackJump {
                        target_pc: opt_pc,
                        patch_after_pc: opt_insn_pc,
                        progress_check_pc: None,
                        is_counter_opt: true,
                    });
                    if child_nullable {
                        let pslot = self.alloc_progress_slot();
                        self.emit(Insn::SaveProgress { slot: pslot });
                        stack.push(Task::EmitProgressCheck {
                            slot: pslot,
                            patch_list_pc: opt_insn_pc,
                        });
                    }
                    stack.push(Task::Node(child));
                }
                Task::EmitBackJump {
                    target_pc,
                    patch_after_pc,
                    progress_check_pc,
                    is_counter_opt,
                } => {
                    self.emit(Insn::Jump(target_pc));
                    let after_pc = self.here();
                    if is_counter_opt {
                        if let Insn::CounterOptSplit {
                            after_pc: ref mut dst,
                            ..
                        } = self.insns[patch_after_pc]
                        {
                            *dst = after_pc;
                        }
                    } else if let Insn::Split {
                        ref mut first,
                        ref mut second,
                    } = self.insns[patch_after_pc]
                    {
                        if *second == 0 {
                            *second = after_pc;
                        } else if *first == 0 {
                            *first = after_pc;
                        }
                    }
                    if let Some(chk_pc) = progress_check_pc
                        && let Insn::CheckProgressOrExit {
                            ref mut exit_pc, ..
                        } = self.insns[chk_pc]
                    {
                        *exit_pc = after_pc;
                    }
                }
            }
        }
    }

    fn compile_node(&mut self, id: HirId, stack: &mut Vec<Task>) {
        match self.arena.get(id) {
            HirNode::Empty => {}
            HirNode::Char {
                cp,
                caseless,
                restrict,
                turkish,
            } => {
                if !caseless {
                    let offset = self.literals.len() as u32;
                    push_encoded_cp(&mut self.literals, *cp, self.utf);
                    let len = self.literals.len() as u32 - offset;
                    self.emit(Insn::LiteralBytes { offset, len });
                } else {
                    self.emit(Insn::LiteralChar {
                        cp: *cp,
                        caseless: true,
                        restrict: *restrict,
                        turkish: *turkish,
                    });
                }
            }
            HirNode::Dot { dotall } => {
                self.emit(Insn::Dot { dotall: *dotall });
            }
            HirNode::NotNewline => {
                self.emit(Insn::NotNewline);
            }
            HirNode::AnyByte => {
                self.emit(Insn::AnyByte);
            }
            HirNode::AnyNewline => {
                self.emit(Insn::AnyNewline);
            }
            HirNode::ExtGrapheme => {
                self.emit(Insn::ExtGrapheme);
            }
            HirNode::KeepStart => {
                self.emit(Insn::KeepStart);
            }
            HirNode::Anchor(kind) => {
                self.emit(Insn::Anchor(*kind));
            }
            HirNode::Class(cls) => {
                self.compile_class(cls);
            }
            HirNode::ExtClass(ast_ops) => {
                let mut ops = Vec::with_capacity(ast_ops.len());
                for op in ast_ops {
                    match op {
                        ExtClassAstOp::Atom(cls) => {
                            let x_idx = self.build_xclass(cls);
                            ops.push(ExtClassOp::AtomXClass(x_idx));
                        }
                        ExtClassAstOp::Not => ops.push(ExtClassOp::Not),
                        ExtClassAstOp::And => ops.push(ExtClassOp::And),
                        ExtClassAstOp::Or => ops.push(ExtClassOp::Or),
                        ExtClassAstOp::Sub => ops.push(ExtClassOp::Sub),
                        ExtClassAstOp::Xor => ops.push(ExtClassOp::Xor),
                    }
                }
                let idx = self.ext_classes.len() as u32;
                self.ext_classes.push(ExtClass { ops });
                self.emit(Insn::ExtClass { idx });
            }
            HirNode::Recurse { target, .. } => {
                let group = match target {
                    RecurseTarget::Whole => 0,
                    RecurseTarget::Group(g) => *g,
                    RecurseTarget::Named(_) => {
                        unreachable!("named recursion resolved during parsing")
                    }
                };
                self.emit(Insn::Call { group });
            }
            HirNode::Verb { kind, arg } => {
                let interned = arg.as_ref().map(|bytes| self.intern_mark(bytes));
                let (op, mark) = match *kind {
                    VerbKind::Accept => (VerbOp::Accept, interned),
                    VerbKind::Fail => (VerbOp::Fail, interned),
                    VerbKind::Mark => {
                        let id = interned.expect("MARK always has name");
                        (VerbOp::Mark(id), Some(id))
                    }
                    VerbKind::Prune => (VerbOp::Prune, interned),
                    VerbKind::Skip => match interned {
                        Some(id) => (VerbOp::SkipMark(id), None),
                        None => (VerbOp::Skip, None),
                    },
                    VerbKind::Then => (VerbOp::Then, interned),
                    VerbKind::Commit => (VerbOp::Commit, interned),
                };
                self.emit(Insn::Verb { op, mark });
            }
            HirNode::BackrefNum {
                group,
                caseless,
                restrict,
                turkish,
                ..
            } => {
                self.emit(Insn::Backref {
                    group: *group,
                    caseless: *caseless,
                    restrict: *restrict,
                    turkish: *turkish,
                });
            }
            HirNode::BackrefNameId {
                name_id,
                caseless,
                restrict,
                turkish,
            } => {
                self.emit(Insn::BackrefNamed {
                    name_id: *name_id,
                    caseless: *caseless,
                    restrict: *restrict,
                    turkish: *turkish,
                });
            }
            HirNode::BackrefName { .. } => {
                unreachable!("named backrefs resolved during parsing");
            }
            HirNode::Concat(items) => {
                // Coalesce consecutive case-sensitive literal chars into single `LiteralBytes`!
                // We build tasks forward, then push in reverse onto `stack`.
                let mut tasks: Vec<Task> = Vec::with_capacity(items.len());
                let mut i = 0;
                while i < items.len() {
                    if let HirNode::Char {
                        cp,
                        caseless: false,
                        ..
                    } = self.arena.get(items[i])
                    {
                        let offset = self.literals.len() as u32;
                        push_encoded_cp(&mut self.literals, *cp, self.utf);
                        i += 1;
                        while i < items.len() {
                            if let HirNode::Char {
                                cp: cp2,
                                caseless: false,
                                ..
                            } = self.arena.get(items[i])
                            {
                                push_encoded_cp(&mut self.literals, *cp2, self.utf);
                                i += 1;
                            } else {
                                break;
                            }
                        }
                        let len = self.literals.len() as u32 - offset;
                        tasks.push(Task::Emit(Insn::LiteralBytes { offset, len }));
                    } else {
                        tasks.push(Task::Node(items[i]));
                        i += 1;
                    }
                }
                for t in tasks.into_iter().rev() {
                    stack.push(t);
                }
            }
            HirNode::Alt(branches) => {
                if branches.is_empty() {
                    return;
                }
                if branches.len() == 1 {
                    stack.push(Task::Node(branches[0]));
                    return;
                }
                stack.push(Task::AltNext {
                    branches: branches.clone(),
                    step_backs: None,
                    idx: 0,
                    end_jumps: Vec::new(),
                });
            }
            HirNode::Group {
                kind,
                body,
                lookbehind_bounds,
            } => match kind {
                GroupKind::NonCapture | GroupKind::BranchReset => {
                    stack.push(Task::Node(*body));
                }
                GroupKind::Capture(num) => {
                    let num = *num;
                    let entry_pc = self.here();
                    if !self.group_entry_seen[num as usize] {
                        self.group_entry_pcs[num as usize] = entry_pc;
                        self.group_entry_seen[num as usize] = true;
                    }
                    self.emit(Insn::SaveStart(num));
                    stack.push(Task::Emit(Insn::GroupReturn(num)));
                    stack.push(Task::Emit(Insn::SaveEnd(num)));
                    stack.push(Task::Node(*body));
                }
                GroupKind::Atomic => {
                    self.emit(Insn::AtomicStart);
                    stack.push(Task::Emit(Insn::AtomicEnd));
                    stack.push(Task::Node(*body));
                }
                GroupKind::Lookahead { positive, atomic } => {
                    let start_pc = self.emit(Insn::LookaroundStart {
                        positive: *positive,
                        behind: false,
                        atomic: *atomic,
                        after: 0,
                    });
                    stack.push(Task::PatchLookaroundAfterHere(start_pc));
                    stack.push(Task::Emit(Insn::LookaroundEnd));
                    stack.push(Task::Node(*body));
                }
                GroupKind::Lookbehind { positive, atomic } => {
                    let bounds = lookbehind_bounds.unwrap_or((0, 0));
                    let start_pc = self.emit(Insn::LookaroundStart {
                        positive: *positive,
                        behind: true,
                        atomic: *atomic,
                        after: 0,
                    });
                    stack.push(Task::PatchLookaroundAfterHere(start_pc));
                    stack.push(Task::Emit(Insn::LookaroundEnd));
                    stack.push(Task::LookbehindBody {
                        body: *body,
                        fallback_bounds: bounds,
                    });
                }
                GroupKind::ScriptRun { atomic } => {
                    let slot = self.alloc_progress_slot();
                    if *atomic {
                        self.emit(Insn::AtomicStart);
                        self.emit(Insn::SaveProgress { slot });
                        stack.push(Task::Emit(Insn::CheckScriptRun { start_slot: slot }));
                        stack.push(Task::Emit(Insn::AtomicEnd));
                    } else {
                        self.emit(Insn::SaveProgress { slot });
                        stack.push(Task::Emit(Insn::CheckScriptRun { start_slot: slot }));
                    }
                    stack.push(Task::Node(*body));
                }
                GroupKind::Define => {
                    let jmp_pc = self.emit(Insn::Jump(0));
                    stack.push(Task::PatchJumpHere(jmp_pc));
                    stack.push(Task::Node(*body));
                }
                GroupKind::ScanSubstring { resolved, .. } => {
                    let list_id = self.scan_lists.len() as u32;
                    self.scan_lists.push(resolved.clone());
                    let start_pc = self.emit(Insn::ScanSubStart { list_id, after: 0 });
                    stack.push(Task::PatchScanSubAfterHere(start_pc));
                    stack.push(Task::Emit(Insn::ScanSubEnd));
                    stack.push(Task::Node(*body));
                }
            },
            HirNode::Repeat {
                child,
                min,
                max,
                mode,
            } => {
                stack.push(Task::RepeatStart {
                    child: *child,
                    min: *min,
                    max: *max,
                    mode: *mode,
                });
            }
            HirNode::Conditional {
                cond,
                yes_branch,
                no_branch,
            } => {
                self.compile_conditional(cond, *yes_branch, *no_branch, stack);
            }
        }
    }

    fn schedule_repeat(
        &mut self,
        child: HirId,
        min: u32,
        max: Option<u32>,
        mode: RepeatMode,
        stack: &mut Vec<Task>,
    ) {
        if max == Some(0) {
            // Still compile `child` behind a skip `Jump` so subroutine calls
            // like `(?1)(?:(b)){0}` can invoke capturing groups defined inside `{0}`.
            let jmp_pc = self.emit(Insn::Jump(0));
            stack.push(Task::PatchJumpHere(jmp_pc));
            stack.push(Task::Node(child));
            return;
        }
        if min == 1 && max == Some(1) {
            if mode == RepeatMode::Possessive {
                self.emit(Insn::AtomicStart);
                stack.push(Task::Emit(Insn::AtomicEnd));
            }
            stack.push(Task::Node(child));
            return;
        }

        // Fast single-atom repeat instructions (`RepeatByte`, `RepeatBitset`) for O(1)
        // backtrack frames while maintaining exact `work_budget` preemption per byte.
        match self.arena.get(child) {
            HirNode::Char {
                cp,
                caseless: false,
                ..
            } if !self.utf || *cp < 128 => {
                self.emit(Insn::RepeatByte {
                    byte: (*cp & 0xFF) as u8,
                    min,
                    max,
                    mode,
                });
                return;
            }
            HirNode::Class(cls) => {
                if let Some(bs_idx) = self.try_compile_pure_bitset(cls) {
                    self.emit(Insn::RepeatBitset {
                        idx: bs_idx,
                        min,
                        max,
                        mode,
                    });
                    return;
                }
            }
            HirNode::BackrefNum {
                group,
                caseless: false,
                ..
            } if matches!(mode, RepeatMode::Greedy | RepeatMode::Possessive) => {
                self.emit(Insn::RepeatBackRef {
                    group: *group,
                    min,
                    max,
                    mode,
                });
                return;
            }
            _ => {}
        }

        // Possessive quantifiers wrap the equivalent greedy repeat in `AtomicStart`..`AtomicEnd`.
        if mode == RepeatMode::Possessive {
            self.emit(Insn::AtomicStart);
            stack.push(Task::Emit(Insn::AtomicEnd));
            self.schedule_repeat(child, min, max, RepeatMode::Greedy, stack);
            return;
        }

        let greedy = mode == RepeatMode::Greedy;

        match (min, max) {
            (0, Some(1)) => {
                let body_pc = self.here() + 1;
                let split_pc = self.emit(if greedy {
                    Insn::Split {
                        first: body_pc,
                        second: 0,
                    }
                } else {
                    Insn::Split {
                        first: 0,
                        second: body_pc,
                    }
                });
                if greedy {
                    stack.push(Task::PatchSplitSecondHere(split_pc));
                } else {
                    stack.push(Task::PatchSplitFirstHere(split_pc));
                }
                stack.push(Task::Node(child));
            }
            (0, None) => {
                stack.push(Task::StarLoop { child, greedy });
            }
            (1, None) => {
                stack.push(Task::PlusLoop { child, greedy });
            }
            (m, None) => {
                // `m >= 2` mandatory iterations followed by `*` / `*?`.
                stack.push(Task::StarLoop { child, greedy });
                stack.push(Task::CountedMandatoryLoop { child, min: m });
            }
            (0, Some(mx)) => {
                stack.push(Task::CountedOptionalLoop {
                    child,
                    extra: mx,
                    greedy,
                });
            }
            (m, Some(mx)) if m == mx => {
                stack.push(Task::CountedMandatoryLoop { child, min: m });
            }
            (m, Some(mx)) => {
                let extra = mx - m;
                stack.push(Task::CountedOptionalLoop {
                    child,
                    extra,
                    greedy,
                });
                if m == 1 {
                    stack.push(Task::Node(child));
                } else {
                    stack.push(Task::CountedMandatoryLoop { child, min: m });
                }
            }
        }
    }

    fn compile_conditional(
        &mut self,
        cond: &CondKind,
        yes_branch: HirId,
        no_branch: Option<HirId>,
        stack: &mut Vec<Task>,
    ) {
        match cond {
            CondKind::GroupSet(group) => {
                let cond_pc = self.emit(Insn::CondGroup {
                    group: *group,
                    yes_pc: 0,
                    no_pc: 0,
                });
                self.schedule_cond_branches(cond_pc, yes_branch, no_branch, stack);
            }
            CondKind::NamedGroupId(name_id) => {
                let cond_pc = self.emit(Insn::CondNamed {
                    name_id: *name_id,
                    yes_pc: 0,
                    no_pc: 0,
                });
                self.schedule_cond_branches(cond_pc, yes_branch, no_branch, stack);
            }
            CondKind::NamedGroupSet { .. } | CondKind::InRecursionNamed { .. } => {
                unreachable!("named conditional resolved during parsing");
            }
            CondKind::InRecursion(group) => {
                let cond_pc = self.emit(Insn::CondInRecursion {
                    group: *group,
                    yes_pc: 0,
                    no_pc: 0,
                });
                self.schedule_cond_branches(cond_pc, yes_branch, no_branch, stack);
            }
            CondKind::InRecursionNameId(name_id) => {
                let cond_pc = self.emit(Insn::CondInRecursionNamed {
                    name_id: *name_id,
                    yes_pc: 0,
                    no_pc: 0,
                });
                self.schedule_cond_branches(cond_pc, yes_branch, no_branch, stack);
            }
            CondKind::Always(val) => {
                if *val {
                    stack.push(Task::Node(yes_branch));
                } else if let Some(nb) = no_branch {
                    stack.push(Task::Node(nb));
                }
            }
            CondKind::Assertion(assert_id) => {
                let HirNode::Group {
                    kind,
                    body,
                    lookbehind_bounds,
                } = self.arena.get(*assert_id)
                else {
                    unreachable!("conditional assertion must be a lookaround group");
                };
                let (positive, behind, atomic) = match *kind {
                    GroupKind::Lookahead { positive, atomic } => (positive, false, atomic),
                    GroupKind::Lookbehind { positive, atomic } => (positive, true, atomic),
                    _ => unreachable!("conditional assertion must be lookahead or lookbehind"),
                };
                let cond_pc = self.emit(Insn::CondAssertStart {
                    positive,
                    behind,
                    atomic,
                    yes_pc: 0,
                    no_pc: 0,
                });
                // Schedule yes/no branches AFTER the assertion body + `LookaroundEnd`!
                self.schedule_cond_branches(cond_pc, yes_branch, no_branch, stack);
                stack.push(Task::Emit(Insn::LookaroundEnd));
                if behind {
                    let bounds = lookbehind_bounds.unwrap_or((0, 0));
                    stack.push(Task::LookbehindBody {
                        body: *body,
                        fallback_bounds: bounds,
                    });
                } else {
                    stack.push(Task::Node(*body));
                }
            }
        }
    }

    fn schedule_cond_branches(
        &mut self,
        cond_pc: usize,
        yes_branch: HirId,
        no_branch: Option<HirId>,
        stack: &mut Vec<Task>,
    ) {
        if let Some(nb) = no_branch {
            stack.push(Task::CondAfterYes {
                cond_pc,
                no_branch: nb,
            });
            stack.push(Task::Node(yes_branch));
            stack.push(Task::PatchCondYesHere(cond_pc));
        } else {
            stack.push(Task::PatchCondNoHere(cond_pc));
            stack.push(Task::Node(yes_branch));
            stack.push(Task::PatchCondYesHere(cond_pc));
        }
    }

    fn intern_mark(&mut self, bytes: &[u8]) -> u32 {
        if let Some(&id) = self.mark_intern.get(bytes) {
            return id;
        }
        let id = self.marks.len() as u32;
        self.marks.push(bytes.to_vec());
        self.mark_intern.insert(bytes.to_vec(), id);
        id
    }

    fn build_xclass(&mut self, cls: &CharClass) -> u32 {
        let (low, ranges, props) = build_class_parts(cls);
        let idx = self.xclasses.len() as u32;
        self.xclasses.push(XClass {
            negated: cls.negated,
            low_bitmap: low,
            ranges,
            props,
            caseless: cls.caseless,
            restrict: cls.restrict,
            turkish: cls.turkish,
            utf: cls.utf,
        });
        idx
    }

    fn try_compile_pure_bitset(&mut self, cls: &CharClass) -> Option<u32> {
        let (mut low, ranges, props) = build_class_parts(cls);
        if !cls.utf && props.is_empty() {
            if cls.negated {
                low.invert();
            }
            let idx = self.bitsets.len() as u32;
            self.bitsets.push(low);
            return Some(idx);
        }
        if cls.utf
            && !cls.negated
            && ranges.is_empty()
            && props.is_empty()
            && low.words[2] == 0
            && low.words[3] == 0
        {
            let idx = self.bitsets.len() as u32;
            self.bitsets.push(low);
            return Some(idx);
        }
        None
    }

    fn compile_class(&mut self, cls: &CharClass) {
        let (mut low, ranges, props) = build_class_parts(cls);

        // Non-UTF mode with no Unicode properties: always a single 256-bit `Bitset`!
        if !cls.utf && props.is_empty() {
            if cls.negated {
                low.invert();
            }
            let idx = self.bitsets.len() as u32;
            self.bitsets.push(low);
            self.emit(Insn::Bitset { idx });
            return;
        }

        // UTF mode fast path: positive pure-ASCII class (no bits >= 128, no ranges, no props).
        if cls.utf
            && !cls.negated
            && ranges.is_empty()
            && props.is_empty()
            && low.words[2] == 0
            && low.words[3] == 0
        {
            let idx = self.bitsets.len() as u32;
            self.bitsets.push(low);
            self.emit(Insn::Bitset { idx });
            return;
        }

        let idx = self.xclasses.len() as u32;
        self.xclasses.push(XClass {
            negated: cls.negated,
            low_bitmap: low,
            ranges,
            props,
            caseless: cls.caseless,
            restrict: cls.restrict,
            turkish: cls.turkish,
            utf: cls.utf,
        });
        self.emit(Insn::XClass { idx });
    }
}

type ClassParts = (BitSet, Vec<(u32, u32)>, Vec<(UnicodeProperty, bool)>);

fn build_class_parts(cls: &CharClass) -> ClassParts {
    let mut low = BitSet::default();
    let mut ranges: Vec<(u32, u32)> = Vec::new();
    let mut props: Vec<(UnicodeProperty, bool)> = Vec::new();

    for &item in &cls.items {
        match item {
            ClassItem::Single(cp) => {
                if cls.caseless {
                    let mut eqs = Vec::with_capacity(4);
                    ucd::caseless_equivalents(cp, cls.utf, cls.restrict, cls.turkish, &mut eqs);
                    for eq in eqs {
                        insert_cp(&mut low, &mut ranges, eq, cls.utf);
                    }
                } else {
                    insert_cp(&mut low, &mut ranges, cp, cls.utf);
                }
            }
            ClassItem::Range(lo, hi) => {
                let hi_clamped = if cls.utf { hi } else { hi.min(0xFF) };
                let low_hi = hi_clamped.min(255);
                if lo <= 255 {
                    for cp in lo..=low_hi {
                        low.set(cp as u8);
                        if cls.caseless {
                            let mut eqs = Vec::with_capacity(4);
                            ucd::caseless_equivalents(
                                cp,
                                cls.utf,
                                cls.restrict,
                                cls.turkish,
                                &mut eqs,
                            );
                            for eq in eqs {
                                insert_cp(&mut low, &mut ranges, eq, cls.utf);
                            }
                        }
                    }
                }
                if hi_clamped >= 256 {
                    ranges.push((lo.max(256), hi_clamped));
                }
            }
            ClassItem::Shorthand { kind, negated } => {
                compile_shorthand_into(kind, negated, cls.utf, cls.ucp, &mut low, &mut props);
            }
            ClassItem::Posix { kind, negated } => {
                compile_posix_into(kind, negated, cls.utf, cls.ucp, &mut low, &mut props);
            }
            ClassItem::Property { prop, negated } => {
                props.push((prop, negated));
            }
        }
    }

    merge_ranges(&mut ranges);
    (low, ranges, props)
}

fn push_encoded_cp(out: &mut Vec<u8>, cp: u32, utf: bool) {
    if !utf {
        out.push((cp & 0xFF) as u8);
    } else if let Some(ch) = char::from_u32(cp) {
        let mut buf = [0u8; 4];
        out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
    }
}

fn insert_cp(low: &mut BitSet, ranges: &mut Vec<(u32, u32)>, cp: u32, utf: bool) {
    if !utf {
        low.set((cp & 0xFF) as u8);
    } else if cp < 256 {
        low.set(cp as u8);
    } else {
        ranges.push((cp, cp));
    }
}

fn merge_ranges(ranges: &mut Vec<(u32, u32)>) {
    if ranges.len() <= 1 {
        return;
    }
    ranges.sort_unstable();
    let mut write = 0usize;
    for read in 1..ranges.len() {
        let (lo, hi) = ranges[read];
        if lo <= ranges[write].1.saturating_add(1) {
            ranges[write].1 = ranges[write].1.max(hi);
        } else {
            write += 1;
            ranges[write] = (lo, hi);
        }
    }
    ranges.truncate(write + 1);
}

fn compile_shorthand_into(
    kind: Shorthand,
    negated: bool,
    utf: bool,
    ucp: bool,
    low: &mut BitSet,
    props: &mut Vec<(UnicodeProperty, bool)>,
) {
    // `\h`/`\H` and `\v`/`\V` always use Unicode definitions in UTF mode.
    if utf {
        match kind {
            Shorthand::HorizSpace => {
                props.push((UnicodeProperty::HorizSpace, negated));
                return;
            }
            Shorthand::VertSpace => {
                props.push((UnicodeProperty::VertSpace, negated));
                return;
            }
            _ => {}
        }
        if ucp {
            let prop = match kind {
                Shorthand::Digit => UnicodeProperty::DigitUcp,
                Shorthand::Word => UnicodeProperty::WordUcp,
                Shorthand::Space => UnicodeProperty::SpaceUcp,
                Shorthand::HorizSpace | Shorthand::VertSpace => unreachable!(),
            };
            props.push((prop, negated));
            return;
        }
    }

    let mut tmp = BitSet::default();
    match kind {
        Shorthand::Digit => {
            for b in b'0'..=b'9' {
                tmp.set(b);
            }
        }
        Shorthand::Word => {
            for b in b'0'..=b'9' {
                tmp.set(b);
            }
            for b in b'A'..=b'Z' {
                tmp.set(b);
            }
            for b in b'a'..=b'z' {
                tmp.set(b);
            }
            tmp.set(b'_');
        }
        Shorthand::Space => {
            for b in [9u8, 10, 11, 12, 13, 32] {
                tmp.set(b);
            }
        }
        Shorthand::HorizSpace => {
            for b in [9u8, 32, 0xA0] {
                tmp.set(b);
            }
        }
        Shorthand::VertSpace => {
            for b in [10u8, 11, 12, 13, 0x85] {
                tmp.set(b);
            }
        }
    }
    if negated {
        tmp.invert();
        low.union_with(&tmp);
        if utf {
            props.push((UnicodeProperty::Ascii, true));
        }
    } else {
        low.union_with(&tmp);
    }
}

fn compile_posix_into(
    kind: PosixClass,
    negated: bool,
    utf: bool,
    ucp: bool,
    low: &mut BitSet,
    props: &mut Vec<(UnicodeProperty, bool)>,
) {
    if utf && ucp && kind != PosixClass::Ascii {
        let prop = match kind {
            PosixClass::Alnum => UnicodeProperty::PosixAlnumUcp,
            PosixClass::Alpha => UnicodeProperty::PosixAlphaUcp,
            PosixClass::Ascii => unreachable!(),
            PosixClass::Blank => UnicodeProperty::PosixBlankUcp,
            PosixClass::Cntrl => UnicodeProperty::PosixCntrlUcp,
            PosixClass::Digit => UnicodeProperty::PosixDigitUcp,
            PosixClass::Graph => UnicodeProperty::PosixGraphUcp,
            PosixClass::Lower => UnicodeProperty::PosixLowerUcp,
            PosixClass::Print => UnicodeProperty::PosixPrintUcp,
            PosixClass::Punct => UnicodeProperty::PosixPunctUcp,
            PosixClass::Space => UnicodeProperty::PosixSpaceUcp,
            PosixClass::Upper => UnicodeProperty::PosixUpperUcp,
            PosixClass::Word => UnicodeProperty::PosixWordUcp,
            PosixClass::Xdigit => UnicodeProperty::PosixXdigitUcp,
        };
        props.push((prop, negated));
        return;
    }

    let mut tmp = BitSet::default();
    for b in 0u8..=127 {
        if match_ascii_posix(kind, b) {
            tmp.set(b);
        }
    }
    if negated {
        tmp.invert();
        low.union_with(&tmp);
        if utf {
            props.push((UnicodeProperty::Ascii, true));
        }
    } else {
        low.union_with(&tmp);
    }
}

/// Iteratively compute whether each HIR node can match the empty string (`SBRA` analysis).
fn compute_nullable(arena: &HirArena, root: HirId) -> Vec<bool> {
    let n = arena.nodes.len();
    let mut nullable = vec![false; n];
    let mut stack = vec![(root, false)];

    while let Some((id, visited)) = stack.pop() {
        if !visited {
            stack.push((id, true));
            match arena.get(id) {
                HirNode::Concat(items) | HirNode::Alt(items) => {
                    for &c in items {
                        stack.push((c, false));
                    }
                }
                HirNode::Group { body, .. } => stack.push((*body, false)),
                HirNode::Repeat { child, .. } => stack.push((*child, false)),
                HirNode::Conditional {
                    yes_branch,
                    no_branch,
                    ..
                } => {
                    stack.push((*yes_branch, false));
                    if let Some(nb) = no_branch {
                        stack.push((*nb, false));
                    }
                }
                _ => {}
            }
            continue;
        }

        nullable[id.0 as usize] = match arena.get(id) {
            HirNode::Empty
            | HirNode::Anchor(_)
            | HirNode::KeepStart
            | HirNode::BackrefNum { .. }
            | HirNode::BackrefName { .. }
            | HirNode::BackrefNameId { .. }
            | HirNode::Recurse { .. }
            | HirNode::Verb { .. } => true,
            HirNode::Char { .. }
            | HirNode::Dot { .. }
            | HirNode::NotNewline
            | HirNode::AnyByte
            | HirNode::AnyNewline
            | HirNode::ExtGrapheme
            | HirNode::Class(_)
            | HirNode::ExtClass(_) => false,
            HirNode::Concat(items) => items.iter().all(|c| nullable[c.0 as usize]),
            HirNode::Alt(items) => items.iter().any(|c| nullable[c.0 as usize]),
            HirNode::Group { kind, body, .. } => match kind {
                GroupKind::Lookahead { .. }
                | GroupKind::Lookbehind { .. }
                | GroupKind::Define
                | GroupKind::ScanSubstring { .. } => true,
                _ => nullable[body.0 as usize],
            },
            HirNode::Repeat { child, min, .. } => *min == 0 || nullable[child.0 as usize],
            HirNode::Conditional {
                yes_branch,
                no_branch,
                ..
            } => {
                nullable[yes_branch.0 as usize]
                    || no_branch.is_none_or(|nb| nullable[nb.0 as usize])
            }
        };
    }
    nullable
}

/// Iteratively compute per-node `(min_chars, max_chars)` bounds (for per-branch lookbehind stepping).
fn compute_char_bounds(arena: &HirArena, root: HirId) -> Vec<Option<(u16, u16)>> {
    let n = arena.nodes.len();
    let mut order: Vec<HirId> = Vec::with_capacity(n);
    let mut stack = vec![(root, false)];
    let mut group_body: HashMap<u32, HirId> = HashMap::new();
    group_body.insert(0, root);

    while let Some((id, visited)) = stack.pop() {
        if !visited {
            stack.push((id, true));
            match arena.get(id) {
                HirNode::Concat(items) | HirNode::Alt(items) => {
                    for &c in items {
                        stack.push((c, false));
                    }
                }
                HirNode::Group { kind, body, .. } => {
                    if let GroupKind::Capture(g) = *kind {
                        group_body.entry(g).or_insert(*body);
                    }
                    stack.push((*body, false));
                }
                HirNode::Repeat { child, .. } => stack.push((*child, false)),
                HirNode::Conditional {
                    cond,
                    yes_branch,
                    no_branch,
                } => {
                    if let CondKind::Assertion(a) = cond {
                        stack.push((*a, false));
                    }
                    stack.push((*yes_branch, false));
                    if let Some(nb) = no_branch {
                        stack.push((*nb, false));
                    }
                }
                _ => {}
            }
            continue;
        }
        order.push(id);
    }

    let mut bounds: Vec<Option<(u16, u16)>> = vec![None; n];
    for _ in 0..16 {
        let mut changed = false;
        for &id in &order {
            let computed = match arena.get(id) {
                HirNode::Empty | HirNode::Anchor(_) | HirNode::KeepStart | HirNode::Verb { .. } => {
                    Some((0, 0))
                }
                HirNode::Char { .. }
                | HirNode::Dot { .. }
                | HirNode::NotNewline
                | HirNode::AnyByte
                | HirNode::Class(_)
                | HirNode::ExtClass(_) => Some((1, 1)),
                HirNode::AnyNewline => Some((1, 2)),
                HirNode::ExtGrapheme
                | HirNode::BackrefNum { .. }
                | HirNode::BackrefName { .. }
                | HirNode::BackrefNameId { .. } => None,
                HirNode::Recurse { target, .. } => {
                    let g = match target {
                        RecurseTarget::Whole => 0,
                        RecurseTarget::Group(g) => *g,
                        RecurseTarget::Named(_) => u32::MAX,
                    };
                    group_body.get(&g).and_then(|&b| bounds[b.0 as usize])
                }
                HirNode::Concat(items) => {
                    let mut mn = 0u32;
                    let mut mx = 0u32;
                    let mut ok = true;
                    for &c in items {
                        if matches!(
                            arena.get(c),
                            HirNode::Verb {
                                kind: VerbKind::Accept,
                                ..
                            }
                        ) {
                            break;
                        }
                        if let Some((a, b)) = bounds[c.0 as usize] {
                            mn = mn.saturating_add(a as u32);
                            mx = mx.saturating_add(b as u32);
                        } else {
                            ok = false;
                            break;
                        }
                    }
                    if ok && mx <= u16::MAX as u32 {
                        Some((mn as u16, mx as u16))
                    } else {
                        None
                    }
                }
                HirNode::Alt(items) => {
                    let mut mn = u16::MAX;
                    let mut mx = 0u16;
                    let mut ok = !items.is_empty();
                    for &c in items {
                        if let Some((a, b)) = bounds[c.0 as usize] {
                            mn = mn.min(a);
                            mx = mx.max(b);
                        } else {
                            ok = false;
                            break;
                        }
                    }
                    ok.then_some((mn, mx))
                }
                HirNode::Group { kind, body, .. } => match kind {
                    GroupKind::Lookahead { .. }
                    | GroupKind::Lookbehind { .. }
                    | GroupKind::Define
                    | GroupKind::ScanSubstring { .. } => Some((0, 0)),
                    _ => bounds[body.0 as usize],
                },
                HirNode::Repeat {
                    child, min, max, ..
                } => {
                    if let (Some(mx), Some((a, b))) = (*max, bounds[child.0 as usize]) {
                        let lo = (a as u32).saturating_mul(*min);
                        let hi = (b as u32).saturating_mul(mx);
                        if hi <= u16::MAX as u32 {
                            Some((lo as u16, hi as u16))
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                }
                HirNode::Conditional {
                    yes_branch,
                    no_branch,
                    ..
                } => match (
                    bounds[yes_branch.0 as usize],
                    no_branch.map_or(Some((0, 0)), |nb| bounds[nb.0 as usize]),
                ) {
                    (Some((y0, y1)), Some((n0, n1))) => Some((y0.min(n0), y1.max(n1))),
                    _ => None,
                },
            };
            if bounds[id.0 as usize] != computed {
                bounds[id.0 as usize] = computed;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    bounds
}
