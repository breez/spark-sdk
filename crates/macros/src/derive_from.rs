use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::{format_ident, quote, quote_spanned};
use syn::{DeriveInput, Fields, GenericArgument, Path, PathArguments, Type, parse_macro_input};

pub fn derive_from(attr: TokenStream, item: TokenStream) -> TokenStream {
    let source_type = parse_macro_input!(attr as Path);
    let input = parse_macro_input!(item as DeriveInput);
    let target_name = &input.ident;
    let source = pattern_path(&source_type);

    let body = match &input.data {
        syn::Data::Struct(data_struct) => {
            let (pattern, value) = destructure(
                &quote! { #source },
                &quote! { Self },
                &data_struct.fields,
                target_name.span(),
            );
            quote! {
                let #pattern = source;
                #value
            }
        }
        syn::Data::Enum(data_enum) => {
            let arms = data_enum.variants.iter().map(|variant| {
                let name = &variant.ident;
                let (pattern, value) = destructure(
                    &quote! { #source::#name },
                    &quote! { Self::#name },
                    &variant.fields,
                    name.span(),
                );
                quote! { #pattern => #value }
            });
            quote! {
                match source {
                    #(#arms),*
                }
            }
        }
        syn::Data::Union(_) => {
            return syn::Error::new_spanned(
                target_name,
                "derive_from can only be used with structs or enums",
            )
            .to_compile_error()
            .into();
        }
    };

    quote! {
        #input

        impl From<#source_type> for #target_name {
            fn from(source: #source_type) -> Self {
                #body
            }
        }
    }
    .into()
}

/// The source path as a pattern needs it: generic arguments take a turbofish there.
fn pattern_path(path: &Path) -> Path {
    let mut path = path.clone();
    for segment in &mut path.segments {
        if let PathArguments::AngleBracketed(args) = &mut segment.arguments {
            args.colon2_token = Some(syn::Token![::](Span::call_site()));
        }
    }
    path
}

/// A pattern that takes the source apart with no `..`, so a source field the target does
/// not name is a compile error, and the expression that builds the target from the parts.
/// The pattern is spanned on the target or variant name: spanned on the macro call, a
/// missing field is reported only as "inaccessible fields".
fn destructure(
    source: &TokenStream2,
    target: &TokenStream2,
    fields: &Fields,
    span: Span,
) -> (TokenStream2, TokenStream2) {
    match fields {
        Fields::Named(fields) => {
            let names: Vec<_> = fields.named.iter().map(|f| &f.ident).collect();
            let values = fields.named.iter().map(|field| {
                let name = &field.ident;
                let value = convert(&quote! { #name }, &field.ty);
                quote! { #name: #value }
            });
            (
                quote_spanned! {span=> #source { #(#names),* } },
                quote! { #target { #(#values),* } },
            )
        }
        Fields::Unnamed(fields) => {
            let names: Vec<_> = (0..fields.unnamed.len())
                .map(|i| format_ident!("field{i}", span = span))
                .collect();
            let values = fields
                .unnamed
                .iter()
                .zip(&names)
                .map(|(field, name)| convert(&quote! { #name }, &field.ty));
            (
                quote_spanned! {span=> #source(#(#names),*) },
                quote! { #target(#(#values),*) },
            )
        }
        Fields::Unit => (quote! { #source }, quote! { #target }),
    }
}

fn convert(value: &TokenStream2, ty: &Type) -> TokenStream2 {
    match single_generic(ty) {
        Some(("Option", inner)) if single_generic(inner).is_some_and(|(name, _)| name == "Vec") => {
            quote! { #value.map(|v| v.into_iter().map(Into::into).collect()) }
        }
        Some(("Option", _)) => quote! { #value.map(Into::into) },
        Some(("Vec", _)) => quote! { #value.into_iter().map(Into::into).collect() },
        _ => quote! { #value.into() },
    }
}

/// For a one-segment `Option<T>` or `Vec<T>`, its name and `T`.
fn single_generic(ty: &Type) -> Option<(&'static str, &Type)> {
    let Type::Path(type_path) = ty else {
        return None;
    };
    if type_path.path.segments.len() != 1 {
        return None;
    }
    let segment = &type_path.path.segments[0];
    let name = ["Option", "Vec"]
        .into_iter()
        .find(|name| segment.ident == name)?;
    let PathArguments::AngleBracketed(args) = &segment.arguments else {
        return None;
    };
    match args.args.first() {
        Some(GenericArgument::Type(inner)) if args.args.len() == 1 => Some((name, inner)),
        _ => None,
    }
}
