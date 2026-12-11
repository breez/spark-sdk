use proc_macro::TokenStream;
use quote::quote;
use syn::ext::IdentExt;
use syn::{Data, DeriveInput, Fields, Type, parse_macro_input};

pub fn redacted_debug(item: TokenStream) -> TokenStream {
    let input = parse_macro_input!(item as DeriveInput);
    let name = &input.ident;
    let Data::Struct(data) = &input.data else {
        return error(
            name,
            "RedactedDebug only applies to structs with named fields",
        );
    };
    let Fields::Named(fields) = &data.fields else {
        return error(
            name,
            "RedactedDebug only applies to structs with named fields",
        );
    };

    let mut redacts_any = false;
    let entries: Vec<_> = fields
        .named
        .iter()
        .map(|field| {
            let ident = &field.ident;
            let label = ident.as_ref().map(|i| i.unraw().to_string());
            if field.attrs.iter().any(|a| a.path().is_ident("redact")) {
                redacts_any = true;
                if is_option(&field.ty) {
                    quote! { .field(#label, &self.#ident.as_ref().map(|_| "<redacted>")) }
                } else {
                    quote! { .field(#label, &"<redacted>") }
                }
            } else {
                quote! { .field(#label, &self.#ident) }
            }
        })
        .collect();
    if !redacts_any {
        return error(
            name,
            "no field is marked `#[redact]`: derive `Debug` instead",
        );
    }

    let label = name.to_string();
    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();
    quote! {
        #[automatically_derived]
        impl #impl_generics ::core::fmt::Debug for #name #ty_generics #where_clause {
            fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                f.debug_struct(#label) #(#entries)* .finish()
            }
        }
    }
    .into()
}

fn is_option(ty: &Type) -> bool {
    matches!(ty, Type::Path(p) if p.path.segments.last().is_some_and(|s| s.ident == "Option"))
}

fn error(name: &syn::Ident, message: &str) -> TokenStream {
    syn::Error::new_spanned(name, message)
        .to_compile_error()
        .into()
}
