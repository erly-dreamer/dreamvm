//! Cost expression DSL for `#[bif(cost = "...")]`.
//!
//! ## Grammar (v0.2 Phase 1 scope)
//!
//! ```text
//! expr    := term (('+' | '-') term)*
//! term    := factor (('*' | '/') factor)*
//! factor  := literal | call | '(' expr ')'
//! literal := <non-negative integer>
//! call    := 'len' '(' 'arg' <N> ')'
//! ```
//!
//! `argN` refers to the Nth function parameter (1-indexed, matching the DSL
//! doc). `len(argN)` evaluates to the size of the term at argument position N:
//! a list counts its cons cells, a binary counts its bytes, a tuple counts its
//! arity, a map counts its key-value pairs; any other term returns 1 (safe
//! fallback rather than panic).
//!
//! A `cost = "..."` expression that references `len(argN)` is *dynamic*: the
//! `#[bif]` macro emits a `BifCostFn` (`fn(&[Term]) -> u32`) registered
//! alongside the BIF so the dispatch path charges reductions proportional to
//! the live input size (K3 Gap B, `docs/design/reduction-cost-model.md`). A
//! constant expression (`Literal`/`Path` and arithmetic over them) stays a
//! compile-time `cost` constant with no cost function.
//!
//! ## Deferred (with engineering reason)
//!
//! - `size(argN)` and `depth(argN)`: in-domain but absent. The one set of BIFs
//!   that needs a deep-term size charge (`phash2/1,2`, `binary_to_term/1,2` --
//!   reduction-cost-model Gap B residual 2) is served *not* by a `size(argN)`
//!   DSL primitive but by a post-hoc body-computed charge
//!   (`dreamvm_error::extra_reductions`): a pre-dispatch deep `size` walk would
//!   double the traversal the BIF body already does. So `size(argN)` stays
//!   deferred -- adding it would re-introduce that double-walk for the only
//!   consumer it would have. `depth(argN)` has no consumer at all.
//! - Operator precedence beyond left-to-right binary chains: unnecessary at
//!   v0.2; the existing grammar is sufficient for all v0.2 BIF cost
//!   expressions.
//! - Symbolic variable references without `arg` prefix (e.g. just `N`):
//!   deferred to v0.3 when cost expressions may reference non-arg variables.

use proc_macro2::{Literal, Span, TokenStream as TokenStream2};
use quote::{format_ident, quote};
use syn::Ident;

// ---------------------------------------------------------------------------
// AST
// ---------------------------------------------------------------------------

/// A parsed cost expression.
#[derive(Debug, Clone)]
pub(crate) enum CostExpr {
    /// A constant non-negative integer.
    Literal(u32),
    /// A `len(argN)` call (1-indexed N).
    Len(usize),
    /// `left + right`.
    Add(Box<CostExpr>, Box<CostExpr>),
    /// `left - right`.
    Sub(Box<CostExpr>, Box<CostExpr>),
    /// `left * right`.
    Mul(Box<CostExpr>, Box<CostExpr>),
    /// `left / right` (integer division; result is 0 if divisor is 0 -- "free BIF").
    Div(Box<CostExpr>, Box<CostExpr>),
    /// A const path (e.g. `SOME_FAMILY_COST`). Lowered verbatim into the
    /// generated cost fn body, so it must resolve to a `u32` const in scope.
    /// Lets BIF authors share one `const X: u32 = N` across a BIF family
    /// rather than repeat the literal at every #[bif(...)] site.
    Path(syn::Path),
}

impl CostExpr {
    /// Parse a DSL string into a `CostExpr`.
    ///
    /// Returns an error string on parse failure (callers convert to `syn::Error`).
    pub(crate) fn parse_dsl(input: &str) -> Result<Self, String> {
        let tokens = tokenize(input)?;
        let mut parser = TokenParser::new(tokens);
        let expr = parser.parse_expr()?;
        if !parser.is_done() {
            return Err(format!(
                "unexpected token after cost expression: {:?}",
                parser.peek()
            ));
        }
        Ok(expr)
    }

    /// Lower the `CostExpr` into a Rust `TokenStream2`.
    ///
    /// `param_names` maps the 1-indexed `argN` references to the actual
    /// Rust parameter name idents. The generated code uses the `_`-prefixed
    /// names that the cost function signature declares (to suppress unused
    /// warnings for constant costs).
    ///
    /// Returns `Err` if any `len(argN)` reference is out of range for the
    /// supplied `param_names` slice (which mirrors the BIF's Rust arity).
    /// This turns a DSL index error into a macro compile error with a span.
    pub(crate) fn to_token_stream(&self, param_names: &[Ident]) -> syn::Result<TokenStream2> {
        self.lower(param_names)
    }

    /// Return a constant token for use in `inventory::submit!{ BifRegistration { cost: ... } }`.
    ///
    /// For `Literal(n)` returns the integer literal; for `Path(p)` returns the
    /// path (must resolve to a `u32` const in the consumer crate's scope).
    /// For dynamic DSL expressions (`Len`, `Add`, etc.) returns `0u32` -- no
    /// current BIF crate uses DSL cost expressions in production; they appear
    /// only in compile-fail tests and documentation.
    pub(crate) fn to_static_cost_token(&self) -> TokenStream2 {
        match self {
            CostExpr::Literal(n) => {
                let lit = Literal::u32_suffixed(*n);
                quote! { #lit }
            }
            CostExpr::Path(path) => quote! { #path },
            // Dynamic DSL expressions are not constant; fall back to 0.
            // No production BIF uses a DSL cost expression.
            _ => quote! { 0u32 },
        }
    }

    /// Whether this expression references any `len(argN)` term, i.e. its value
    /// depends on the live arguments and cannot be folded to a compile-time
    /// constant. Such expressions need a runtime [`BifCostFn`] so the dispatch
    /// path can charge proportional to input size (K3 Gap B); constant
    /// expressions (`Literal`/`Path` and arithmetic over them) do not.
    pub(crate) fn is_dynamic(&self) -> bool {
        match self {
            CostExpr::Literal(_) | CostExpr::Path(_) => false,
            CostExpr::Len(_) => true,
            CostExpr::Add(l, r)
            | CostExpr::Sub(l, r)
            | CostExpr::Mul(l, r)
            | CostExpr::Div(l, r) => l.is_dynamic() || r.is_dynamic(),
        }
    }

    fn lower(&self, params: &[Ident]) -> syn::Result<TokenStream2> {
        match self {
            CostExpr::Literal(n) => {
                let lit = Literal::u32_suffixed(*n);
                Ok(quote! { #lit })
            }
            CostExpr::Len(idx) => {
                // 1-indexed in the DSL; 0-indexed in params.
                if *idx == 0 || *idx > params.len() {
                    // Out of range: hard compile error with span pointing at
                    // the macro call site. `idx == 0` is blocked at parse
                    // time (tokenizer rejects arg0); this branch handles
                    // argN where N > arity, which the tokenizer cannot catch
                    // (it does not know the arity).
                    return Err(syn::Error::new(
                        Span::call_site(),
                        format!(
                            "cost DSL `len(arg{idx})` is out of range: \
                             the BIF has {} parameter(s) (1-indexed)",
                            params.len()
                        ),
                    ));
                }
                // The cost function receives `_argN: &Term`. Use the
                // prefixed name to match the generated parameter name.
                let prefixed = format_ident!("_{}", params[*idx - 1]);
                Ok(quote! {
                    {
                        // len(argN): length of a list or binary term, walked
                        // over the live `Term` representation. The cost
                        // function borrows its args (`&Term`), so this matches
                        // on `&term.0` (the public `Repr`) rather than
                        // consuming the term. A proper or improper list counts
                        // its cons cells; a binary counts its bytes; a tuple
                        // counts its arity; a map (either the small sorted-Vec
                        // or the large HAMT shape) counts its key-value pairs,
                        // so `maps:keys/values` over a map argument size
                        // proportionally; any other term falls back to 1 (a
                        // non-zero base cost, so a BIF declared with
                        // `len(argN)` never charges zero).
                        match #prefixed.view() {
                            ::dreamvm_term::ReprView::Binary(__b) => {
                                ::core::cmp::min(__b.len(), u32::MAX as usize) as u32
                            }
                            ::dreamvm_term::ReprView::Tuple(__elems) => {
                                ::core::cmp::min(__elems.len(), u32::MAX as usize) as u32
                            }
                            ::dreamvm_term::ReprView::Map(__m) => {
                                ::core::cmp::min(__m.len(), u32::MAX as usize) as u32
                            }
                            ::dreamvm_term::ReprView::HamtMap(__m) => {
                                ::core::cmp::min(__m.len(), u32::MAX as usize) as u32
                            }
                            ::dreamvm_term::ReprView::Cons(_, _) => {
                                let mut __n: u32 = 0;
                                let mut __cur: &::dreamvm_term::Term = #prefixed;
                                while let ::dreamvm_term::ReprView::Cons(_, __cell_t) =
                                    __cur.view()
                                {
                                    __n = __n.saturating_add(1);
                                    __cur = __cell_t;
                                }
                                __n
                            }
                            _ => 1u32,
                        }
                    }
                })
            }
            CostExpr::Add(l, r) => {
                let l = l.lower(params)?;
                let r = r.lower(params)?;
                Ok(quote! { (#l).saturating_add(#r) })
            }
            CostExpr::Sub(l, r) => {
                let l = l.lower(params)?;
                let r = r.lower(params)?;
                Ok(quote! { (#l).saturating_sub(#r) })
            }
            CostExpr::Mul(l, r) => {
                let l = l.lower(params)?;
                let r = r.lower(params)?;
                Ok(quote! { (#l).saturating_mul(#r) })
            }
            CostExpr::Div(l, r) => {
                let l = l.lower(params)?;
                let r = r.lower(params)?;
                // Integer division; guard against divide-by-zero via
                // `checked_div` (returns 0 on a zero denominator -- a BIF
                // author bug; dividing by zero is nonsensical, so treat it as a
                // free BIF rather than panicking at runtime). This is separate
                // from the policy-level COST_MULTIPLIER_DENOMINATOR, which must
                // always be > 0 (use NUMERATOR = 0 to express a free pool, not
                // DENOMINATOR = 0).
                //
                // The numerator is parenthesised as `(#l)`: when `#l` lowers to
                // a block expression (e.g. the `len(argN)` `{ match ... }`),
                // a bare `{ ... } / d` is parsed by Rust as a block *statement*
                // followed by a stray `/`, which is a syntax error. The leading
                // `(` forces expression position -- the same guard `Add`/`Sub`/
                // `Mul` get for free from their `(#l).saturating_*` form.
                Ok(quote! {
                    (#l).checked_div(#r).unwrap_or(0u32)
                })
            }
            CostExpr::Path(path) => Ok(quote! { #path }),
        }
    }
}

// ---------------------------------------------------------------------------
// Tokenizer
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum DslToken {
    Number(u32),
    /// `len`
    Len,
    /// `arg` followed by a 1-indexed integer, e.g. `arg1` parsed as Arg(1).
    Arg(usize),
    Plus,
    Minus,
    Star,
    Slash,
    LParen,
    RParen,
}

fn tokenize(input: &str) -> Result<Vec<DslToken>, String> {
    let mut chars = input.chars().peekable();
    let mut tokens = Vec::new();

    while let Some(&ch) = chars.peek() {
        match ch {
            ' ' | '\t' | '\n' | '\r' => {
                chars.next();
            }
            '+' => {
                chars.next();
                tokens.push(DslToken::Plus);
            }
            '-' => {
                chars.next();
                tokens.push(DslToken::Minus);
            }
            '*' => {
                chars.next();
                tokens.push(DslToken::Star);
            }
            '/' => {
                chars.next();
                tokens.push(DslToken::Slash);
            }
            '(' => {
                chars.next();
                tokens.push(DslToken::LParen);
            }
            ')' => {
                chars.next();
                tokens.push(DslToken::RParen);
            }
            '0'..='9' => {
                let mut num_str = String::new();
                while let Some(&d) = chars.peek() {
                    if d.is_ascii_digit() {
                        num_str.push(d);
                        chars.next();
                    } else {
                        break;
                    }
                }
                let n = num_str
                    .parse::<u32>()
                    .map_err(|_| format!("cost literal `{num_str}` overflows u32"))?;
                tokens.push(DslToken::Number(n));
            }
            'a'..='z' | 'A'..='Z' | '_' => {
                let mut word = String::new();
                while let Some(&c) = chars.peek() {
                    if c.is_alphanumeric() || c == '_' {
                        word.push(c);
                        chars.next();
                    } else {
                        break;
                    }
                }
                match word.as_str() {
                    "len" => tokens.push(DslToken::Len),
                    w if w.starts_with("arg") => {
                        let idx_str = &w[3..];
                        let idx = idx_str.parse::<usize>().map_err(|_| {
                            format!("expected a positive integer after `arg` in `{w}`")
                        })?;
                        if idx == 0 {
                            return Err(
                                "`arg0` is not valid; arguments are 1-indexed in the cost DSL"
                                    .to_string(),
                            );
                        }
                        tokens.push(DslToken::Arg(idx));
                    }
                    other => {
                        return Err(format!(
                            "unknown identifier `{other}` in cost expression; \
                             valid identifiers: `len`, `arg1`, `arg2`, ..."
                        ));
                    }
                }
            }
            other => {
                return Err(format!("unexpected character `{other}` in cost expression"));
            }
        }
    }

    Ok(tokens)
}

// ---------------------------------------------------------------------------
// Recursive descent parser
// ---------------------------------------------------------------------------

struct TokenParser {
    tokens: Vec<DslToken>,
    pos: usize,
}

impl TokenParser {
    fn new(tokens: Vec<DslToken>) -> Self {
        Self { tokens, pos: 0 }
    }

    fn peek(&self) -> Option<&DslToken> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Option<DslToken> {
        if self.pos < self.tokens.len() {
            let tok = self.tokens[self.pos].clone();
            self.pos += 1;
            Some(tok)
        } else {
            None
        }
    }

    fn is_done(&self) -> bool {
        self.pos >= self.tokens.len()
    }

    /// expr := term (('+' | '-') term)*
    fn parse_expr(&mut self) -> Result<CostExpr, String> {
        let mut left = self.parse_term()?;
        loop {
            match self.peek() {
                Some(DslToken::Plus) => {
                    self.next();
                    let right = self.parse_term()?;
                    left = CostExpr::Add(Box::new(left), Box::new(right));
                }
                Some(DslToken::Minus) => {
                    self.next();
                    let right = self.parse_term()?;
                    left = CostExpr::Sub(Box::new(left), Box::new(right));
                }
                _ => break,
            }
        }
        Ok(left)
    }

    /// term := factor (('*' | '/') factor)*
    fn parse_term(&mut self) -> Result<CostExpr, String> {
        let mut left = self.parse_factor()?;
        loop {
            match self.peek() {
                Some(DslToken::Star) => {
                    self.next();
                    let right = self.parse_factor()?;
                    left = CostExpr::Mul(Box::new(left), Box::new(right));
                }
                Some(DslToken::Slash) => {
                    self.next();
                    let right = self.parse_factor()?;
                    left = CostExpr::Div(Box::new(left), Box::new(right));
                }
                _ => break,
            }
        }
        Ok(left)
    }

    /// factor := literal | call | '(' expr ')'
    fn parse_factor(&mut self) -> Result<CostExpr, String> {
        match self.peek().cloned() {
            Some(DslToken::Number(n)) => {
                self.next();
                Ok(CostExpr::Literal(n))
            }
            Some(DslToken::Len) => {
                self.next();
                // Expect '(' argN ')'
                match self.next() {
                    Some(DslToken::LParen) => {}
                    other => {
                        return Err(format!("expected `(` after `len`, got {:?}", other));
                    }
                }
                let idx = match self.next() {
                    Some(DslToken::Arg(n)) => n,
                    other => {
                        return Err(format!(
                            "expected `argN` inside `len(...)`, got {:?}",
                            other
                        ));
                    }
                };
                match self.next() {
                    Some(DslToken::RParen) => {}
                    other => {
                        return Err(format!("expected `)` after `len(argN`, got {:?}", other));
                    }
                }
                Ok(CostExpr::Len(idx))
            }
            Some(DslToken::LParen) => {
                self.next();
                let inner = self.parse_expr()?;
                match self.next() {
                    Some(DslToken::RParen) => {}
                    other => {
                        return Err(format!("expected `)` to close `(`, got {:?}", other));
                    }
                }
                Ok(inner)
            }
            other => Err(format!(
                "expected a cost factor (integer, `len(argN)`, or `(`), got {:?}",
                other
            )),
        }
    }
}

// ---------------------------------------------------------------------------
// Unit tests for the DSL parser
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &str) -> CostExpr {
        CostExpr::parse_dsl(s).unwrap_or_else(|e| panic!("parse failed: {e}"))
    }

    fn parse_err(s: &str) -> String {
        CostExpr::parse_dsl(s).expect_err("expected parse error")
    }

    #[test]
    fn literal_one() {
        matches!(parse("1"), CostExpr::Literal(1));
    }

    #[test]
    fn literal_zero() {
        matches!(parse("0"), CostExpr::Literal(0));
    }

    #[test]
    fn literal_large() {
        matches!(parse("65535"), CostExpr::Literal(65535));
    }

    #[test]
    fn len_arg1() {
        matches!(parse("len(arg1)"), CostExpr::Len(1));
    }

    #[test]
    fn len_arg2() {
        matches!(parse("len(arg2)"), CostExpr::Len(2));
    }

    #[test]
    fn len_div_literal() {
        let expr = parse("len(arg1) / 16");
        assert!(matches!(expr, CostExpr::Div(_, _)));
    }

    #[test]
    fn len_mul_len() {
        let expr = parse("len(arg1) * len(arg2)");
        assert!(matches!(expr, CostExpr::Mul(_, _)));
    }

    #[test]
    fn add_expr() {
        let expr = parse("1 + len(arg1)");
        assert!(matches!(expr, CostExpr::Add(_, _)));
    }

    #[test]
    fn sub_expr() {
        let expr = parse("len(arg1) - 1");
        assert!(matches!(expr, CostExpr::Sub(_, _)));
    }

    #[test]
    fn mul_literal() {
        let expr = parse("8 * len(arg1)");
        assert!(matches!(expr, CostExpr::Mul(_, _)));
    }

    #[test]
    fn parenthesised() {
        let expr = parse("(len(arg1) + 1) * 2");
        assert!(matches!(expr, CostExpr::Mul(_, _)));
    }

    #[test]
    fn whitespace_ignored() {
        // Same as len(arg1) / 16 but with extra spaces.
        let expr = parse("  len( arg1 )  /  16  ");
        assert!(matches!(expr, CostExpr::Div(_, _)));
    }

    #[test]
    fn arg0_is_error() {
        let err = parse_err("len(arg0)");
        assert!(err.contains("1-indexed"), "got: {err}");
    }

    #[test]
    fn unknown_ident_is_error() {
        let err = parse_err("size(arg1)");
        assert!(err.contains("unknown identifier"), "got: {err}");
    }

    #[test]
    fn unexpected_char_is_error() {
        let err = parse_err("len(arg1) % 16");
        assert!(err.contains("unexpected character"), "got: {err}");
    }

    #[test]
    fn missing_closing_paren_is_error() {
        let err = parse_err("len(arg1");
        assert!(!err.is_empty());
    }

    #[test]
    fn trailing_tokens_are_error() {
        // "1 2" -- trailing `2` should be caught.
        let err = CostExpr::parse_dsl("1 2").expect_err("expected error");
        assert!(err.contains("unexpected token"), "got: {err}");
    }
}
