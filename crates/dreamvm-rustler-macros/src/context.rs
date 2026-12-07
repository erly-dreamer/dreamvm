use std::collections::HashSet;

use heck::ToSnakeCase;
use proc_macro2::{Spacing, Span, TokenStream, TokenTree};
use quote::{ToTokens, quote};
use syn::{Data, Field, Fields, Ident, Lifetime, TypeParam, Variant};

use crate::RustlerAttr;

/// Shared, source-shaped information used by Rustler's derive families.
pub(crate) struct Context<'a> {
    pub attrs: Vec<RustlerAttr>,
    pub ident: &'a Ident,
    pub generics: &'a syn::Generics,
    pub lifetimes: Vec<Lifetime>,
    pub used_idents: HashSet<String>,
    pub used_lifetimes: HashSet<String>,
    pub type_parameters: Vec<TypeParam>,
    pub variants: Option<Vec<&'a Variant>>,
    pub struct_fields: Option<Vec<&'a Field>>,
    pub is_tuple_struct: bool,
    /// Path of the runtime crate the generated code names, such as
    /// `::rustler`. Generators interpolate it wherever they emit a runtime
    /// reference and never rewrite tokens that came from the caller.
    pub root: TokenStream,
}

fn collect_idents_and_lifetimes(
    tokens: TokenStream,
    idents: &mut HashSet<String>,
    lifetimes: &mut HashSet<String>,
) {
    let mut iter = tokens.into_iter().peekable();
    while let Some(tree) = iter.next() {
        match tree {
            TokenTree::Punct(punct)
                if punct.as_char() == '\'' && punct.spacing() == Spacing::Joint =>
            {
                if let Some(TokenTree::Ident(ident)) = iter.peek() {
                    let text = ident.to_string();
                    lifetimes.insert(Context::remove_raw(&text).to_owned());
                    let _ = iter.next();
                }
            }
            TokenTree::Ident(ident) => {
                let text = ident.to_string();
                idents.insert(Context::remove_raw(&text).to_owned());
            }
            TokenTree::Group(group) => {
                collect_idents_and_lifetimes(group.stream(), idents, lifetimes);
            }
            _ => {}
        }
    }
}

impl<'a> Context<'a> {
    pub fn from_ast(ast: &'a syn::DeriveInput, root: &TokenStream) -> syn::Result<Self> {
        let mut attrs = Vec::new();
        for attr in &ast.attrs {
            if attr.path().is_ident("rustler") {
                attrs.extend(Self::parse_rustler(attr)?);
            } else if attr.path().is_ident("tag") {
                attrs.push(RustlerAttr::Tag(Self::parse_string_attr(attr, "tag")?));
            } else if attr.path().is_ident("module") {
                let module = Self::parse_string_attr(attr, "module")?;
                attrs.push(RustlerAttr::Module(format!("Elixir.{module}")));
            }
        }

        if !Self::encode_decode_attr_set(&attrs) {
            attrs.push(RustlerAttr::Encode);
            attrs.push(RustlerAttr::Decode);
        }

        let variants = match &ast.data {
            Data::Enum(data_enum) => Some(data_enum.variants.iter().collect()),
            _ => None,
        };
        let struct_fields = match &ast.data {
            Data::Struct(data_struct) => Some(data_struct.fields.iter().collect()),
            _ => None,
        };
        let is_tuple_struct = matches!(
            &ast.data,
            Data::Struct(data_struct) if matches!(data_struct.fields, Fields::Unnamed(_))
        );
        let lifetimes: Vec<Lifetime> = ast
            .generics
            .params
            .iter()
            .filter_map(|parameter| match parameter {
                syn::GenericParam::Lifetime(lifetime) => Some(lifetime.lifetime.clone()),
                _ => None,
            })
            .collect();
        let type_parameters = ast
            .generics
            .params
            .iter()
            .filter_map(|parameter| match parameter {
                syn::GenericParam::Type(parameter) => Some(parameter.clone()),
                _ => None,
            })
            .collect();
        let mut used_idents = HashSet::new();
        let mut used_lifetimes = HashSet::new();
        collect_idents_and_lifetimes(ast.to_token_stream(), &mut used_idents, &mut used_lifetimes);

        Ok(Self {
            attrs,
            ident: &ast.ident,
            generics: &ast.generics,
            lifetimes,
            used_idents,
            used_lifetimes,
            type_parameters,
            variants,
            struct_fields,
            is_tuple_struct,
            root: root.clone(),
        })
    }

    pub fn fresh_ident(&self, base: &str, span: Span) -> Ident {
        let mut candidate = base.to_owned();
        let mut suffix = 0_usize;
        while self.used_idents.contains(&candidate) {
            candidate = format!("{base}_{suffix}");
            suffix += 1;
        }
        Ident::new(&candidate, span)
    }

    pub fn atoms_module_name(&self, span: Span) -> Ident {
        self.fresh_ident("__rustler_atoms", span)
    }

    pub fn encode(&self) -> bool {
        self.attrs
            .iter()
            .any(|attr| matches!(attr, RustlerAttr::Encode))
    }

    pub fn decode(&self) -> bool {
        self.attrs
            .iter()
            .any(|attr| matches!(attr, RustlerAttr::Decode))
    }

    pub fn field_atoms(&self) -> syn::Result<Vec<TokenStream>> {
        self.struct_fields
            .as_ref()
            .expect("caller validates a struct")
            .iter()
            .enumerate()
            .map(|(index, field)| {
                let ident = field.ident.as_ref().ok_or_else(|| {
                    syn::Error::new_spanned(
                        field,
                        "this Rustler derive requires named struct fields",
                    )
                })?;
                let atom_fun = Self::field_atom_fun(index);
                let ident_string = ident.to_string();
                let atom_name = Self::remove_raw(&ident_string);
                Ok(quote! {
                    #atom_fun = #atom_name,
                })
            })
            .collect()
    }

    pub fn field_atom_fun(index: usize) -> Ident {
        Ident::new(&format!("atom_field_{index}"), Span::call_site())
    }

    pub fn escape_ident_with_index(ident: &str, index: usize, infix: &str) -> Ident {
        Ident::new(
            &format!("rustler_{infix}_field_{index}_{}", Self::remove_raw(ident)),
            Span::call_site(),
        )
    }

    pub fn escape_ident(ident: &str, infix: &str) -> Ident {
        Ident::new(
            &format!("rustler_{infix}_field_{}", Self::remove_raw(ident)),
            Span::call_site(),
        )
    }

    pub fn ident_to_atom_fun(ident: &Ident) -> Ident {
        let atom_name = ident.to_string().to_snake_case();
        let atom_name = Self::remove_raw(&atom_name);
        Ident::new(&format!("atom_{atom_name}"), Span::call_site())
    }

    pub fn ident_to_atom_name(ident: &Ident) -> String {
        ident.to_string().to_snake_case()
    }

    pub fn remove_raw(ident: &str) -> &str {
        ident.strip_prefix("r#").unwrap_or(ident)
    }

    fn encode_decode_attr_set(attrs: &[RustlerAttr]) -> bool {
        attrs
            .iter()
            .any(|attr| matches!(attr, RustlerAttr::Encode | RustlerAttr::Decode))
    }

    fn parse_rustler(attr: &syn::Attribute) -> syn::Result<Vec<RustlerAttr>> {
        let mut attrs = Vec::new();
        match &attr.meta {
            syn::Meta::List(_) => attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("encode") {
                    attrs.push(RustlerAttr::Encode);
                    Ok(())
                } else if meta.path.is_ident("decode") {
                    attrs.push(RustlerAttr::Decode);
                    Ok(())
                } else {
                    Err(meta
                        .error("unsupported Rustler derive option; expected `encode` or `decode`"))
                }
            })?,
            _ => {
                return Err(syn::Error::new_spanned(
                    attr,
                    "Rustler derive options must use `#[rustler(encode)]`, `#[rustler(decode)]`, or both",
                ));
            }
        }
        Ok(attrs)
    }

    fn parse_string_attr(attr: &syn::Attribute, name: &str) -> syn::Result<String> {
        let syn::Meta::NameValue(name_value) = &attr.meta else {
            return Err(syn::Error::new_spanned(
                attr,
                format!("`#[{name}]` must be written as `#[{name} = \"...\"]`"),
            ));
        };
        let syn::Expr::Lit(expression) = &name_value.value else {
            return Err(syn::Error::new_spanned(
                &name_value.value,
                format!("`#[{name}]` requires a string literal"),
            ));
        };
        let syn::Lit::Str(value) = &expression.lit else {
            return Err(syn::Error::new_spanned(
                &expression.lit,
                format!("`#[{name}]` requires a string literal"),
            ));
        };
        Ok(value.value())
    }
}
