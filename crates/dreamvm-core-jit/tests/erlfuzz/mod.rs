//! Deterministic Erlang AST generator and structural delta-minimizer (`erlfuzz`)
//! for 3-way differential fuzzing (`dreamvm-core-exec == dreamvm-core-jit == OTP 29.1.2`).

#![allow(dead_code)]

use std::collections::HashSet;
use std::fmt::Write as _;

/// Deterministic `SplitMix64` PRNG so every fuzz seed reproduces identically across hosts.
#[derive(Clone, Copy, Debug)]
pub struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    pub const fn new(seed: u64) -> Self {
        Self {
            state: seed.wrapping_add(0x9E37_79B9_7F4A_7C15),
        }
    }

    pub fn next_u64(&mut self) -> u64 {
        let mut z = self.state;
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub fn range_usize(&mut self, upper_exclusive: usize) -> usize {
        if upper_exclusive <= 1 {
            0
        } else {
            (self.next_u64() as usize) % upper_exclusive
        }
    }

    pub fn range_i64(&mut self, lo: i64, hi_inclusive: i64) -> i64 {
        let span = (hi_inclusive as i128 - lo as i128 + 1) as u64;
        lo.wrapping_add((self.next_u64() % span) as i64)
    }

    pub fn gen_bool(&mut self, numerator: u32, denominator: u32) -> bool {
        (self.next_u64() % u64::from(denominator)) < u64::from(numerator)
    }

    pub fn choose<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.range_usize(items.len())]
    }
}

/// Binary arithmetic, bitwise, and comparison operators in generated Erlang ASTs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Band,
    Bor,
    Bxor,
    EqExact,
    NeqExact,
    EqNum,
    NeqNum,
    Lt,
    Le,
    Gt,
    Ge,
}

impl BinOp {
    pub const fn as_erl(self) -> &'static str {
        match self {
            Self::Add => "+",
            Self::Sub => "-",
            Self::Mul => "*",
            Self::Div => "div",
            Self::Rem => "rem",
            Self::Band => "band",
            Self::Bor => "bor",
            Self::Bxor => "bxor",
            Self::EqExact => "=:=",
            Self::NeqExact => "=/=",
            Self::EqNum => "==",
            Self::NeqNum => "/=",
            Self::Lt => "<",
            Self::Le => "=<",
            Self::Gt => ">",
            Self::Ge => ">=",
        }
    }
}

/// Floating-point binary operators lowered through Cranelift XMM SSA registers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FloatOp {
    Add,
    Sub,
    Mul,
    Div,
}

impl FloatOp {
    pub const fn as_erl(self) -> &'static str {
        match self {
            Self::Add => "+",
            Self::Sub => "-",
            Self::Mul => "*",
            Self::Div => "/",
        }
    }
}

/// Unary operators and type conversions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnOp {
    Neg,
    Bnot,
    Abs,
    FloatConv,
    Trunc,
    Round,
    Floor,
    Ceil,
    Phash2,
    TermRoundtrip,
}

/// Bitstring integer segment specifiers for `BsConstruct` and `BsMatch`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BitSegSpec {
    pub width: u8,
    pub signed: bool,
    pub little: bool,
}

impl BitSegSpec {
    pub fn spec_suffix(self) -> String {
        let sign = if self.signed { "signed" } else { "unsigned" };
        let endian = if self.little { "little" } else { "big" };
        format!("{}/{sign}-{endian}-integer", self.width)
    }
}

/// Unicode bitstring encoding mode for UTF-8/16/32 segments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UtfKind {
    Utf8,
    Utf16Big,
    Utf16Little,
    Utf32Big,
    Utf32Little,
}

impl UtfKind {
    pub const fn as_erl(self) -> &'static str {
        match self {
            Self::Utf8 => "utf8",
            Self::Utf16Big => "utf16-big",
            Self::Utf16Little => "utf16-little",
            Self::Utf32Big => "utf32-big",
            Self::Utf32Little => "utf32-little",
        }
    }
}

/// Structured Erlang expression tree enabling syntax-guaranteed generation and
/// subtree-level delta minimization.
#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Int(i128),
    BigShift {
        sign: i8,
        shift: u16,
        delta: i64,
    },
    Float(f64),
    Atom(&'static str),
    Var(&'static str),
    Nil,
    EmptyBin,
    EmptyMap,
    Tuple(Vec<Expr>),
    List(Vec<Expr>),
    Bin(Box<Expr>, BinOp, Box<Expr>),
    ShiftLeft(Box<Expr>, u8),
    ShiftRight(Box<Expr>, u8),
    FloatBin(Box<Expr>, FloatOp, Box<Expr>),
    Unary(UnOp, Box<Expr>),
    LocalCall {
        func: &'static str,
        args: Vec<Expr>,
    },
    ExtCall {
        func: &'static str,
        args: Vec<Expr>,
    },
    /// Multi-segment bitstring construction followed by pattern extraction + tail slice.
    BitRoundtrip {
        seg1: BitSegSpec,
        val1: Box<Expr>,
        utf_kind: UtfKind,
        codepoint: u32,
        seg2: BitSegSpec,
        val2: Box<Expr>,
        tail_bits: u8,
        tail_val: u64,
    },
    /// `FlatMap` (`<= 32` keys) and `HAMT` (`> 32` keys) construction, exact `:=` update,
    /// `0` vs `0.0` distinct exact keys, `maps:remove/2`, and `BGetMapElements` match.
    MapExercise {
        key_count: usize,
        seed_bias: i64,
        include_zero_float_keys: bool,
        dyn_val: Box<Expr>,
    },
    /// OTP 29 EEP-79 local and cross-module native record construction, update, and field read.
    NativeRecordExercise {
        use_cross_module: bool,
        x: Box<Expr>,
        y: Box<Expr>,
    },
    /// `MakeFun3` closure with captured free variables + higher-order call.
    ClosureExercise {
        cap1: Box<Expr>,
        cap2: Box<Expr>,
        arg: Box<Expr>,
    },
    /// `try ... of ... catch Class:Reason:Stk -> ... after ... end` with side-effect verification.
    TryCatchAfter {
        body: Box<Expr>,
        after_tag: &'static str,
    },
    /// Out-of-order selective `receive` with fresh reference tags + `after 0` timeout.
    SelectiveReceive {
        payload_a: Box<Expr>,
        payload_b: Box<Expr>,
    },
    /// Compound guard dispatch testing guard failure edges (including failing `hd/1` before `tuple_size/1`).
    GuardChain {
        x: Box<Expr>,
        y: Box<Expr>,
    },
    /// Karatsuba multi-limb `BigInt` (`>= 45` 64-bit limbs) product, quotient, remainder, and `float/1`.
    KaratsubaExercise {
        limbs_bits: u16,
        tweak: Box<Expr>,
    },
}

impl Expr {
    pub fn references_callee_mod(&self) -> bool {
        match self {
            Self::ExtCall { .. } => true,
            Self::NativeRecordExercise {
                use_cross_module,
                x,
                y,
            } => *use_cross_module || x.references_callee_mod() || y.references_callee_mod(),
            Self::Tuple(xs) | Self::List(xs) | Self::LocalCall { args: xs, .. } => {
                xs.iter().any(Self::references_callee_mod)
            }
            Self::Bin(a, _, b)
            | Self::FloatBin(a, _, b)
            | Self::BitRoundtrip {
                val1: a, val2: b, ..
            }
            | Self::SelectiveReceive {
                payload_a: a,
                payload_b: b,
            }
            | Self::GuardChain { x: a, y: b } => {
                a.references_callee_mod() || b.references_callee_mod()
            }
            Self::ClosureExercise { cap1, cap2, arg } => {
                cap1.references_callee_mod()
                    || cap2.references_callee_mod()
                    || arg.references_callee_mod()
            }
            Self::ShiftLeft(a, _)
            | Self::ShiftRight(a, _)
            | Self::Unary(_, a)
            | Self::MapExercise { dyn_val: a, .. }
            | Self::TryCatchAfter { body: a, .. }
            | Self::KaratsubaExercise { tweak: a, .. } => a.references_callee_mod(),
            Self::Int(_)
            | Self::BigShift { .. }
            | Self::Float(_)
            | Self::Atom(_)
            | Self::Var(_)
            | Self::Nil
            | Self::EmptyBin
            | Self::EmptyMap => false,
        }
    }

    pub fn collect_local_calls(&self, out: &mut HashSet<&'static str>) {
        match self {
            Self::LocalCall { func, args } => {
                out.insert(*func);
                for a in args {
                    a.collect_local_calls(out);
                }
            }
            Self::GuardChain { x, y } => {
                out.insert("guard_dispatch");
                x.collect_local_calls(out);
                y.collect_local_calls(out);
            }
            Self::SelectiveReceive {
                payload_a,
                payload_b,
            } => {
                out.insert("sel_recv_run");
                payload_a.collect_local_calls(out);
                payload_b.collect_local_calls(out);
            }
            Self::Tuple(xs) | Self::List(xs) | Self::ExtCall { args: xs, .. } => {
                for a in xs {
                    a.collect_local_calls(out);
                }
            }
            Self::Bin(a, _, b)
            | Self::FloatBin(a, _, b)
            | Self::BitRoundtrip {
                val1: a, val2: b, ..
            }
            | Self::NativeRecordExercise { x: a, y: b, .. } => {
                a.collect_local_calls(out);
                b.collect_local_calls(out);
            }
            Self::ClosureExercise { cap1, cap2, arg } => {
                cap1.collect_local_calls(out);
                cap2.collect_local_calls(out);
                arg.collect_local_calls(out);
            }
            Self::ShiftLeft(a, _)
            | Self::ShiftRight(a, _)
            | Self::Unary(_, a)
            | Self::MapExercise { dyn_val: a, .. }
            | Self::TryCatchAfter { body: a, .. }
            | Self::KaratsubaExercise { tweak: a, .. } => a.collect_local_calls(out),
            Self::Int(_)
            | Self::BigShift { .. }
            | Self::Float(_)
            | Self::Atom(_)
            | Self::Var(_)
            | Self::Nil
            | Self::EmptyBin
            | Self::EmptyMap => {}
        }
    }

    pub fn render(&self, callee_mod: Option<&str>, seq: &mut usize) -> String {
        match self {
            Self::Int(n) => format!("({n})"),
            Self::BigShift { sign, shift, delta } => {
                let prefix = if *sign < 0 { "-" } else { "" };
                let d_op = if *delta >= 0 { "+" } else { "-" };
                let d_abs = delta.unsigned_abs();
                format!("({prefix}(1 bsl {shift}) {d_op} {d_abs})")
            }
            Self::Float(f) => {
                let finite = if f.is_finite() { *f } else { 1.5 };
                let mut s = format!("{finite:.6}");
                if !s.contains('.') {
                    s.push_str(".0");
                }
                format!("({s})")
            }
            Self::Atom(a) => (*a).to_owned(),
            Self::Var(v) => (*v).to_owned(),
            Self::Nil => "[]".to_owned(),
            Self::EmptyBin => "<<>>".to_owned(),
            Self::EmptyMap => "#{}".to_owned(),
            Self::Tuple(elems) => {
                let inner: Vec<String> = elems.iter().map(|e| e.render(callee_mod, seq)).collect();
                format!("{{{}}}", inner.join(", "))
            }
            Self::List(elems) => {
                let inner: Vec<String> = elems.iter().map(|e| e.render(callee_mod, seq)).collect();
                format!("[{}]", inner.join(", "))
            }
            Self::Bin(lhs, op, rhs) => {
                let l = lhs.render(callee_mod, seq);
                let r = rhs.render(callee_mod, seq);
                format!("({l} {} {r})", op.as_erl())
            }
            Self::ShiftLeft(e, bits) => {
                let inner = e.render(callee_mod, seq);
                format!("((erlang:trunc({inner})) bsl {bits})")
            }
            Self::ShiftRight(e, bits) => {
                let inner = e.render(callee_mod, seq);
                format!("((erlang:trunc({inner})) bsr {bits})")
            }
            Self::FloatBin(lhs, op, rhs) => {
                let l = lhs.render(callee_mod, seq);
                let r = rhs.render(callee_mod, seq);
                format!("((erlang:float({l})) {} (erlang:float({r})))", op.as_erl())
            }
            Self::Unary(op, inner) => {
                let x = inner.render(callee_mod, seq);
                match op {
                    UnOp::Neg => format!("(-({x}))"),
                    UnOp::Bnot => format!("(bnot {x})"),
                    UnOp::Abs => format!("erlang:abs({x})"),
                    UnOp::FloatConv => format!("erlang:float({x})"),
                    UnOp::Trunc => format!("erlang:trunc({x})"),
                    UnOp::Round => format!("erlang:round({x})"),
                    UnOp::Floor => format!("erlang:floor({x})"),
                    UnOp::Ceil => format!("erlang:ceil({x})"),
                    UnOp::Phash2 => format!("erlang:phash2({x})"),
                    UnOp::TermRoundtrip => {
                        format!("erlang:binary_to_term(erlang:term_to_binary({x}))")
                    }
                }
            }
            Self::LocalCall { func, args } => {
                let rendered: Vec<String> =
                    args.iter().map(|a| a.render(callee_mod, seq)).collect();
                format!("{func}({})", rendered.join(", "))
            }
            Self::ExtCall { func, args } => {
                let rendered: Vec<String> =
                    args.iter().map(|a| a.render(callee_mod, seq)).collect();
                if let Some(cmod) = callee_mod {
                    format!("{cmod}:{func}({})", rendered.join(", "))
                } else {
                    format!("{{{}}}", rendered.join(", "))
                }
            }
            Self::BitRoundtrip {
                seg1,
                val1,
                utf_kind,
                codepoint,
                seg2,
                val2,
                tail_bits,
                tail_val,
            } => {
                let id = next_id(seq);
                let v1 = val1.render(callee_mod, seq);
                let v2 = val2.render(callee_mod, seq);
                let s1 = seg1.spec_suffix();
                let s2 = seg2.spec_suffix();
                let uk = utf_kind.as_erl();
                let tb = (*tail_bits).clamp(1, 63);
                let mask = if tb == 64 { u64::MAX } else { (1u64 << tb) - 1 };
                let tv = tail_val & mask;
                format!(
                    "(begin \
                        V1_{id} = (case {v1} of I1_{id} when is_integer(I1_{id}) -> I1_{id}; _ -> 13 end), \
                        V2_{id} = (case {v2} of I2_{id} when is_integer(I2_{id}) -> I2_{id}; _ -> -7 end), \
                        Bs_{id} = <<V1_{id}:{s1}, {codepoint}/{uk}, V2_{id}:{s2}, {tv}:{tb}/big-unsigned-integer>>, \
                        case Bs_{id} of \
                            <<M1_{id}:{s1}, Cp_{id}/{uk}, M2_{id}:{s2}, Tail_{id}/bits>> -> \
                                {{bs_ok, M1_{id}, Cp_{id}, M2_{id}, erlang:bit_size(Bs_{id}), erlang:bit_size(Tail_{id}), Tail_{id}}}; \
                            _ -> {{bs_miss, erlang:bit_size(Bs_{id})}} \
                        end \
                    end)"
                )
            }
            Self::MapExercise {
                key_count,
                seed_bias,
                include_zero_float_keys,
                dyn_val,
            } => {
                let id = next_id(seq);
                let dv = dyn_val.render(callee_mod, seq);
                let count = (*key_count).clamp(2, 72);
                let mut pairs = Vec::with_capacity(count + 3);
                for idx in 1..=count {
                    let k = idx as i64;
                    let v = (*seed_bias).wrapping_add((idx as i64) * 3);
                    if idx % 5 == 0 {
                        pairs.push(format!("{{k, {k}}} => {v}"));
                    } else if idx % 3 == 0 {
                        pairs.push(format!("k_{k} => {v}"));
                    } else {
                        pairs.push(format!("{k} => {v}"));
                    }
                }
                let k_first = "1";
                let k_mid = format!("{}", (count / 2).max(1));
                let zero_probe = if *include_zero_float_keys {
                    format!(
                        ", Z0_{id} = #{{0 => int_zero, 0.0 => pos_fzero}}, \
                         Z1_{id} = Z0_{id}#{{-0.0 => neg_fzero}}, \
                         ZInfo_{id} = {{maps:size(Z1_{id}), maps:get(0, Z1_{id}), maps:get(0.0, Z1_{id})}}"
                    )
                } else {
                    format!(", ZInfo_{id} = no_fzero")
                };
                format!(
                    "(begin \
                        Dv_{id} = {dv}, \
                        M0_{id} = #{{{}}}, \
                        M1_{id} = M0_{id}#{{{k_first} := Dv_{id}, extra_key => {{Dv_{id}, {count}}}}}, \
                        M2_{id} = maps:remove({k_mid}, M1_{id}), \
                        Picked_{id} = case M2_{id} of \
                            #{{{k_first} := PV1_{id}, extra_key := PV2_{id}}} -> {{PV1_{id}, PV2_{id}}}; \
                            _ -> map_miss \
                        end{zero_probe}, \
                        {{maps:size(M2_{id}), Picked_{id}, ZInfo_{id}, lists:sort(maps:to_list(M2_{id}))}} \
                    end)",
                    pairs.join(", ")
                )
            }
            Self::NativeRecordExercise {
                use_cross_module,
                x,
                y,
            } => {
                let id = next_id(seq);
                let vx = x.render(callee_mod, seq);
                let vy = y.render(callee_mod, seq);
                if *use_cross_module && let Some(cmod) = callee_mod {
                    format!(
                        "(begin \
                            RL_{id} = #r_local{{a = {vx}, b = <<1, 2, 3>>}}, \
                            RL2_{id} = RL_{id}#r_local{{a = {vy}}}, \
                            RX_{id} = #{cmod}:r_vec{{x = {vx}, y = {vy}}}, \
                            RX2_{id} = RX_{id}#{cmod}:r_vec{{y = {vx}}}, \
                            {{RL2_{id}#r_local.a, RL2_{id}#r_local.b, \
                              records:is_exported(RL2_{id}), records:is_exported(RX2_{id}), \
                              records:get_field_names(RX2_{id}), \
                              RX2_{id}#{cmod}:r_vec.x, RX2_{id}#{cmod}:r_vec.y, \
                              {cmod}:ext_rec_sum(RX_{id})}} \
                        end)"
                    )
                } else {
                    format!(
                        "(begin \
                            RL_{id} = #r_local{{a = {vx}, b = <<9, 8>>}}, \
                            RL2_{id} = RL_{id}#r_local{{a = {vy}}}, \
                            {{RL_{id}#r_local.a, RL2_{id}#r_local.a, RL2_{id}#r_local.b, \
                              records:is_exported(RL2_{id}), records:get_field_names(RL2_{id})}} \
                        end)"
                    )
                }
            }
            Self::ClosureExercise { cap1, cap2, arg } => {
                let id = next_id(seq);
                let c1 = cap1.render(callee_mod, seq);
                let c2 = cap2.render(callee_mod, seq);
                let a = arg.render(callee_mod, seq);
                format!(
                    "(begin \
                        C1_{id} = {c1}, \
                        C2_{id} = {c2}, \
                        F_{id} = fun(Z_{id}, Step_{id}) -> {{Z_{id}, C1_{id}, C2_{id}, Step_{id}}} end, \
                        ExtF_{id} = fun erlang:phash2/1, \
                        R1_{id} = F_{id}({a}, 1), \
                        {{R1_{id}, ExtF_{id}(R1_{id})}} \
                    end)"
                )
            }
            Self::TryCatchAfter { body, after_tag } => {
                let id = next_id(seq);
                let b = body.render(callee_mod, seq);
                format!(
                    "(begin \
                        erlang:erase(erlfuzz_after_{id}), \
                        Out_{id} = try \
                            Val_{id} = {b}, \
                            {{ok, Val_{id}}} \
                        of \
                            Wrapped_{id} -> {{normal, Wrapped_{id}}} \
                        catch \
                            Cls_{id}:Rsn_{id}:Stk_{id} -> \
                                Top_{id} = case Stk_{id} of \
                                    [{{M_{id}, F_{id}, A_{id}, _}} | _] when is_integer(A_{id}) -> {{M_{id}, F_{id}, A_{id}}}; \
                                    [{{M_{id}, F_{id}, Args_{id}, _}} | _] when is_list(Args_{id}) -> {{M_{id}, F_{id}, length(Args_{id})}}; \
                                    _ -> empty_stk \
                                end, \
                                {{caught, Cls_{id}, Rsn_{id}, Top_{id}}} \
                        after \
                            erlang:put(erlfuzz_after_{id}, {after_tag}) \
                        end, \
                        {{Out_{id}, erlang:erase(erlfuzz_after_{id})}} \
                    end)"
                )
            }
            Self::SelectiveReceive {
                payload_a,
                payload_b,
            } => {
                let pa = payload_a.render(callee_mod, seq);
                let pb = payload_b.render(callee_mod, seq);
                format!("sel_recv_run({pa}, {pb})")
            }
            Self::GuardChain { x, y } => {
                let vx = x.render(callee_mod, seq);
                let vy = y.render(callee_mod, seq);
                format!("guard_dispatch({vx}, {vy})")
            }
            Self::KaratsubaExercise { limbs_bits, tweak } => {
                let id = next_id(seq);
                let tw = tweak.render(callee_mod, seq);
                let bits = (*limbs_bits).clamp(2600, 3200);
                format!(
                    "(begin \
                        Tw_{id} = (case {tw} of TI_{id} when is_integer(TI_{id}) -> (TI_{id} band 16#FFFF) + 3; _ -> 11 end), \
                        BigA_{id} = ((1 bsl {bits}) - Tw_{id}), \
                        BigB_{id} = ((1 bsl ({bits} + 64)) + Tw_{id} + 5), \
                        Prod_{id} = BigA_{id} * BigB_{id}, \
                        Quot_{id} = Prod_{id} div BigA_{id}, \
                        Rem_{id} = (Prod_{id} + 17) rem BigA_{id}, \
                        Dbl_{id} = erlang:float(1 bsl 200), \
                        {{Quot_{id} =:= BigB_{id}, Rem_{id}, Dbl_{id} > 1.0e50, BigA_{id} bxor BigB_{id}}} \
                    end)"
                )
            }
        }
    }
}

fn next_id(seq: &mut usize) -> usize {
    let cur = *seq;
    *seq += 1;
    cur
}

/// Top-level probe inside `entry/1`.
#[derive(Clone, Debug, PartialEq)]
pub struct FuzzProbe {
    pub id: usize,
    pub catch_exceptions: bool,
    pub expr: Expr,
}

impl FuzzProbe {
    pub fn render(&self, callee_mod: Option<&str>, seq: &mut usize) -> String {
        let inner = self.expr.render(callee_mod, seq);
        if self.catch_exceptions {
            let cid = next_id(seq);
            format!("(try {{val, {inner}}} catch C_{cid}:R_{cid} -> {{exc, C_{cid}, R_{cid}}} end)")
        } else {
            format!("{{val, {inner}}}")
        }
    }
}

/// Complete generated multi-module Erlang fuzz case.
#[derive(Clone, Debug, PartialEq)]
pub struct FuzzProgram {
    pub seed: u64,
    pub main_mod: String,
    pub callee_mod: Option<String>,
    pub arith_const_a: i64,
    pub arith_const_b: i64,
    pub probes: Vec<FuzzProbe>,
}

const I61_BOUNDARY_SHIFTS: &[(i8, u16, i64)] = &[
    (1, 59, -1),
    (-1, 59, 0),
    (1, 60, -1),  // SMALL_MAX = (1 << 60) - 1
    (-1, 60, 0),  // SMALL_MIN = -(1 << 60)
    (1, 60, 0),   // SMALL_MAX + 1 (overflows i61 into BigInt!)
    (-1, 60, -1), // SMALL_MIN - 1 (underflows i61 into BigInt!)
    (1, 60, 1),
    (-1, 60, 1),
    (1, 63, -1),
    (-1, 63, 0),
    (1, 64, 1),
    (1, 128, -5),
];

const ATOMS: &[&str] = &["ok", "err", "alpha", "beta", "gamma", "true", "false"];
const CODEPOINTS: &[u32] = &[
    0x41, 0x7F, 0x00E9, 0x03BB, 0x20AC, 0x6F22, 0x1F680, 0x10FFFD,
];

impl FuzzProgram {
    /// Deterministically generates a multi-feature 2-module Erlang fuzz program from `seed`.
    pub fn generate(seed: u64) -> Self {
        let mut rng = SplitMix64::new(seed);
        let main_mod = format!("erlfuzz_m_{seed}");
        let callee_mod = Some(format!("erlfuzz_c_{seed}"));
        let arith_const_a = rng.range_i64(-1024, 1024);
        let arith_const_b = rng.range_i64(1, 63);

        let mut probes = Vec::with_capacity(10);

        // Probe 0: i61 boundary arithmetic (`SMALL_MAX`, `SMALL_MIN`, `-SMALL_MIN`, `SMALL_MIN div -1`,
        // `abs(SMALL_MIN)`, bitwise, shifts, and `select_val` jump-table dispatch).
        let &(s1, sh1, d1) = rng.choose(I61_BOUNDARY_SHIFTS);
        let &(s2, sh2, d2) = rng.choose(I61_BOUNDARY_SHIFTS);
        let b_op1 = *rng.choose(&[
            BinOp::Add,
            BinOp::Sub,
            BinOp::Mul,
            BinOp::Div,
            BinOp::Rem,
            BinOp::Band,
            BinOp::Bor,
            BinOp::Bxor,
        ]);
        let b_op2 = *rng.choose(&[
            BinOp::Add,
            BinOp::Sub,
            BinOp::EqExact,
            BinOp::EqNum,
            BinOp::Lt,
            BinOp::Ge,
        ]);
        let small_min_expr = Expr::BigShift {
            sign: -1,
            shift: 60,
            delta: 0,
        };
        let i61_expr = Expr::Tuple(vec![
            Expr::Bin(
                Box::new(Expr::BigShift {
                    sign: s1,
                    shift: sh1,
                    delta: d1,
                }),
                b_op1,
                Box::new(Expr::LocalCall {
                    func: "non_zero_int",
                    args: vec![Expr::Var("Input")],
                }),
            ),
            Expr::Bin(
                Box::new(Expr::BigShift {
                    sign: s1,
                    shift: sh1,
                    delta: d1,
                }),
                b_op2,
                Box::new(Expr::BigShift {
                    sign: s2,
                    shift: sh2,
                    delta: d2,
                }),
            ),
            // Adversarial `SMALL_MIN` (`-(1 bsl 60)`) overflow-to-BigInt identities:
            Expr::Unary(UnOp::Neg, Box::new(small_min_expr.clone())),
            Expr::Unary(UnOp::Abs, Box::new(small_min_expr.clone())),
            Expr::Bin(
                Box::new(small_min_expr),
                BinOp::Div,
                Box::new(Expr::LocalCall {
                    func: "neg_one_id",
                    args: vec![Expr::Var("Input")],
                }),
            ),
            Expr::LocalCall {
                func: "select_jump",
                args: vec![Expr::Var("Input")],
            },
            Expr::ShiftLeft(
                Box::new(Expr::LocalCall {
                    func: "as_int",
                    args: vec![Expr::Var("Input")],
                }),
                rng.range_i64(0, 64) as u8,
            ),
            Expr::ShiftRight(
                Box::new(Expr::BigShift {
                    sign: s2,
                    shift: sh2,
                    delta: d2,
                }),
                rng.range_i64(0, 63) as u8,
            ),
        ]);
        probes.push(FuzzProbe {
            id: 0,
            catch_exceptions: true,
            expr: i61_expr,
        });

        // Probe 1: Karatsuba multi-limb BigInt (`>= 45` limbs) + `big_to_double` (`float/1`).
        probes.push(FuzzProbe {
            id: 1,
            catch_exceptions: true,
            expr: Expr::KaratsubaExercise {
                limbs_bits: rng.range_i64(2624, 3072) as u16,
                tweak: Box::new(Expr::Var("Input")),
            },
        });

        // Probe 2: Float XMM SSA chains + rounding BIFs + `0 == 0.0` vs `0 =:= 0.0`.
        let f1 = (rng.range_i64(-50_000, 50_000) as f64) / 16.0;
        let f2 = (rng.range_i64(1, 10_000) as f64) / 8.0;
        let f_op1 = *rng.choose(&[FloatOp::Add, FloatOp::Sub, FloatOp::Mul]);
        let f_op2 = *rng.choose(&[FloatOp::Add, FloatOp::Sub, FloatOp::Div]);
        let float_chain = Expr::FloatBin(
            Box::new(Expr::FloatBin(
                Box::new(Expr::LocalCall {
                    func: "as_num",
                    args: vec![Expr::Var("Input")],
                }),
                f_op1,
                Box::new(Expr::Float(f1)),
            )),
            f_op2,
            Box::new(Expr::Float(f2)),
        );
        probes.push(FuzzProbe {
            id: 2,
            catch_exceptions: true,
            expr: Expr::Tuple(vec![
                float_chain.clone(),
                Expr::Unary(UnOp::Trunc, Box::new(float_chain.clone())),
                Expr::Unary(UnOp::Round, Box::new(float_chain.clone())),
                Expr::Unary(UnOp::Floor, Box::new(float_chain.clone())),
                Expr::Unary(UnOp::Ceil, Box::new(float_chain)),
                Expr::Bin(
                    Box::new(Expr::Int(0)),
                    BinOp::EqExact,
                    Box::new(Expr::Float(0.0)),
                ),
                Expr::Bin(
                    Box::new(Expr::Int(0)),
                    BinOp::EqNum,
                    Box::new(Expr::Float(-0.0)),
                ),
            ]),
        });

        // Probe 3: Multi-segment unaligned `BsConstruct` + `BsMatch` + UTF-8/16/32 + 64-bit & tail bits.
        let w1 = rng.range_i64(1, 64) as u8;
        let w2 = rng.range_i64(1, 64) as u8;
        let utf = *rng.choose(&[
            UtfKind::Utf8,
            UtfKind::Utf16Big,
            UtfKind::Utf16Little,
            UtfKind::Utf32Big,
            UtfKind::Utf32Little,
        ]);
        let cp = *rng.choose(CODEPOINTS);
        probes.push(FuzzProbe {
            id: 3,
            catch_exceptions: true,
            expr: Expr::BitRoundtrip {
                seg1: BitSegSpec {
                    width: w1,
                    signed: rng.gen_bool(1, 2),
                    little: rng.gen_bool(1, 2),
                },
                val1: Box::new(Expr::Var("Input")),
                utf_kind: utf,
                codepoint: cp,
                seg2: BitSegSpec {
                    width: w2,
                    signed: true,
                    little: rng.gen_bool(1, 2),
                },
                val2: Box::new(Expr::Int(
                    rng.range_i64(-(1 << (w2.min(30) - 1)), (1 << (w2.min(30) - 1)) - 1) as i128,
                )),
                tail_bits: rng.range_i64(1, 23) as u8,
                tail_val: rng.next_u64(),
            },
        });

        // Probe 4: `FlatMap` (`<= 32` keys) <-> `HAMT` (`33..68` keys) + `BGetMapElements` + `0`/`0.0`.
        let key_count = if rng.gen_bool(2, 3) {
            rng.range_i64(34, 64) as usize // Crosses 32-key FlatMap -> HAMT threshold!
        } else {
            rng.range_i64(6, 32) as usize
        };
        probes.push(FuzzProbe {
            id: 4,
            catch_exceptions: true,
            expr: Expr::MapExercise {
                key_count,
                seed_bias: rng.range_i64(-500, 500),
                include_zero_float_keys: true,
                dyn_val: Box::new(Expr::Var("Input")),
            },
        });

        // Probe 5: OTP 29 local & cross-module native records (`#r_local{}`, `#Callee:r_vec{}`).
        probes.push(FuzzProbe {
            id: 5,
            catch_exceptions: true,
            expr: Expr::NativeRecordExercise {
                use_cross_module: true,
                x: Box::new(Expr::Var("Input")),
                y: Box::new(Expr::Atom(rng.choose(ATOMS))),
            },
        });

        // Probe 6: Intra-module `CallConv::Tail` `FastFunc` + cross-module `ExportIC` mutual recursion.
        let fuel = rng.range_i64(6, 22);
        probes.push(FuzzProbe {
            id: 6,
            catch_exceptions: true,
            expr: Expr::Tuple(vec![
                Expr::LocalCall {
                    func: "tail_acc",
                    args: vec![
                        Expr::Int(fuel as i128),
                        Expr::LocalCall {
                            func: "as_int",
                            args: vec![Expr::Var("Input")],
                        },
                    ],
                },
                Expr::ExtCall {
                    func: "ext_ping_back",
                    args: vec![
                        Expr::Int((fuel / 2 + 3) as i128),
                        Expr::LocalCall {
                            func: "as_int",
                            args: vec![Expr::Var("Input")],
                        },
                    ],
                },
            ]),
        });

        // Probe 7: `try ... of ... catch Class:Reason:Stk -> ... after ... end` + deliberate exceptions.
        let risky_body = match rng.range_usize(4) {
            0 => Expr::Bin(
                Box::new(Expr::LocalCall {
                    func: "as_int",
                    args: vec![Expr::Var("Input")],
                }),
                BinOp::Div,
                Box::new(Expr::LocalCall {
                    func: "zero_or_two",
                    args: vec![Expr::Var("Input")],
                }),
            ),
            1 => Expr::LocalCall {
                func: "maybe_raise",
                args: vec![Expr::Var("Input")],
            },
            2 => Expr::Unary(UnOp::TermRoundtrip, Box::new(Expr::Var("Input"))),
            _ => random_expr(&mut rng, 3),
        };
        probes.push(FuzzProbe {
            id: 7,
            catch_exceptions: true,
            expr: Expr::TryCatchAfter {
                body: Box::new(risky_body),
                after_tag: rng.choose(ATOMS),
            },
        });

        // Probe 8: `MakeFun3` closures + Guard BIF chain + ETF roundtrip + selective `receive`.
        probes.push(FuzzProbe {
            id: 8,
            catch_exceptions: true,
            expr: Expr::Tuple(vec![
                Expr::ClosureExercise {
                    cap1: Box::new(Expr::Var("Input")),
                    cap2: Box::new(Expr::Int(arith_const_a as i128)),
                    arg: Box::new(random_expr(&mut rng, 2)),
                },
                Expr::GuardChain {
                    x: Box::new(Expr::Var("Input")),
                    y: Box::new(random_expr(&mut rng, 2)),
                },
                Expr::SelectiveReceive {
                    payload_a: Box::new(Expr::Var("Input")),
                    payload_b: Box::new(Expr::Atom(rng.choose(ATOMS))),
                },
            ]),
        });

        Self {
            seed,
            main_mod,
            callee_mod,
            arith_const_a,
            arith_const_b,
            probes,
        }
    }

    pub fn needs_callee_mod(&self) -> bool {
        self.callee_mod.is_some() && self.probes.iter().any(|p| p.expr.references_callee_mod())
    }

    /// Renders `(optional_callee_erl_source, main_erl_source)`.
    pub fn render_sources(&self) -> (Option<(String, String)>, (String, String)) {
        let active_callee = if self.needs_callee_mod() {
            self.callee_mod.as_deref()
        } else {
            None
        };

        let callee_pair = active_callee.map(|cmod| {
            let mmod = &self.main_mod;
            let b = self.arith_const_b;
            let src = format!(
                "-module({cmod}).\n\
                 -export([ext_step/2, ext_rec_sum/1, ext_ping_back/2]).\n\
                 -export_record([r_vec]).\n\
                 -record #r_vec{{x = 0, y = 0, tag = ok}}.\n\n\
                 ext_step(A, B) when is_integer(A), is_integer(B) ->\n\
                     (A * {b}) + (B bxor 16#5A5A);\n\
                 ext_step(A, B) ->\n\
                     erlang:phash2({{A, B}}).\n\n\
                 ext_rec_sum(R) ->\n\
                     {{R#{cmod}:r_vec.x, R#{cmod}:r_vec.y, R#{cmod}:r_vec.tag}}.\n\n\
                 ext_ping_back(N, Acc) when is_integer(N), N > 0 ->\n\
                     {mmod}:mutual_pong(N - 1, (Acc * 3) - N);\n\
                 ext_ping_back(_, Acc) ->\n\
                     Acc.\n"
            );
            (cmod.to_owned(), src)
        });

        let mut needed_locals = HashSet::new();
        for p in &self.probes {
            p.expr.collect_local_calls(&mut needed_locals);
        }

        let mut seq = 0usize;
        let mut rendered_probes = Vec::with_capacity(self.probes.len());
        for p in &self.probes {
            rendered_probes.push(format!(
                "{{{}, {}}}",
                p.id,
                p.render(active_callee, &mut seq)
            ));
        }

        let mut main_src = String::with_capacity(4096);
        let _ = writeln!(main_src, "-module({}).", self.main_mod);
        if active_callee.is_some() {
            let _ = writeln!(main_src, "-export([entry/1, mutual_pong/2]).");
        } else {
            let _ = writeln!(main_src, "-export([entry/1]).");
        }
        let _ = writeln!(main_src, "-record #r_local{{a = 1, b = <<>>}}.\n");
        let _ = writeln!(
            main_src,
            "entry(Input) ->\n    _ = Input,\n    [{}].\n",
            rendered_probes.join(",\n     ")
        );

        if let Some(cmod) = active_callee {
            let _ = writeln!(
                main_src,
                "mutual_pong(N, Acc) when is_integer(N), N > 0 ->\n\
                     {cmod}:ext_ping_back(N - 1, Acc + (N bsl 2) + {});\n\
                 mutual_pong(_, Acc) ->\n\
                     Acc.\n",
                self.arith_const_a
            );
        }

        if needed_locals.contains("as_int")
            || needed_locals.contains("tail_acc")
            || needed_locals.contains("non_zero_int")
        {
            let _ = writeln!(
                main_src,
                "as_int(X) when is_integer(X) -> X;\n\
                 as_int(X) when is_float(X) -> erlang:trunc(X);\n\
                 as_int(X) when is_tuple(X), tuple_size(X) >= 1 -> erlang:phash2(element(1, X));\n\
                 as_int(X) when is_list(X), X =/= [] -> erlang:phash2(hd(X));\n\
                 as_int(X) when is_map(X) -> map_size(X);\n\
                 as_int(X) when is_bitstring(X) -> erlang:bit_size(X);\n\
                 as_int(X) -> erlang:phash2(X).\n"
            );
        }

        if needed_locals.contains("non_zero_int") {
            let _ = writeln!(
                main_src,
                "non_zero_int(X) ->\n\
                     case as_int(X) of\n\
                         0 -> -1;\n\
                         V -> V\n\
                     end.\n"
            );
        }

        if needed_locals.contains("neg_one_id") {
            let _ = writeln!(
                main_src,
                "neg_one_id(0) -> -1;\n\
                 neg_one_id(_) -> -1.\n"
            );
        }

        if needed_locals.contains("select_jump") {
            let _ = writeln!(
                main_src,
                "select_jump(0) -> zero;\n\
                 select_jump(1) -> one;\n\
                 select_jump(-1) -> neg_one;\n\
                 select_jump(1152921504606846975) -> small_max;\n\
                 select_jump(-1152921504606846976) -> small_min;\n\
                 select_jump(1152921504606846976) -> big_pos;\n\
                 select_jump(alpha) -> sym_alpha;\n\
                 select_jump(beta) -> sym_beta;\n\
                 select_jump({{A, B}}) -> {{pair_hit, setelement(2, {{A, B, ok}}, A)}};\n\
                 select_jump(Other) -> {{other, erlang:phash2(Other)}}.\n"
            );
        }

        if needed_locals.contains("as_num") {
            let _ = writeln!(
                main_src,
                "as_num(X) when is_number(X) -> X;\n\
                 as_num(X) -> erlang:phash2(X).\n"
            );
        }

        if needed_locals.contains("tail_acc") {
            let _ = writeln!(
                main_src,
                "tail_acc(0, Acc) -> Acc;\n\
                 tail_acc(N, Acc) when N > 0 ->\n\
                     Next = (Acc + ({}) - N) bxor (N bsl 1),\n\
                     tail_acc(N - 1, Next).\n",
                self.arith_const_a
            );
        }

        if needed_locals.contains("zero_or_two") {
            let _ = writeln!(
                main_src,
                "zero_or_two(0) -> 0;\n\
                 zero_or_two(0.0) -> 0;\n\
                 zero_or_two(_) -> 2.\n"
            );
        }

        if needed_locals.contains("maybe_raise") {
            let _ = writeln!(
                main_src,
                "maybe_raise(0) -> erlang:error({{custom_err, 0}});\n\
                 maybe_raise(X) when is_atom(X) -> erlang:throw({{thrown_atom, X}});\n\
                 maybe_raise(X) when is_tuple(X), tuple_size(X) =:= 0 -> erlang:exit(empty_tuple_exit);\n\
                 maybe_raise(X) -> {{clean, erlang:setelement(1, {{0, X}}, ok)}}.\n"
            );
        }

        if needed_locals.contains("guard_dispatch") {
            // Exercises compound guards where guard 1 (`hd(Y) =:= ok`) can fail on non-lists
            // before guard 2 refines `X` to `is_tuple(X), tuple_size(X) =:= 2`!
            let _ = writeln!(
                main_src,
                "guard_dispatch(X, Y) when hd(Y) =:= ok, is_tuple(X), tuple_size(X) =:= 2 ->\n\
                     {{c1, element(1, X), element(2, X), tl(Y)}};\n\
                 guard_dispatch(X, Y) when is_tuple(X), tuple_size(X) >= 1 ->\n\
                     {{c2, tuple_size(X), element(1, X), erlang:is_list(Y)}};\n\
                 guard_dispatch(X, Y) when is_integer(X), X > ((1 bsl 59) - 1) ->\n\
                     {{c3_big_or_edge, X band 16#FF, Y}};\n\
                 guard_dispatch(X, Y) when is_map(X), map_size(X) > 0 ->\n\
                     {{c4_map, map_size(X), erlang:phash2(Y)}};\n\
                 guard_dispatch(X, Y) ->\n\
                     L = [X, Y, ok],\n\
                     {{c5_default, length(L), lists:reverse(L, [tail_end])}}.\n"
            );
        }

        if needed_locals.contains("sel_recv_run") {
            let _ = writeln!(
                main_src,
                "sel_recv_run(A, B) ->\n\
                     R1 = erlang:make_ref(),\n\
                     R2 = erlang:make_ref(),\n\
                     Self = self(),\n\
                     Self ! {{R1, first, A}},\n\
                     Self ! {{noise, B}},\n\
                     Self ! {{R2, second, B}},\n\
                     Second = receive\n\
                         {{R2, second, V2}} -> V2\n\
                     after 100 -> timeout_r2\n\
                     end,\n\
                     First = receive\n\
                         {{R1, first, V1}} -> V1\n\
                     after 100 -> timeout_r1\n\
                     end,\n\
                     Noise = receive\n\
                         {{noise, VN}} -> VN\n\
                     after 100 -> timeout_noise\n\
                     end,\n\
                     Empty = receive\n\
                         {{never_matches, VX}} -> VX\n\
                     after 0 -> timeout_zero\n\
                     end,\n\
                     {{Second, First, Noise, Empty}}.\n"
            );
        }

        (callee_pair, (self.main_mod.clone(), main_src))
    }
}

fn random_expr(rng: &mut SplitMix64, depth: usize) -> Expr {
    if depth == 0 {
        return match rng.range_usize(7) {
            0 => Expr::Var("Input"),
            1 => Expr::Int(rng.range_i64(-100, 100) as i128),
            2 => {
                let &(sign, shift, delta) = rng.choose(I61_BOUNDARY_SHIFTS);
                Expr::BigShift { sign, shift, delta }
            }
            3 => Expr::Float((rng.range_i64(-500, 500) as f64) / 4.0),
            4 => Expr::Atom(rng.choose(ATOMS)),
            5 => Expr::Nil,
            _ => Expr::EmptyBin,
        };
    }

    match rng.range_usize(6) {
        0 => {
            let op = *rng.choose(&[
                BinOp::Add,
                BinOp::Sub,
                BinOp::Mul,
                BinOp::EqExact,
                BinOp::EqNum,
                BinOp::Lt,
            ]);
            Expr::Bin(
                Box::new(random_expr(rng, depth - 1)),
                op,
                Box::new(random_expr(rng, depth - 1)),
            )
        }
        1 => Expr::Tuple(vec![
            random_expr(rng, depth - 1),
            random_expr(rng, depth - 1),
        ]),
        2 => Expr::List(vec![
            random_expr(rng, depth - 1),
            random_expr(rng, depth - 1),
        ]),
        3 => {
            let uop = *rng.choose(&[UnOp::Phash2, UnOp::TermRoundtrip]);
            Expr::Unary(uop, Box::new(random_expr(rng, depth - 1)))
        }
        4 => Expr::ExtCall {
            func: "ext_step",
            args: vec![random_expr(rng, depth - 1), random_expr(rng, depth - 1)],
        },
        _ => random_expr(rng, 0),
    }
}

// ============================================================================
// Deterministic AST / Probe / Expression Delta-Minimizer (`ddmin`)
// ============================================================================

/// Shrinks `program` down to a minimal standalone `FuzzProgram` for which
/// `reproduces(&candidate)` still returns `true`.
///
/// Performs:
/// 1. `ddmin` chunk elimination over top-level `FuzzProbe`s in `entry/1`,
/// 2. Removal of exception-catching wrappers when bare evaluation still diverges,
/// 3. Companion-module (`callee_mod`) elimination when cross-module calls are unnecessary,
/// 4. Recursive fixed-point subtree replacement (`shrink_expr_candidates`) replacing
///    compound AST nodes with child subtrees, reduced map/tuple/list/bitstring shapes,
///    and canonical minimal constants (`0`, `ok`, `[]`, `<<>>`, `#{}`).
pub fn minimize_program<F>(initial: &FuzzProgram, mut reproduces: F) -> FuzzProgram
where
    F: FnMut(&FuzzProgram) -> bool,
{
    let mut best = initial.clone();

    // Pass 1: Delta-debug (`ddmin`) top-level probes down to the smallest subset >= 1.
    if best.probes.len() > 1 {
        let mut gran = 2usize;
        while best.probes.len() > 1 {
            let len = best.probes.len();
            let chunk_size = len.div_ceil(gran);
            let mut reduced = false;

            // Try keeping ONLY one chunk first (fast-path to 1 probe!).
            let mut start = 0usize;
            while start < len {
                let end = (start + chunk_size).min(len);
                let mut cand = best.clone();
                cand.probes = best.probes[start..end].to_vec();
                if !cand.probes.is_empty() && cand.probes.len() < len && reproduces(&cand) {
                    best = cand;
                    gran = 2;
                    reduced = true;
                    break;
                }
                start = end;
            }
            if reduced {
                continue;
            }

            // Otherwise try removing one chunk (`complement`).
            start = 0;
            while start < len {
                let end = (start + chunk_size).min(len);
                let mut cand_probes = Vec::with_capacity(len - (end - start));
                cand_probes.extend_from_slice(&best.probes[..start]);
                cand_probes.extend_from_slice(&best.probes[end..]);
                if !cand_probes.is_empty() {
                    let mut cand = best.clone();
                    cand.probes = cand_probes;
                    if reproduces(&cand) {
                        best = cand;
                        gran = (gran - 1).max(2);
                        reduced = true;
                        break;
                    }
                }
                start = end;
            }
            if !reduced {
                if gran >= len {
                    break;
                }
                gran = (gran * 2).min(len);
            }
        }
    }

    // Pass 2: Try dropping companion `callee_mod` if possible.
    if best.callee_mod.is_some() {
        let mut no_callee = best.clone();
        no_callee.callee_mod = None;
        if reproduces(&no_callee) {
            best = no_callee;
        }
    }

    // Pass 3: Iterative fixed-point AST subtree shrinking on each remaining probe.
    for _round in 0..32 {
        let mut changed = false;
        for idx in 0..best.probes.len() {
            if best.probes[idx].catch_exceptions {
                let mut bare = best.clone();
                bare.probes[idx].catch_exceptions = false;
                if reproduces(&bare) {
                    best = bare;
                    changed = true;
                }
            }
            let candidates = expr_shrink_candidates(&best.probes[idx].expr);
            for cand_expr in candidates {
                if cand_expr == best.probes[idx].expr {
                    continue;
                }
                let mut cand_prog = best.clone();
                cand_prog.probes[idx].expr = cand_expr;
                if !cand_prog.needs_callee_mod() {
                    cand_prog.callee_mod = None;
                }
                if reproduces(&cand_prog) {
                    best = cand_prog;
                    changed = true;
                    break;
                }
            }
        }
        if !changed {
            break;
        }
    }

    best
}

fn expr_shrink_candidates(expr: &Expr) -> Vec<Expr> {
    let mut out = Vec::new();
    // 1. Minimal terminal replacements (unless already a minimal terminal).
    if !matches!(expr, Expr::Int(0)) {
        out.push(Expr::Int(0));
    }
    if !matches!(expr, Expr::Atom("ok")) {
        out.push(Expr::Atom("ok"));
    }
    if !matches!(expr, Expr::Var("Input")) && !matches!(expr, Expr::Int(0) | Expr::Atom("ok")) {
        out.push(Expr::Var("Input"));
    }

    // 2. Direct child promotions & structural simplifications.
    match expr {
        Expr::Tuple(elems) => {
            for e in elems {
                out.push(e.clone());
            }
            if elems.len() > 1 {
                for skip in 0..elems.len() {
                    let mut shorter = elems.clone();
                    shorter.remove(skip);
                    out.push(Expr::Tuple(shorter));
                }
            }
            for (i, e) in elems.iter().enumerate() {
                for sub in expr_shrink_candidates(e) {
                    let mut next = elems.clone();
                    next[i] = sub;
                    out.push(Expr::Tuple(next));
                }
            }
        }
        Expr::List(elems) => {
            for e in elems {
                out.push(e.clone());
            }
            if elems.len() > 1 {
                for skip in 0..elems.len() {
                    let mut shorter = elems.clone();
                    shorter.remove(skip);
                    out.push(Expr::List(shorter));
                }
            }
            for (i, e) in elems.iter().enumerate() {
                for sub in expr_shrink_candidates(e) {
                    let mut next = elems.clone();
                    next[i] = sub;
                    out.push(Expr::List(next));
                }
            }
        }
        Expr::Bin(lhs, op, rhs) => {
            out.push((**lhs).clone());
            out.push((**rhs).clone());
            for sl in expr_shrink_candidates(lhs) {
                out.push(Expr::Bin(Box::new(sl), *op, rhs.clone()));
            }
            for sr in expr_shrink_candidates(rhs) {
                out.push(Expr::Bin(lhs.clone(), *op, Box::new(sr)));
            }
        }
        Expr::FloatBin(lhs, op, rhs) => {
            out.push((**lhs).clone());
            out.push((**rhs).clone());
            for sl in expr_shrink_candidates(lhs) {
                out.push(Expr::FloatBin(Box::new(sl), *op, rhs.clone()));
            }
            for sr in expr_shrink_candidates(rhs) {
                out.push(Expr::FloatBin(lhs.clone(), *op, Box::new(sr)));
            }
        }
        Expr::ShiftLeft(inner, bits) => {
            out.push((**inner).clone());
            for s in expr_shrink_candidates(inner) {
                out.push(Expr::ShiftLeft(Box::new(s), *bits));
            }
        }
        Expr::ShiftRight(inner, bits) => {
            out.push((**inner).clone());
            for s in expr_shrink_candidates(inner) {
                out.push(Expr::ShiftRight(Box::new(s), *bits));
            }
        }
        Expr::Unary(uop, inner) => {
            out.push((**inner).clone());
            for s in expr_shrink_candidates(inner) {
                out.push(Expr::Unary(*uop, Box::new(s)));
            }
        }
        Expr::LocalCall { func, args } => {
            for a in args {
                out.push(a.clone());
            }
            for (i, a) in args.iter().enumerate() {
                for s in expr_shrink_candidates(a) {
                    let mut next = args.clone();
                    next[i] = s;
                    out.push(Expr::LocalCall { func, args: next });
                }
            }
        }
        Expr::ExtCall { func, args } => {
            for a in args {
                out.push(a.clone());
            }
            for (i, a) in args.iter().enumerate() {
                for s in expr_shrink_candidates(a) {
                    let mut next = args.clone();
                    next[i] = s;
                    out.push(Expr::ExtCall { func, args: next });
                }
            }
        }
        Expr::MapExercise {
            key_count,
            seed_bias,
            include_zero_float_keys,
            dyn_val,
        } => {
            out.push((**dyn_val).clone());
            if *key_count > 33 {
                out.push(Expr::MapExercise {
                    key_count: 33,
                    seed_bias: *seed_bias,
                    include_zero_float_keys: *include_zero_float_keys,
                    dyn_val: dyn_val.clone(),
                });
            }
            if *key_count > 2 {
                out.push(Expr::MapExercise {
                    key_count: 2,
                    seed_bias: *seed_bias,
                    include_zero_float_keys: *include_zero_float_keys,
                    dyn_val: dyn_val.clone(),
                });
            }
            if *include_zero_float_keys {
                out.push(Expr::MapExercise {
                    key_count: *key_count,
                    seed_bias: *seed_bias,
                    include_zero_float_keys: false,
                    dyn_val: dyn_val.clone(),
                });
            }
            for s in expr_shrink_candidates(dyn_val) {
                out.push(Expr::MapExercise {
                    key_count: *key_count,
                    seed_bias: *seed_bias,
                    include_zero_float_keys: *include_zero_float_keys,
                    dyn_val: Box::new(s),
                });
            }
        }
        Expr::NativeRecordExercise {
            use_cross_module,
            x,
            y,
        } => {
            out.push((**x).clone());
            out.push((**y).clone());
            if *use_cross_module {
                out.push(Expr::NativeRecordExercise {
                    use_cross_module: false,
                    x: x.clone(),
                    y: y.clone(),
                });
            }
            for sx in expr_shrink_candidates(x) {
                out.push(Expr::NativeRecordExercise {
                    use_cross_module: *use_cross_module,
                    x: Box::new(sx),
                    y: y.clone(),
                });
            }
            for sy in expr_shrink_candidates(y) {
                out.push(Expr::NativeRecordExercise {
                    use_cross_module: *use_cross_module,
                    x: x.clone(),
                    y: Box::new(sy),
                });
            }
        }
        Expr::TryCatchAfter { body, after_tag } => {
            out.push((**body).clone());
            for sb in expr_shrink_candidates(body) {
                out.push(Expr::TryCatchAfter {
                    body: Box::new(sb),
                    after_tag,
                });
            }
        }
        Expr::ClosureExercise { cap1, cap2, arg } => {
            out.push((**cap1).clone());
            out.push((**cap2).clone());
            out.push((**arg).clone());
            for s in expr_shrink_candidates(arg) {
                out.push(Expr::ClosureExercise {
                    cap1: cap1.clone(),
                    cap2: cap2.clone(),
                    arg: Box::new(s),
                });
            }
        }
        Expr::BitRoundtrip {
            seg1,
            val1,
            utf_kind,
            codepoint,
            seg2,
            val2,
            tail_bits,
            tail_val,
        } => {
            out.push((**val1).clone());
            out.push((**val2).clone());
            for s1 in expr_shrink_candidates(val1) {
                out.push(Expr::BitRoundtrip {
                    seg1: *seg1,
                    val1: Box::new(s1),
                    utf_kind: *utf_kind,
                    codepoint: *codepoint,
                    seg2: *seg2,
                    val2: val2.clone(),
                    tail_bits: *tail_bits,
                    tail_val: *tail_val,
                });
            }
        }
        Expr::SelectiveReceive {
            payload_a,
            payload_b,
        } => {
            out.push((**payload_a).clone());
            out.push((**payload_b).clone());
        }
        Expr::GuardChain { x, y } => {
            out.push((**x).clone());
            out.push((**y).clone());
        }
        Expr::KaratsubaExercise { limbs_bits, tweak } => {
            out.push((**tweak).clone());
            for st in expr_shrink_candidates(tweak) {
                out.push(Expr::KaratsubaExercise {
                    limbs_bits: *limbs_bits,
                    tweak: Box::new(st),
                });
            }
        }
        Expr::Int(n) if *n != 0 && *n != 1 && *n != -1 => {
            out.push(Expr::Int(1));
            out.push(Expr::Int(-1));
        }
        _ => {}
    }
    out
}
