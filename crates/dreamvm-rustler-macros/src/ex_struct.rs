use proc_macro2::{Span, TokenStream};
use quote::{quote, quote_spanned};
use syn::{Data, Field, Ident, spanned::Spanned};

use crate::RustlerAttr;
use crate::context::Context;

pub(crate) fn transcoder_decorator(
    ast: &syn::DeriveInput,
    root: &TokenStream,
    add_exception: bool,
) -> syn::Result<TokenStream> {
    let ctx = Context::from_ast(ast, root)?;
    let derive_name = if add_exception {
        "NifException"
    } else {
        "NifStruct"
    };
    let (Data::Struct(data), Some(fields)) = (&ast.data, ctx.struct_fields.as_deref()) else {
        return Err(syn::Error::new_spanned(
            ast,
            format!("{derive_name} can only be derived for a struct"),
        ));
    };
    if ctx.is_tuple_struct {
        return Err(syn::Error::new_spanned(
            &data.fields,
            format!("{derive_name} requires named fields or a unit struct"),
        ));
    }
    let module = ctx
        .attrs
        .iter()
        .find_map(|attr| match attr {
            RustlerAttr::Module(module) => Some(module),
            _ => None,
        })
        .ok_or_else(|| {
            syn::Error::new_spanned(
                ast,
                format!("{derive_name} requires `#[module = \"Module.Name\"]`"),
            )
        })?;
    for field in fields {
        if let Some(ident) = &field.ident {
            let ident_string = ident.to_string();
            let wire_key = Context::remove_raw(&ident_string);
            if wire_key == "__struct__" {
                return Err(syn::Error::new_spanned(
                    field,
                    format!(
                        "{derive_name} cannot declare a field named `__struct__` \
                         (reserved for Elixir struct metadata)"
                    ),
                ));
            }
            if add_exception && wire_key == "__exception__" {
                return Err(syn::Error::new_spanned(
                    field,
                    "NifException cannot declare a field named `__exception__` \
                     (reserved for Elixir exception metadata)",
                ));
            }
        }
    }
    let field_atoms = ctx.field_atoms()?;
    let atoms_module_name = ctx.atoms_module_name(Span::call_site());
    let mut atom_defs = vec![
        quote! { atom_meta_struct = "__struct__", },
        quote! { atom_meta_module = #module, },
    ];
    if add_exception {
        atom_defs.push(quote! { atom_meta_exception = "__exception__", });
    }
    atom_defs.extend(field_atoms);
    let atoms_module = crate::encode_decode_templates::atoms_module_decl(
        &ctx.root,
        &atoms_module_name,
        &atom_defs,
    );
    let decoder = if ctx.decode() {
        gen_decoder(&ctx, fields, &atoms_module_name, atoms_module.clone())?
    } else {
        TokenStream::new()
    };
    let encoder = if ctx.encode() {
        gen_encoder(
            &ctx,
            fields,
            &atoms_module_name,
            atoms_module,
            add_exception,
        )?
    } else {
        TokenStream::new()
    };

    Ok(quote! {
        const _: () = {
            #decoder
            #encoder
        };
    })
}

fn gen_decoder(
    ctx: &Context<'_>,
    fields: &[&Field],
    atoms_module_name: &Ident,
    atoms_module: TokenStream,
) -> syn::Result<TokenStream> {
    let root = &ctx.root;
    let struct_name = ctx.ident;
    let struct_name_string = struct_name.to_string();
    let mut assignments = Vec::with_capacity(fields.len());
    let mut field_defs = Vec::with_capacity(fields.len());
    for (index, field) in fields.iter().enumerate() {
        let ident = field.ident.as_ref().ok_or_else(|| {
            syn::Error::new_spanned(field, "Elixir struct derives require named fields")
        })?;
        let atom_fun = Context::field_atom_fun(index);
        let variable = Context::escape_ident_with_index(&ident.to_string(), index, "struct");
        assignments.push(quote_spanned! { field.span() =>
            let #variable = try_decode_field(term, #atoms_module_name::#atom_fun())?;
        });
        field_defs.push(quote! { #ident: #variable });
    }

    Ok(crate::encode_decode_templates::decoder(
        ctx,
        atoms_module,
        quote! {
            fn try_decode_field<'a, T>(
                term: #root::Term<'a>,
                field: #root::Atom,
            ) -> #root::NifResult<T>
            where
                T: #root::Decoder<'a>,
            {
                match #root::Decoder::decode(term.map_get(&field)?) {
                    Err(_) => Err(#root::Error::RaiseTerm(Box::new(format!(
                        "Could not decode field :{:?} on %{}{{}}",
                        field,
                        #struct_name_string
                    )))),
                    Ok(value) => Ok(value),
                }
            }

            let module: #root::types::atom::Atom =
                term.map_get(#atoms_module_name::atom_meta_struct())?.decode()?;
            if module != #atoms_module_name::atom_meta_module() {
                return Err(#root::Error::RaiseAtom("invalid_struct"));
            }

            #(#assignments)*
            Ok(#struct_name { #(#field_defs),* })
        },
    ))
}

fn gen_encoder(
    ctx: &Context<'_>,
    fields: &[&Field],
    atoms_module_name: &Ident,
    atoms_module: TokenStream,
    add_exception: bool,
) -> syn::Result<TokenStream> {
    let root = &ctx.root;
    let mut keys =
        vec![quote! { #root::Encoder::encode(&#atoms_module_name::atom_meta_struct(), env) }];
    let mut values =
        vec![quote! { #root::Encoder::encode(&#atoms_module_name::atom_meta_module(), env) }];
    if add_exception {
        keys.push(
            quote! { #root::Encoder::encode(&#atoms_module_name::atom_meta_exception(), env) },
        );
        values.push(quote! { #root::Encoder::encode(&true, env) });
    }
    for (index, field) in fields.iter().enumerate() {
        let ident = field.ident.as_ref().ok_or_else(|| {
            syn::Error::new_spanned(field, "Elixir struct derives require named fields")
        })?;
        let atom_fun = Context::field_atom_fun(index);
        keys.push(quote! { #root::Encoder::encode(&#atoms_module_name::#atom_fun(), env) });
        values.push(quote! { #root::Encoder::encode(&self.#ident, env) });
    }

    Ok(crate::encode_decode_templates::encoder(
        ctx,
        atoms_module,
        quote! {
            #root::Term::map_from_term_arrays(
                env,
                &[#(#keys),*],
                &[#(#values),*],
            )
            .unwrap()
        },
    ))
}
