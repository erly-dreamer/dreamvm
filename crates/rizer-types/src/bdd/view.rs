//! Reconstruct a [`TypeKind`] view from a BDD-encoded type.
//!
//! Consumers that pattern-match on type shape call [`TypeCtx::kind`],
//! which delegates here. The BDD storage does not carry that shape
//! directly, so this module derives one that preserves the consumer-
//! facing meaning:
//!
//! - `True` -> `TypeKind::Any`
//! - `False` -> `TypeKind::None`
//! - A single positive single-atom branch -> `TypeKind::Atom(_)`
//! - A union of single-atom branches -> `TypeKind::Union(_)`
//! - Anything else -> `TypeKind::Intersection(_)` / `TypeKind::Negation(_)`

use crate::bdd::node::BddNode;
use crate::ctx::{Type, TypeCtx};
use crate::kind::{AtomKind, TypeKind};

/// Derive a [`TypeKind`] view from a BDD node. Best-effort
/// reconstruction; pattern-matching consumers see the same shape they
/// would from a hand-built `TypeKind`.
pub fn to_kind(ctx: &TypeCtx, t: Type) -> TypeKind {
    match ctx.node(t) {
        BddNode::True => TypeKind::Any,
        BddNode::False => TypeKind::None,
        BddNode::Branch {
            atom,
            if_in,
            if_out,
        } => derive_kind(ctx, &atom, if_in, if_out),
    }
}

fn derive_kind(ctx: &TypeCtx, atom: &AtomKind, if_in: Type, if_out: Type) -> TypeKind {
    let in_true = ctx.is_true(if_in);
    let in_false = ctx.is_false(if_in);
    let out_true = ctx.is_true(if_out);
    let out_false = ctx.is_false(if_out);

    // Pure single-atom: Branch { atom, True, False }.
    if in_true && out_false {
        return TypeKind::Atom(atom.clone());
    }
    // Pure negation: Branch { atom, False, True } -> ~atom.
    if in_false && out_true {
        let positive = ctx.positive_atom(atom.clone());
        return TypeKind::Negation(positive);
    }

    // Union form: Branch { atom, True, rest } means "this atom OR rest".
    if in_true {
        let positive = ctx.positive_atom(atom.clone());
        return union_kind(ctx, positive, if_out);
    }

    // Intersection form: Branch { atom, rest, False } means "this atom
    // AND rest".
    if out_false {
        let positive = ctx.positive_atom(atom.clone());
        return intersection_kind(ctx, positive, if_in);
    }

    // Negative-intersection form: Branch { atom, False, rest } is
    // `rest AND NOT atom`.
    if in_false {
        let negative = ctx.intern(BddNode::Branch {
            atom: atom.clone(),
            if_in: ctx.none(),
            if_out: ctx.any(),
        });
        return intersection_kind(ctx, negative, if_out);
    }

    // Negative-union form: Branch { atom, rest, True } is `rest OR NOT
    // atom`.
    if out_true {
        let negative = ctx.intern(BddNode::Branch {
            atom: atom.clone(),
            if_in: ctx.none(),
            if_out: ctx.any(),
        });
        return union_kind(ctx, if_in, negative);
    }

    // General BDD: render as the union of "atom AND if_in" and
    // "~atom AND if_out". Both sides strictly reduce the BDD size.
    let pos_atom = ctx.positive_atom(atom.clone());
    let neg_atom = ctx.intern(BddNode::Branch {
        atom: atom.clone(),
        if_in: ctx.none(),
        if_out: ctx.any(),
    });
    let in_part = crate::bdd::apply::bdd_and(ctx, pos_atom, if_in);
    let out_part = crate::bdd::apply::bdd_and(ctx, neg_atom, if_out);
    union_kind(ctx, in_part, out_part)
}

fn union_kind(ctx: &TypeCtx, a: Type, b: Type) -> TypeKind {
    let mut members: Vec<Type> = Vec::new();
    push_union_members(ctx, a, &mut members);
    push_union_members(ctx, b, &mut members);
    let mut deduped: Vec<Type> = Vec::new();
    for m in members {
        if !deduped.contains(&m) && !ctx.is_false(m) {
            deduped.push(m);
        }
    }
    match deduped.len() {
        0 => TypeKind::None,
        1 => to_kind(ctx, deduped.into_iter().next().unwrap()),
        _ => TypeKind::Union(deduped),
    }
}

fn push_union_members(ctx: &TypeCtx, t: Type, out: &mut Vec<Type>) {
    match ctx.node(t) {
        BddNode::False => {}
        BddNode::True => out.push(t),
        BddNode::Branch { if_in, if_out, .. } => {
            if ctx.is_true(if_in) && !ctx.is_false(if_out) {
                let BddNode::Branch { atom, .. } = ctx.node(t) else {
                    unreachable!("matched Branch above")
                };
                let pos = ctx.positive_atom(atom);
                out.push(pos);
                push_union_members(ctx, if_out, out);
            } else {
                out.push(t);
            }
        }
    }
}

fn intersection_kind(ctx: &TypeCtx, a: Type, b: Type) -> TypeKind {
    let mut members: Vec<Type> = Vec::new();
    push_intersection_members(ctx, a, &mut members);
    push_intersection_members(ctx, b, &mut members);
    let mut deduped: Vec<Type> = Vec::new();
    for m in members {
        if !deduped.contains(&m) && !ctx.is_true(m) {
            deduped.push(m);
        }
    }
    match deduped.len() {
        0 => TypeKind::Any,
        1 => to_kind(ctx, deduped.into_iter().next().unwrap()),
        _ => TypeKind::Intersection(deduped),
    }
}

fn push_intersection_members(ctx: &TypeCtx, t: Type, out: &mut Vec<Type>) {
    match ctx.node(t) {
        BddNode::True => {}
        BddNode::False => out.push(t),
        BddNode::Branch { if_in, if_out, .. } => {
            if ctx.is_false(if_out) && !ctx.is_true(if_in) {
                let BddNode::Branch { atom, .. } = ctx.node(t) else {
                    unreachable!("matched Branch above")
                };
                let pos = ctx.positive_atom(atom);
                out.push(pos);
                push_intersection_members(ctx, if_in, out);
            } else {
                out.push(t);
            }
        }
    }
}
