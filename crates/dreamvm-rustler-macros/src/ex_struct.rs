use proc_macro2::{Span, TokenStream};
use quote::{quote, quote_spanned};
use syn::{Data, Field, Fields, Ident, spanned::Spanned};

use crate::RustlerAttr;
use crate::context::Context;

pub(crate) fn transcoder_decorator(
    ast: &syn::DeriveInput,
    add_exception: bool,
) -> syn::Result<TokenStream> {
    let ctx = Context::from_ast(ast)?;
    let derive_name = if add_exception {
        "NifException"
    } else {
        "NifStruct"
    };
    let fields = match &ast.data {
        Data::Struct(data) => match &data.fields {
            Fields::Named(_) | Fields::Unit => ctx.struct_fields.as_deref().unwrap_or_default(),
            Fields::Unnamed(_) => {
                return Err(syn::Error::new_spanned(
                    &data.fields,
                    format!("{derive_name} requires named fields or a unit struct"),
                ));
            }
        },
        _ => {
            return Err(syn::Error::new_spanned(
                ast,
                format!("{derive_name} can only be derived for a struct"),
            ));
        }
    };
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
    let field_atoms = ctx.field_atoms()?;
    let exception_atom = add_exception.then(|| {
        quote! {
            atom_meta_exception = "__exception__",
        }
    });
    let atoms_module_name = ctx.atoms_module_name(Span::call_site());
    let decoder = if ctx.decode() {
        gen_decoder(&ctx, fields, &atoms_module_name)?
    } else {
        TokenStream::new()
    };
    let encoder = if ctx.encode() {
        gen_encoder(&ctx, fields, &atoms_module_name, add_exception)?
    } else {
        TokenStream::new()
    };

    Ok(quote! {
        const _: () = {
            #[allow(non_snake_case)]
            mod #atoms_module_name {
                ::rustler::atoms! {
                    atom_meta_struct = "__struct__",
                    atom_meta_module = #module,
                    #exception_atom
                    #(#field_atoms)*
                }
            }

            #decoder
            #encoder
        };
    })
}

fn gen_decoder(
    ctx: &Context<'_>,
    fields: &[&Field],
    atoms_module_name: &Ident,
) -> syn::Result<TokenStream> {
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
        quote! {
            use ::rustler::Encoder;

            fn try_decode_field<'a, T>(
                term: ::rustler::Term<'a>,
                field: ::rustler::Atom,
            ) -> ::rustler::NifResult<T>
            where
                T: ::rustler::Decoder<'a>,
            {
                use ::rustler::Encoder;
                match ::rustler::Decoder::decode(term.map_get(&field)?) {
                    Err(_) => Err(::rustler::Error::RaiseTerm(Box::new(format!(
                        "Could not decode field :{:?} on %{}{{}}",
                        field,
                        #struct_name_string
                    )))),
                    Ok(value) => Ok(value),
                }
            }

            let module: ::rustler::types::atom::Atom =
                term.map_get(#atoms_module_name::atom_meta_struct())?.decode()?;
            if module != #atoms_module_name::atom_meta_module() {
                return Err(::rustler::Error::RaiseAtom("invalid_struct"));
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
    add_exception: bool,
) -> syn::Result<TokenStream> {
    let mut keys =
        vec![quote! { ::rustler::Encoder::encode(&#atoms_module_name::atom_meta_struct(), env) }];
    let mut values =
        vec![quote! { ::rustler::Encoder::encode(&#atoms_module_name::atom_meta_module(), env) }];
    if add_exception {
        keys.push(
            quote! { ::rustler::Encoder::encode(&#atoms_module_name::atom_meta_exception(), env) },
        );
        values.push(quote! { ::rustler::Encoder::encode(&true, env) });
    }
    for (index, field) in fields.iter().enumerate() {
        let ident = field.ident.as_ref().ok_or_else(|| {
            syn::Error::new_spanned(field, "Elixir struct derives require named fields")
        })?;
        let atom_fun = Context::field_atom_fun(index);
        keys.push(quote! { ::rustler::Encoder::encode(&#atoms_module_name::#atom_fun(), env) });
        values.push(quote! { ::rustler::Encoder::encode(&self.#ident, env) });
    }

    Ok(crate::encode_decode_templates::encoder(
        ctx,
        quote! {
            ::rustler::Term::map_from_term_arrays(
                env,
                &[#(#keys),*],
                &[#(#values),*],
            )
            .unwrap()
        },
    ))
}
