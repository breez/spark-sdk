use proc_macro::TokenStream;
use quote::{quote, quote_spanned};
use syn::{
    DeriveInput, GenericArgument, Ident, Path, PathArguments, Result, Token, Type, parenthesized,
    parse::{Parse, ParseStream},
    parse_macro_input,
    punctuated::Punctuated,
};

/// `#[derive_from(Source)]` or `#[derive_from(Source, ignore(a, b))]`. The `ignore`
/// list names the source fields the target leaves out on purpose: every other source
/// field must have a target field, so a field added to the source fails the build.
struct FromAttr {
    source_type: Path,
    ignored: Vec<Ident>,
}

impl Parse for FromAttr {
    fn parse(input: ParseStream) -> Result<Self> {
        let source_type: Path = input.parse()?;
        let mut ignored = Vec::new();
        if input.parse::<Option<Token![,]>>()?.is_some() && !input.is_empty() {
            let keyword: Ident = input.parse()?;
            if keyword != "ignore" {
                return Err(syn::Error::new_spanned(keyword, "expected `ignore(...)`"));
            }
            let content;
            parenthesized!(content in input);
            ignored = Punctuated::<Ident, Token![,]>::parse_terminated(&content)?
                .into_iter()
                .collect();
            input.parse::<Option<Token![,]>>()?;
        }
        Ok(FromAttr {
            source_type,
            ignored,
        })
    }
}

pub fn derive_from(attr: TokenStream, item: TokenStream) -> TokenStream {
    // Parse the attribute to get the source type name
    let attr = parse_macro_input!(attr as FromAttr);
    let source_type = attr.source_type;
    let ignored = attr.ignored;

    // Parse the annotated item
    let input = parse_macro_input!(item as DeriveInput);
    let target_name = &input.ident;

    // Generate implementation based on type
    let implementation = match &input.data {
        syn::Data::Struct(syn::DataStruct {
            fields: syn::Fields::Named(fields),
            ..
        }) => generate_named_struct_impl(&source_type, target_name, fields, &ignored),
        _ if !ignored.is_empty() => {
            return syn::Error::new_spanned(
                &ignored[0],
                "`ignore` only applies to structs with named fields",
            )
            .to_compile_error()
            .into();
        }
        syn::Data::Struct(data_struct) => {
            generate_struct_impl(source_type, target_name, data_struct)
        }
        syn::Data::Enum(data_enum) => generate_enum_impl(source_type, target_name, data_enum),
        _ => {
            return syn::Error::new_spanned(
                input.ident,
                "derive_from can only be used with structs or enums",
            )
            .to_compile_error()
            .into();
        }
    };

    // Combine the original item with the implementation
    let expanded = quote! {
        #input

        #implementation
    };

    expanded.into()
}

/// Check if a type is an Option<T>
fn is_option_type(ty: &Type) -> bool {
    if let Type::Path(type_path) = ty
        && type_path.path.segments.len() == 1
    {
        return type_path.path.segments[0].ident == "Option";
    }
    false
}

/// Check if a type is a Vec<T>
fn is_vec_type(ty: &Type) -> bool {
    if let Type::Path(type_path) = ty
        && type_path.path.segments.len() == 1
    {
        return type_path.path.segments[0].ident == "Vec";
    }
    false
}

fn is_option_vec_type(ty: &Type) -> bool {
    if let Type::Path(type_path) = ty
        && type_path.path.segments.len() == 1
        && type_path.path.segments[0].ident == "Option"
        && let PathArguments::AngleBracketed(angle_bracketed_args) =
            &type_path.path.segments[0].arguments
        && angle_bracketed_args.args.len() == 1
        && let GenericArgument::Type(inner_type) = &angle_bracketed_args.args[0]
        && is_vec_type(inner_type)
    {
        return true;
    }

    false
}

/// Destructures the source with no `..`, so a source field the target does not name
/// (and `ignore` does not list) is a compile error rather than a value dropped silently.
fn generate_named_struct_impl(
    source_type: &Path,
    target_name: &Ident,
    fields: &syn::FieldsNamed,
    ignored: &[Ident],
) -> proc_macro2::TokenStream {
    let field_names: Vec<_> = fields.named.iter().map(|f| &f.ident).collect();
    let field_conversions = fields.named.iter().map(|field| {
        let field_name = &field.ident;
        let value = convert(quote! { #field_name }, &field.ty);
        quote! { #field_name: #value }
    });

    // Spanned on the target so a missing field is reported against it by name, where a
    // pattern spanned on the macro call reports only "inaccessible fields".
    let pattern = quote_spanned! {target_name.span()=>
        #source_type { #(#field_names,)* #(#ignored: _,)* }
    };

    quote! {
        impl From<#source_type> for #target_name {
            fn from(source: #source_type) -> Self {
                let #pattern = source;
                Self {
                    #(#field_conversions),*
                }
            }
        }
    }
}

fn convert(value: proc_macro2::TokenStream, ty: &Type) -> proc_macro2::TokenStream {
    if is_option_vec_type(ty) {
        quote! { #value.map(|v| v.into_iter().map(Into::into).collect()) }
    } else if is_option_type(ty) {
        quote! { #value.map(Into::into) }
    } else if is_vec_type(ty) {
        quote! { #value.into_iter().map(Into::into).collect() }
    } else {
        quote! { #value.into() }
    }
}

fn generate_struct_impl(
    source_type: Path,
    target_name: &Ident,
    data_struct: &syn::DataStruct,
) -> proc_macro2::TokenStream {
    match &data_struct.fields {
        syn::Fields::Named(fields) => {
            generate_named_struct_impl(&source_type, target_name, fields, &[])
        }
        syn::Fields::Unnamed(fields) => {
            let field_names: Vec<_> = (0..fields.unnamed.len())
                .map(|i| syn::Ident::new(&format!("field{i}"), target_name.span()))
                .collect();
            let field_conversions = fields
                .unnamed
                .iter()
                .zip(&field_names)
                .map(|(field, name)| convert(quote! { #name }, &field.ty));

            quote! {
                impl From<#source_type> for #target_name {
                    fn from(source: #source_type) -> Self {
                        let #source_type(#(#field_names),*) = source;
                        Self(
                            #(#field_conversions),*
                        )
                    }
                }
            }
        }
        syn::Fields::Unit => {
            quote! {
                impl From<#source_type> for #target_name {
                    fn from(source: #source_type) -> Self {
                        let #source_type = source;
                        Self
                    }
                }
            }
        }
    }
}

fn generate_enum_impl(
    source_type: Path,
    target_name: &Ident,
    data_enum: &syn::DataEnum,
) -> proc_macro2::TokenStream {
    let variant_conversions = data_enum.variants.iter().map(|variant| {
        let variant_name = &variant.ident;

        match &variant.fields {
            syn::Fields::Named(fields) => {
                let field_names: Vec<_> = fields.named.iter().map(|f| &f.ident).collect();
                let field_conversions = fields.named.iter().map(|field| {
                    let field_name = &field.ident;

                    // Handle different container types
                    if is_option_vec_type(&field.ty) {
                        quote! { #field_name: #field_name.map(|v| v.into_iter().map(Into::into).collect()) }
                    } else if is_option_type(&field.ty) {
                        quote! { #field_name: #field_name.map(Into::into) }
                    } else if is_vec_type(&field.ty) {
                        quote! { #field_name: #field_name.into_iter().map(Into::into).collect() }
                    } else {
                        quote! { #field_name: #field_name.into() }
                    }
                });

                quote! {
                    #source_type::#variant_name { #(#field_names),* } => #target_name::#variant_name {
                        #(#field_conversions),*
                    }
                }
            }
            syn::Fields::Unnamed(fields) => {
                let field_count = fields.unnamed.len();
                let field_names: Vec<_> = (0..field_count)
                    .map(|i| syn::Ident::new(&format!("field{}", i), variant_name.span()))
                    .collect();

                let field_conversions = fields.unnamed.iter().enumerate().map(|(i, field)| {
                    let field_name = &field_names[i];

                    if is_option_type(&field.ty) {
                        quote! { #field_name.map(Into::into) }
                    } else if is_vec_type(&field.ty) {
                        quote! { #field_name.into_iter().map(Into::into).collect() }
                    } else {
                        quote! { #field_name.into() }
                    }
                });

                quote! {
                    #source_type::#variant_name(#(#field_names),*) => #target_name::#variant_name(
                        #(#field_conversions),*
                    )
                }
            }
            syn::Fields::Unit => {
                quote! {
                    #source_type::#variant_name => #target_name::#variant_name
                }
            }
        }
    });

    quote! {
        impl From<#source_type> for #target_name {
            fn from(source: #source_type) -> Self {
                match source {
                    #(#variant_conversions),*
                }
            }
        }
    }
}
