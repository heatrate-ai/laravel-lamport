//! The `Event` derive of Lamport for Laravel. Applications use it as `lamport::Event`.

use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::{quote, quote_spanned};
use syn::ext::IdentExt;
use syn::spanned::Spanned;
use syn::{Data, DeriveInput, Field, Fields, LitStr, Meta, parse_macro_input};

/// Implements [`Event`](trait@lamport::Event) for a struct: its stored name and its tags.
///
/// The name is the type's name unless `#[lamport(name = "...")]` sets another; keep it fixed
/// once events are stored, since stored events are found by it. Each field marked `#[tag]`
/// becomes a tag whose key is the field's name, or the key `#[tag(key = "...")]` gives, and
/// whose value is the field's `Display` output. Serialization is serde's: derive `Serialize` and
/// `Deserialize` too.
///
/// The derive generates the `Event` impl and nothing else.
///
/// # Examples
///
/// ```
/// use serde::{Deserialize, Serialize};
///
/// #[derive(Serialize, Deserialize, lamport::Event)]
/// #[lamport(name = "StudentSubscribed")]
/// struct Subscribed {
///     #[tag]
///     course: String,
///     #[tag(key = "student")]
///     student_id: u64,
///     seats_left: u32,
/// }
/// ```
///
/// expands to
///
/// ```
/// # use serde::{Deserialize, Serialize};
/// # #[derive(Serialize, Deserialize)]
/// # struct Subscribed { course: String, student_id: u64, seats_left: u32 }
/// impl ::lamport::Event for Subscribed {
///     const NAME: &'static str = "StudentSubscribed";
///
///     fn tags(&self) -> ::lamport::Result<::std::vec::Vec<::lamport::Tag>> {
///         ::core::result::Result::Ok(::std::vec![
///             ::lamport::Tag::new("course", ::std::string::ToString::to_string(&self.course))?,
///             ::lamport::Tag::new("student", ::std::string::ToString::to_string(&self.student_id))?,
///         ])
///     }
/// }
/// ```
#[proc_macro_derive(Event, attributes(lamport, tag))]
pub fn derive_event(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    expand(&input).unwrap_or_else(syn::Error::into_compile_error).into()
}

/// Returns the `Event` impl for `input`.
///
/// # Errors
///
/// Returns the error to show at the offending token: an enum, a union, a tuple struct, or an
/// unknown attribute.
fn expand(input: &DeriveInput) -> syn::Result<TokenStream2> {
    let ident = &input.ident;
    let mut name = LitStr::new(&ident.unraw().to_string(), ident.span());
    for attr in input.attrs.iter().filter(|attr| attr.path().is_ident("lamport")) {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("name") {
                name = meta.value()?.parse()?;
                Ok(())
            } else {
                Err(meta.error("unknown `lamport` attribute; expected `name = \"...\"`"))
            }
        })?;
    }

    let fields: Vec<&Field> = match &input.data {
        Data::Struct(data) => match &data.fields {
            Fields::Named(fields) => fields.named.iter().collect(),
            Fields::Unit => Vec::new(),
            Fields::Unnamed(fields) => {
                return Err(syn::Error::new(
                    fields.span(),
                    "`#[derive(Event)]` needs named fields: tag keys come from field names",
                ));
            }
        },
        Data::Enum(data) => {
            return Err(syn::Error::new(
                data.enum_token.span,
                "`#[derive(Event)]` works on structs; make each variant an event type of its own",
            ));
        }
        Data::Union(data) => {
            return Err(syn::Error::new(
                data.union_token.span,
                "`#[derive(Event)]` works on structs",
            ));
        }
    };

    let mut tags = Vec::new();
    for field in fields {
        let Some(field_ident) = &field.ident else { continue };
        for attr in field.attrs.iter().filter(|attr| attr.path().is_ident("tag")) {
            let mut key = LitStr::new(&field_ident.unraw().to_string(), field_ident.span());
            if !matches!(attr.meta, Meta::Path(_)) {
                attr.parse_nested_meta(|meta| {
                    if meta.path.is_ident("key") {
                        key = meta.value()?.parse()?;
                        Ok(())
                    } else {
                        Err(meta.error("unknown `tag` attribute; expected `key = \"...\"`"))
                    }
                })?;
            }
            // Spanned on the field's type, so a type without `Display` is reported there.
            tags.push(quote_spanned! {field.ty.span()=>
                ::lamport::Tag::new(#key, ::std::string::ToString::to_string(&self.#field_ident))?
            });
        }
    }

    let (impl_generics, type_generics, where_clause) = input.generics.split_for_impl();
    Ok(quote! {
        impl #impl_generics ::lamport::Event for #ident #type_generics #where_clause {
            const NAME: &'static str = #name;

            fn tags(&self) -> ::lamport::Result<::std::vec::Vec<::lamport::Tag>> {
                ::core::result::Result::Ok(::std::vec![#(#tags),*])
            }
        }
    })
}
