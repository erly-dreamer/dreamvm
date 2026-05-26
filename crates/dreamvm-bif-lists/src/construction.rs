//! Pure construction / traversal BIFs: `reverse/1`, `reverse/2`,
//! `append/1`, `append/2`, `concat/1`, `flatten/1`, `flatten/2`,
//! `last/1`, `nth/2`, `nthtail/2`, `prefix/2`, `suffix/2`,
//! `subtract/2`, `delete/2`, `droplast/1`, `duplicate/2`.

use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Walk a proper-list `Term` into a `Vec<Term>`, returning `None` if the
/// term is not a proper list (including if the tail is not `Nil`).
pub(crate) fn term_to_vec(list: &Term) -> Option<Vec<Term>> {
    let mut acc = Vec::new();
    let mut cur: Term = list.clone();
    loop {
        match cur.0 {
            Repr::Nil => return Some(acc),
            Repr::Cons(cell) => {
                let (head, tail) = *cell;
                acc.push(head);
                cur = tail;
            }
            _ => return None,
        }
    }
}

/// Build a proper list `Term` from a `Vec<Term>` (head-to-tail order).
pub(crate) fn vec_to_list(elems: Vec<Term>) -> Term {
    let mut tail = Term(Repr::Nil);
    for elem in elems.into_iter().rev() {
        tail = Term(Repr::Cons(Box::new((elem, tail))));
    }
    tail
}

/// Cached `false` atom term.
pub(crate) fn false_term() -> Term {
    use std::sync::OnceLock;
    static FALSE_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let atom = FALSE_ATOM
        .get_or_init(|| {
            erly_symbols::Atom::from_utf8(b"false").expect("false is a valid ASCII atom")
        })
        .clone();
    Term::atom(atom)
}

/// Cached `true` atom term.
pub(crate) fn true_term() -> Term {
    use std::sync::OnceLock;
    static TRUE_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let atom = TRUE_ATOM
        .get_or_init(|| erly_symbols::Atom::from_utf8(b"true").expect("true is a valid ASCII atom"))
        .clone();
    Term::atom(atom)
}

/// Cached `value` atom (used in keysearch return `{value, Tuple}`).
pub(crate) fn value_atom_term() -> Term {
    use std::sync::OnceLock;
    static VALUE_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let atom = VALUE_ATOM
        .get_or_init(|| {
            erly_symbols::Atom::from_utf8(b"value").expect("value is a valid ASCII atom")
        })
        .clone();
    Term::atom(atom)
}

// ---------------------------------------------------------------------------
// Reduction cost constants
// ---------------------------------------------------------------------------

/// Cost for O(n) linear list traversal BIFs.
pub(crate) const LISTS_LINEAR_COST: u32 = 3;

/// Cost for O(n log n) sort BIFs.
pub(crate) const LISTS_SORT_COST: u32 = 5;

// ---------------------------------------------------------------------------
// lists:reverse/2 -- OTP BIF (C implementation)
// ---------------------------------------------------------------------------

/// `lists:reverse/2` -- reverse `List1` with `Tail` appended.
///
/// OTP: `erts/emulator/beam/erl_bif_lists.c:1246` `lists_reverse_2`.
/// Behaviour: reverses the first argument as a proper list, appending
/// the second argument as the new tail. `reverse([], T)` returns `T`
/// unchanged. Raises `badarg` if the first arg is not a proper list.
///
/// BEAM `bif.tab` line 435: `bif lists:reverse/2`.
#[dreamvm_bif_macro::bif(module = "lists", name = "reverse", arity = 2, cost = 3)]
pub fn bif_reverse_2(list: Term, tail: Term) -> Result<Term, Exception> {
    // Walk list, collecting head elements; terminate at Nil and prepend tail.
    let mut acc = tail;
    let mut cur = list;
    loop {
        match cur.0 {
            Repr::Nil => return Ok(acc),
            Repr::Cons(cell) => {
                let (head, rest) = *cell;
                acc = Term(Repr::Cons(Box::new((head, acc))));
                cur = rest;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
}

// ---------------------------------------------------------------------------
// lists:reverse/1 -- OTP stdlib (Erlang-implemented, calls reverse/2)
// ---------------------------------------------------------------------------

/// `lists:reverse/1` -- reverse a proper list.
///
/// OTP: `lib/stdlib/src/lists.erl:292` `reverse/1`. Calls `reverse(L, [])`.
/// Raises `badarg` if the argument is not a proper list.
#[dreamvm_bif_macro::bif(module = "lists", name = "reverse", arity = 1, cost = 3)]
pub fn bif_reverse_1(list: Term) -> Result<Term, Exception> {
    bif_reverse_2_inner(list, Term(Repr::Nil))
}

// ---------------------------------------------------------------------------
// lists:append/2 -- OTP stdlib (Erlang-implemented as `L1 ++ L2`)
// ---------------------------------------------------------------------------

/// `lists:append/2` -- concatenate two lists.
///
/// OTP: `lib/stdlib/src/lists.erl:233` `append(L1, L2) -> L1 ++ L2`.
/// Equivalent to the `++` operator. Raises `badarg` if the first arg is
/// not a proper list (improper tail is allowed by OTP for the first arg
/// when the second arg replaces it, but we raise `badarg` on non-list).
#[dreamvm_bif_macro::bif(module = "lists", name = "append", arity = 2, cost = 3)]
pub fn bif_append_2(list1: Term, list2: Term) -> Result<Term, Exception> {
    // Collect list1 into a vector, then build list1 ++ list2.
    let elems = term_to_vec(&list1).ok_or_else(Exception::badarg_no_interner)?;
    let mut acc = list2;
    for elem in elems.into_iter().rev() {
        acc = Term(Repr::Cons(Box::new((elem, acc))));
    }
    Ok(acc)
}

// ---------------------------------------------------------------------------
// lists:append/1 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:append/1` -- concatenate a list of lists.
///
/// OTP: `lib/stdlib/src/lists.erl:251` `append([E]) -> E; append([H|T]) -> H ++ append(T); append([]) -> []`.
/// Raises `badarg` on non-list input or if any element is not a list.
#[dreamvm_bif_macro::bif(module = "lists", name = "append", arity = 1, cost = 3)]
pub fn bif_append_1(list_of_lists: Term) -> Result<Term, Exception> {
    let outer = term_to_vec(&list_of_lists).ok_or_else(Exception::badarg_no_interner)?;
    // Collect all elements from all inner lists.
    let mut result: Vec<Term> = Vec::new();
    for inner_term in outer {
        let inner = term_to_vec(&inner_term).ok_or_else(Exception::badarg_no_interner)?;
        result.extend(inner);
    }
    Ok(vec_to_list(result))
}

// ---------------------------------------------------------------------------
// lists:concat/1 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:concat/1` -- concatenate a list of atoms/strings/integers to atom.
///
/// OTP: `lib/stdlib/src/lists.erl` `concat/1`. Converts each element to
/// a string using `atom_to_list` or `integer_to_list` semantics, joins them,
/// and returns an atom.
///
/// v0.3 scope: elements must be atoms (printed by their name) or integers
/// (printed as decimal). Float support deferred (requires float-to-string
/// formatting; not exercised by OTP gen_server / supervisor load path).
/// Returns `badarg` on non-atom, non-integer elements.
#[dreamvm_bif_macro::bif(module = "lists", name = "concat", arity = 1, cost = 3)]
pub fn bif_concat_1(things: Term) -> Result<Term, Exception> {
    let elems = term_to_vec(&things).ok_or_else(Exception::badarg_no_interner)?;
    let mut buf = String::new();
    for elem in elems {
        match elem.0 {
            Repr::Atom(a) => buf.push_str(a.atom().as_str()),
            Repr::Int(n) => {
                use std::fmt::Write as _;
                write!(buf, "{n}").expect("write to String never fails");
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
    // Return the result as an atom.
    let result_atom = erly_symbols::Atom::from_utf8(buf.as_bytes())
        .map_err(|_| Exception::badarg_no_interner())?;
    Ok(Term::atom(result_atom))
}

// ---------------------------------------------------------------------------
// lists:flatten/1 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:flatten/1` -- flatten a deep list.
///
/// OTP: `lib/stdlib/src/lists.erl:1303` `flatten(List) when is_list(List) ->
/// do_flatten(List, [])`. Recursively flattens nested lists. Non-list
/// elements are kept as-is. Raises `badarg` on non-list input.
#[dreamvm_bif_macro::bif(module = "lists", name = "flatten", arity = 1, cost = 3)]
pub fn bif_flatten_1(list: Term) -> Result<Term, Exception> {
    match list.0 {
        Repr::Nil | Repr::Cons(_) => {
            let mut result = Vec::new();
            do_flatten(&list.0, &mut result)?;
            // list.0 was moved, reconstruct for the fn argument.
            // We already have result; just build it.
            Ok(vec_to_list(result))
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Recursive flatten helper: appends flattened elements into `out`.
fn do_flatten(repr: &Repr, out: &mut Vec<Term>) -> Result<(), Exception> {
    match repr {
        Repr::Nil => Ok(()),
        Repr::Cons(cell) => {
            match &cell.0.0 {
                Repr::Cons(_) | Repr::Nil => do_flatten(&cell.0.0, out)?,
                _ => out.push(cell.0.clone()),
            }
            do_flatten(&cell.1.0, out)
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

// ---------------------------------------------------------------------------
// lists:flatten/2 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:flatten/2` -- flatten with tail appended.
///
/// OTP: `lib/stdlib/src/lists.erl:1320` `flatten(List, Tail) when is_list(List), is_list(Tail)`.
/// Raises `badarg` if either argument is not a list.
#[dreamvm_bif_macro::bif(module = "lists", name = "flatten", arity = 2, cost = 3)]
pub fn bif_flatten_2(list: Term, tail: Term) -> Result<Term, Exception> {
    if !matches!(tail.0, Repr::Nil | Repr::Cons(_)) {
        return Err(Exception::badarg_no_interner());
    }
    match list.0 {
        Repr::Nil | Repr::Cons(_) => {
            let mut result = Vec::new();
            do_flatten(&list.0, &mut result)?;
            // Append the tail elements.
            let tail_elems = term_to_vec(&tail).ok_or_else(Exception::badarg_no_interner)?;
            result.extend(tail_elems);
            Ok(vec_to_list(result))
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

// ---------------------------------------------------------------------------
// lists:last/1 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:last/1` -- return the last element of a non-empty list.
///
/// OTP: `lib/stdlib/src/lists.erl:467` `last([E|Es]) -> last(E, Es)`.
/// Raises `badarg` (function_clause in OTP) on empty list or non-list.
#[dreamvm_bif_macro::bif(module = "lists", name = "last", arity = 1, cost = 3)]
pub fn bif_last_1(list: Term) -> Result<Term, Exception> {
    // Must be non-empty.
    let mut cur = list;
    let mut last: Option<Term> = None;
    loop {
        match cur.0 {
            Repr::Cons(cell) => {
                last = Some(cell.0);
                cur = cell.1;
            }
            Repr::Nil => {
                return last.ok_or_else(Exception::badarg_no_interner);
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
}

// ---------------------------------------------------------------------------
// lists:nth/2 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:nth/2` -- return the Nth element of a list (1-indexed).
///
/// OTP: `lib/stdlib/src/lists.erl:318` `nth(1, [H|_]) -> H`.
/// N is 1-indexed; `nth(1, L)` returns the head. Raises `badarg` on
/// N < 1, N > length, or non-list / non-integer arguments.
///
/// Note: OTP raises `function_clause` on `nth(0, [])` and `nth(2, [])`;
/// DREAM maps these to `badarg` (equivalent class in the interpreter's
/// catch paths -- the distinction only matters for `erlang:error_info`
/// which DREAM does not implement at v0.3).
#[dreamvm_bif_macro::bif(module = "lists", name = "nth", arity = 2, cost = 3)]
pub fn bif_nth_2(n: Term, list: Term) -> Result<Term, Exception> {
    let n_int = match n.0 {
        Repr::Int(v) if v >= 1 => v as usize,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let mut cur = list;
    let mut remaining = n_int;
    loop {
        match cur.0 {
            Repr::Cons(cell) => {
                remaining -= 1;
                if remaining == 0 {
                    return Ok(cell.0);
                }
                cur = cell.1;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
}

// ---------------------------------------------------------------------------
// lists:nthtail/2 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:nthtail/2` -- return the list after the first N elements (0-indexed).
///
/// OTP: `lib/stdlib/src/lists.erl:349` `nthtail(0, L) -> L; nthtail(N, [_|T]) ->
/// nthtail(N-1, T)`. N=0 returns the list unchanged. Raises `badarg` on
/// N < 0, N > length, or non-list / non-integer arguments.
#[dreamvm_bif_macro::bif(module = "lists", name = "nthtail", arity = 2, cost = 3)]
pub fn bif_nthtail_2(n: Term, list: Term) -> Result<Term, Exception> {
    let n_int = match n.0 {
        Repr::Int(v) if v >= 0 => v as usize,
        _ => return Err(Exception::badarg_no_interner()),
    };
    if n_int == 0 {
        // Validate it's a list (including empty).
        match &list.0 {
            Repr::Nil | Repr::Cons(_) => return Ok(list),
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
    let mut cur = list;
    let mut remaining = n_int;
    loop {
        match cur.0 {
            Repr::Cons(cell) => {
                remaining -= 1;
                if remaining == 0 {
                    return Ok(cell.1);
                }
                cur = cell.1;
            }
            Repr::Nil => return Err(Exception::badarg_no_interner()),
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
}

// ---------------------------------------------------------------------------
// lists:prefix/2 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:prefix/2` -- return `true` if `List1` is a prefix of `List2`.
///
/// OTP: `lib/stdlib/src/lists.erl:383` `prefix([X|PreTail], [X|Tail]) ->
/// prefix(PreTail, Tail); prefix([], List) when is_list(List) -> true; ...`.
/// Returns `true` or `false`. Raises `badarg` if either argument is not a list.
#[dreamvm_bif_macro::bif(module = "lists", name = "prefix", arity = 2, cost = 3)]
pub fn bif_prefix_2(prefix: Term, list: Term) -> Result<Term, Exception> {
    let mut p = prefix;
    let mut l = list;
    loop {
        match (p.0, l.0) {
            (Repr::Nil, Repr::Nil) | (Repr::Nil, Repr::Cons(_)) => return Ok(true_term()),
            (Repr::Cons(pc), Repr::Cons(lc)) => {
                if pc.0 != lc.0 {
                    return Ok(false_term());
                }
                p = pc.1;
                l = lc.1;
            }
            (Repr::Cons(_), Repr::Nil) => return Ok(false_term()),
            // Non-list prefix: badarg. Non-list list with empty prefix: false
            // (OTP: `prefix([_|_], List) when is_list(List) -> false` only
            // fires when List is a list -- so non-list List is function_clause).
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
}

// ---------------------------------------------------------------------------
// lists:suffix/2 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:suffix/2` -- return `true` if `List1` is a suffix of `List2`.
///
/// OTP: `lib/stdlib/src/lists.erl:412` `suffix(Suffix, List) -> Delta =
/// length(List) - length(Suffix), Delta >= 0 andalso nthtail(Delta, List) =:= Suffix`.
/// Returns `true` or `false`. Raises `badarg` on non-list arguments.
#[dreamvm_bif_macro::bif(module = "lists", name = "suffix", arity = 2, cost = 3)]
pub fn bif_suffix_2(suffix: Term, list: Term) -> Result<Term, Exception> {
    let suf = term_to_vec(&suffix).ok_or_else(Exception::badarg_no_interner)?;
    let lst = term_to_vec(&list).ok_or_else(Exception::badarg_no_interner)?;
    let suf_len = suf.len();
    let lst_len = lst.len();
    if suf_len > lst_len {
        return Ok(false_term());
    }
    let delta = lst_len - suf_len;
    let tail = &lst[delta..];
    if tail == suf.as_slice() {
        Ok(true_term())
    } else {
        Ok(false_term())
    }
}

// ---------------------------------------------------------------------------
// lists:subtract/2 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:subtract/2` -- list difference (`L1 -- L2`).
///
/// OTP: `lib/stdlib/src/lists.erl:275` `subtract(L1, L2) -> L1 -- L2`.
/// Each element in L2 removes the first matching occurrence in L1.
/// Raises `badarg` on non-list arguments.
#[dreamvm_bif_macro::bif(module = "lists", name = "subtract", arity = 2, cost = 3)]
pub fn bif_subtract_2(list1: Term, list2: Term) -> Result<Term, Exception> {
    let mut elems = term_to_vec(&list1).ok_or_else(Exception::badarg_no_interner)?;
    let removals = term_to_vec(&list2).ok_or_else(Exception::badarg_no_interner)?;
    for r in removals {
        if let Some(pos) = elems.iter().position(|e| *e == r) {
            elems.remove(pos);
        }
    }
    Ok(vec_to_list(elems))
}

// ---------------------------------------------------------------------------
// lists:delete/2 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:delete/2` -- remove first occurrence of `Elem` from `List`.
///
/// OTP: `lib/stdlib/src/lists.erl:726` `delete(Item, [Item|Rest]) -> Rest;
/// delete(Item, [H|Rest]) -> [H|delete(Item, Rest)]; delete(_, []) -> []`.
/// Returns the list with the first occurrence removed; if not present,
/// returns the list unchanged.
#[dreamvm_bif_macro::bif(module = "lists", name = "delete", arity = 2, cost = 3)]
pub fn bif_delete_2(elem: Term, list: Term) -> Result<Term, Exception> {
    let mut elems = term_to_vec(&list).ok_or_else(Exception::badarg_no_interner)?;
    if let Some(pos) = elems.iter().position(|e| *e == elem) {
        elems.remove(pos);
    }
    Ok(vec_to_list(elems))
}

// ---------------------------------------------------------------------------
// lists:droplast/1 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:droplast/1` -- return all but the last element of a list.
///
/// OTP: `lib/stdlib/src/lists.erl:442` `droplast([_T]) -> []; droplast([H|T]) ->
/// [H|droplast(T)]`. Raises `badarg` (function_clause in OTP) on empty
/// list or non-list.
#[dreamvm_bif_macro::bif(module = "lists", name = "droplast", arity = 1, cost = 3)]
pub fn bif_droplast_1(list: Term) -> Result<Term, Exception> {
    let mut elems = term_to_vec(&list).ok_or_else(Exception::badarg_no_interner)?;
    if elems.is_empty() {
        return Err(Exception::badarg_no_interner());
    }
    elems.pop();
    Ok(vec_to_list(elems))
}

// ---------------------------------------------------------------------------
// lists:duplicate/2 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:duplicate/2` -- return a list of N copies of Elem.
///
/// OTP: `lib/stdlib/src/lists.erl:591` `duplicate(N, X) when is_integer(N), N >= 0`.
/// Raises `badarg` on N < 0 or non-integer N.
#[dreamvm_bif_macro::bif(module = "lists", name = "duplicate", arity = 2, cost = 3)]
pub fn bif_duplicate_2(n: Term, elem: Term) -> Result<Term, Exception> {
    let count = match n.0 {
        Repr::Int(v) if v >= 0 => v as usize,
        _ => return Err(Exception::badarg_no_interner()),
    };
    let elems: Vec<Term> = (0..count).map(|_| elem.clone()).collect();
    Ok(vec_to_list(elems))
}

// ---------------------------------------------------------------------------
// lists:min/1 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:min/1` -- return the minimum element of a non-empty list.
///
/// OTP: `lib/stdlib/src/lists.erl:614` `min([H|T]) -> min(T, H)`.
/// Uses BEAM term ordering (`Term::cmp`). Raises `badarg` on empty list
/// or non-list.
#[dreamvm_bif_macro::bif(module = "lists", name = "min", arity = 1, cost = 3)]
pub fn bif_min_1(list: Term) -> Result<Term, Exception> {
    let elems = term_to_vec(&list).ok_or_else(Exception::badarg_no_interner)?;
    if elems.is_empty() {
        return Err(Exception::badarg_no_interner());
    }
    let mut min = elems[0].clone();
    for e in &elems[1..] {
        if e < &min {
            min = e.clone();
        }
    }
    Ok(min)
}

// ---------------------------------------------------------------------------
// lists:max/1 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:max/1` -- return the maximum element of a non-empty list.
///
/// OTP: `lib/stdlib/src/lists.erl:638` `max([H|T]) -> max(T, H)`.
/// Uses BEAM term ordering (`Term::cmp`). Raises `badarg` on empty list
/// or non-list.
#[dreamvm_bif_macro::bif(module = "lists", name = "max", arity = 1, cost = 3)]
pub fn bif_max_1(list: Term) -> Result<Term, Exception> {
    let elems = term_to_vec(&list).ok_or_else(Exception::badarg_no_interner)?;
    if elems.is_empty() {
        return Err(Exception::badarg_no_interner());
    }
    let mut max = elems[0].clone();
    for e in &elems[1..] {
        if e > &max {
            max = e.clone();
        }
    }
    Ok(max)
}

// ---------------------------------------------------------------------------
// lists:sum/1 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:sum/1` -- return the sum of all elements in a numeric list.
///
/// OTP: `lib/stdlib/src/lists.erl:570` `sum(L) -> sum(L, 0)`.
/// At v0.3, integer-only. Raises `badarg` on non-list or non-integer elements
/// (OTP raises `badarg` via arithmetic error). Integer overflow raises `badarg`
/// (v0.3 is i64-only; bigint lands at v0.4).
#[dreamvm_bif_macro::bif(module = "lists", name = "sum", arity = 1, cost = 3)]
pub fn bif_sum_1(list: Term) -> Result<Term, Exception> {
    let elems = term_to_vec(&list).ok_or_else(Exception::badarg_no_interner)?;
    let mut acc: i64 = 0;
    for e in elems {
        match e.0 {
            Repr::Int(n) => {
                acc = acc
                    .checked_add(n)
                    .ok_or_else(Exception::badarg_no_interner)?;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
    Ok(Term::from(acc))
}

// ---------------------------------------------------------------------------
// lists:zip/2 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:zip/2` -- zip two equal-length lists into a list of 2-tuples.
///
/// OTP: `lib/stdlib/src/lists.erl:739` `zip(Xs, Ys) -> zip(Xs, Ys, fail)`.
/// Raises `badarg` if lists are not the same length or are not proper lists.
#[dreamvm_bif_macro::bif(module = "lists", name = "zip", arity = 2, cost = 3)]
pub fn bif_zip_2(xs: Term, ys: Term) -> Result<Term, Exception> {
    let xs_vec = term_to_vec(&xs).ok_or_else(Exception::badarg_no_interner)?;
    let ys_vec = term_to_vec(&ys).ok_or_else(Exception::badarg_no_interner)?;
    if xs_vec.len() != ys_vec.len() {
        return Err(Exception::badarg_no_interner());
    }
    let pairs: Vec<Term> = xs_vec
        .into_iter()
        .zip(ys_vec)
        .map(|(x, y)| Term(Repr::Tuple(vec![x, y])))
        .collect();
    Ok(vec_to_list(pairs))
}

// ---------------------------------------------------------------------------
// lists:unzip/1 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:unzip/1` -- unzip a list of 2-tuples into two lists.
///
/// OTP: `lib/stdlib/src/lists.erl:823` `unzip(Ts) -> unzip(Ts, [], [])`.
/// Returns `{List1, List2}` where List1 contains the first elements
/// and List2 the second. Raises `badarg` on non-list input or if any
/// element is not a 2-tuple.
#[dreamvm_bif_macro::bif(module = "lists", name = "unzip", arity = 1, cost = 3)]
pub fn bif_unzip_1(list: Term) -> Result<Term, Exception> {
    let elems = term_to_vec(&list).ok_or_else(Exception::badarg_no_interner)?;
    let mut xs = Vec::with_capacity(elems.len());
    let mut ys = Vec::with_capacity(elems.len());
    for elem in elems {
        match elem.0 {
            Repr::Tuple(v) if v.len() == 2 => {
                let mut it = v.into_iter();
                xs.push(it.next().unwrap());
                ys.push(it.next().unwrap());
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
    let list_xs = vec_to_list(xs);
    let list_ys = vec_to_list(ys);
    Ok(Term(Repr::Tuple(vec![list_xs, list_ys])))
}

// ---------------------------------------------------------------------------
// lists:zip3/3 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:zip3/3` -- zip three equal-length lists into a list of 3-tuples.
///
/// OTP: `lib/stdlib/src/lists.erl:838` `zip3(Xs, Ys, Zs) -> zip3(Xs, Ys, Zs, fail)`.
/// Raises `badarg` if lists are not the same length.
#[dreamvm_bif_macro::bif(module = "lists", name = "zip3", arity = 3, cost = 3)]
pub fn bif_zip3_3(xs: Term, ys: Term, zs: Term) -> Result<Term, Exception> {
    let xs_vec = term_to_vec(&xs).ok_or_else(Exception::badarg_no_interner)?;
    let ys_vec = term_to_vec(&ys).ok_or_else(Exception::badarg_no_interner)?;
    let zs_vec = term_to_vec(&zs).ok_or_else(Exception::badarg_no_interner)?;
    if xs_vec.len() != ys_vec.len() || xs_vec.len() != zs_vec.len() {
        return Err(Exception::badarg_no_interner());
    }
    let triples: Vec<Term> = xs_vec
        .into_iter()
        .zip(ys_vec)
        .zip(zs_vec)
        .map(|((x, y), z)| Term(Repr::Tuple(vec![x, y, z])))
        .collect();
    Ok(vec_to_list(triples))
}

// ---------------------------------------------------------------------------
// lists:unzip3/1 -- OTP stdlib
// ---------------------------------------------------------------------------

/// `lists:unzip3/1` -- unzip a list of 3-tuples into three lists.
///
/// OTP: `lib/stdlib/src/lists.erl:938` `unzip3(Ts) -> unzip3(Ts, [], [], [])`.
/// Returns `{List1, List2, List3}`. Raises `badarg` on non-list input or
/// if any element is not a 3-tuple.
#[dreamvm_bif_macro::bif(module = "lists", name = "unzip3", arity = 1, cost = 3)]
pub fn bif_unzip3_1(list: Term) -> Result<Term, Exception> {
    let elems = term_to_vec(&list).ok_or_else(Exception::badarg_no_interner)?;
    let mut xs = Vec::with_capacity(elems.len());
    let mut ys = Vec::with_capacity(elems.len());
    let mut zs = Vec::with_capacity(elems.len());
    for elem in elems {
        match elem.0 {
            Repr::Tuple(v) if v.len() == 3 => {
                let mut it = v.into_iter();
                xs.push(it.next().unwrap());
                ys.push(it.next().unwrap());
                zs.push(it.next().unwrap());
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
    let list_xs = vec_to_list(xs);
    let list_ys = vec_to_list(ys);
    let list_zs = vec_to_list(zs);
    Ok(Term(Repr::Tuple(vec![list_xs, list_ys, list_zs])))
}
