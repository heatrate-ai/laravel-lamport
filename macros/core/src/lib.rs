//! The `Event` derive of Lamport for Laravel. Applications use it as `lamport::Event`.

use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::{quote, quote_spanned};
use syn::ext::IdentExt;
use syn::spanned::Spanned;
use syn::{Data, DeriveInput, Field, Fields, LitStr, Meta, parse_macro_input};

/// Implements [`Event`](trait@lamport::Event) for a struct: its stored name, its tags, and its
/// payload.
///
/// The name is the type's name unless `#[lamport(name = "...")]` sets another; keep it fixed
/// once events are stored, since stored events are found by it.
///
/// The payload is a JSON object with one key per field, in field order, each value written by
/// the field type's serde `Serialize` and read by its `Deserialize`. The struct itself derives
/// neither. A field's key is its name unless `#[lamport(rename = "...")]` gives another, which
/// keeps a renamed field reading the key events were stored under. A field missing from a stored
/// payload reads as `None` if it is an `Option`, as `Default::default()` if it is marked
/// `#[lamport(default)]`, and is an error otherwise; keys the struct lacks are ignored. A struct
/// without fields is stored as `null`. `#[serde(..)]` attributes are refused, since they would not
/// change the payload.
///
/// Each field marked `#[tag]` becomes a tag whose key is the field's payload key, or the key
/// `#[tag(key = "...")]` gives, and whose value is the field's `Display` output. A tag field
/// cannot be `#[lamport(default)]`: events stored without it have no such tag.
///
/// The derive generates the `Event` impl and nothing else. A generic struct's type parameters must
/// implement `Serialize` and `DeserializeOwned`.
///
/// # Examples
///
/// ```
/// #[derive(lamport::Event)]
/// #[lamport(name = "StudentSubscribed")]
/// struct Subscribed {
///     #[tag]
///     course: String,
///     #[tag]
///     #[lamport(rename = "student")]
///     student_id: u64,
///     waitlisted: Option<u32>,
///     #[lamport(default)]
///     seats_left: u32,
/// }
/// ```
///
/// expands to
///
/// ```
/// # struct Subscribed { course: String, student_id: u64, waitlisted: Option<u32>, seats_left: u32 }
/// impl ::lamport::Event for Subscribed {
///     const NAME: &'static str = "StudentSubscribed";
///
///     fn tags(&self) -> ::lamport::Result<::std::vec::Vec<::lamport::Tag>> {
///         ::core::result::Result::Ok(::std::vec![
///             ::lamport::Tag::new("course", ::std::string::ToString::to_string(&self.course))?,
///             ::lamport::Tag::new("student", ::std::string::ToString::to_string(&self.student_id))?,
///         ])
///     }
///
///     fn encode(&self) -> ::lamport::Result<::lamport::Payload> {
///         let mut payload = ::lamport::__private::Writer::new("StudentSubscribed");
///         payload.field("course", &self.course)?;
///         payload.field("student", &self.student_id)?;
///         payload.field("waitlisted", &self.waitlisted)?;
///         payload.field("seats_left", &self.seats_left)?;
///         ::core::result::Result::Ok(payload.finish())
///     }
///
///     fn decode(payload: &::lamport::Payload) -> ::lamport::Result<Self> {
///         let fields = ::lamport::__private::Reader::new("StudentSubscribed", payload)?;
///         ::core::result::Result::Ok(Self {
///             course: fields.field("course")?,
///             student_id: fields.field("student")?,
///             waitlisted: fields.field("waitlisted")?,
///             seats_left: fields.field_or_default("seats_left")?,
///         })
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
/// Returns the error to show at the offending token: an enum, a union, a tuple struct, an
/// unknown or repeated attribute, or a name or tag key that breaks the rule for names.
fn expand(input: &DeriveInput) -> syn::Result<TokenStream2> {
    let ident = &input.ident;
    refuse_serde(&input.attrs)?;
    let name = event_name(input)?;

    let fields: Vec<&Field> = match &input.data {
        Data::Struct(data) => match &data.fields {
            Fields::Named(fields) => fields.named.iter().collect(),
            Fields::Unit => return Ok(unit(input, &name)),
            Fields::Unnamed(fields) => {
                return Err(syn::Error::new(
                    fields.span(),
                    "`#[derive(Event)]` needs named fields: payload keys and tag keys come from field names",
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
    let mut writes = Vec::new();
    let mut reads = Vec::new();
    let mut keys: Vec<String> = Vec::new();
    for field in fields {
        let Some(field_ident) = &field.ident else { continue };
        refuse_serde(&field.attrs)?;
        let stored = Stored::parse(field, field_ident)?;
        if keys.contains(&stored.key.value()) {
            return Err(syn::Error::new(
                stored.key.span(),
                format!("two fields are stored under the key `{}`", stored.key.value()),
            ));
        }
        keys.push(stored.key.value());

        for attr in field.attrs.iter().filter(|attr| attr.path().is_ident("tag")) {
            if let Some(default) = stored.default {
                return Err(syn::Error::new(
                    default,
                    "a `#[tag]` field cannot be `#[lamport(default)]`: events stored without it have no such tag",
                ));
            }
            let mut key = stored.key.clone();
            if !matches!(attr.meta, Meta::Path(_)) {
                attr.parse_nested_meta(|meta| {
                    if meta.path.is_ident("key") {
                        key = checked(meta.value()?.parse()?, "a tag key")?;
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

        // Spanned on the field's type, so a type without serde's traits is reported there.
        let key = &stored.key;
        writes.push(quote_spanned! {field.ty.span()=>
            payload.field(#key, &self.#field_ident)?;
        });
        reads.push(if stored.default.is_some() {
            quote_spanned! {field.ty.span()=> #field_ident: fields.field_or_default(#key)? }
        } else {
            quote_spanned! {field.ty.span()=> #field_ident: fields.field(#key)? }
        });
    }

    let generics = serde_bounds(input);
    let (impl_generics, type_generics, where_clause) = generics.split_for_impl();
    Ok(quote! {
        impl #impl_generics ::lamport::Event for #ident #type_generics #where_clause {
            const NAME: &'static str = #name;

            fn tags(&self) -> ::lamport::Result<::std::vec::Vec<::lamport::Tag>> {
                ::core::result::Result::Ok(::std::vec![#(#tags),*])
            }

            fn encode(&self) -> ::lamport::Result<::lamport::Payload> {
                let mut payload = ::lamport::__private::Writer::new(#name);
                #(#writes)*
                ::core::result::Result::Ok(payload.finish())
            }

            fn decode(payload: &::lamport::Payload) -> ::lamport::Result<Self> {
                let fields = ::lamport::__private::Reader::new(#name, payload)?;
                ::core::result::Result::Ok(Self { #(#reads),* })
            }
        }
    })
}

/// Returns the name the event is stored under: `#[lamport(name = "...")]`, or the type's name.
///
/// # Errors
///
/// Returns an error if the struct's `#[lamport(..)]` is not one `name` that follows the rule for
/// names.
fn event_name(input: &DeriveInput) -> syn::Result<LitStr> {
    let mut name = None;
    for attr in input.attrs.iter().filter(|attr| attr.path().is_ident("lamport")) {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("name") {
                if name.is_some() {
                    return Err(meta.error("the event's name is set twice"));
                }
                name = Some(checked(meta.value()?.parse()?, "an event name")?);
                Ok(())
            } else {
                Err(meta.error("unknown `lamport` attribute; expected `name = \"...\"`"))
            }
        })?;
    }
    match name {
        Some(name) => Ok(name),
        None => checked(
            LitStr::new(&input.ident.unraw().to_string(), input.ident.span()),
            "an event name",
        ),
    }
}

/// How one field is stored: its key in the payload, and whether older payloads may lack it.
struct Stored {
    key: LitStr,
    default: Option<proc_macro2::Span>,
}

impl Stored {
    /// Returns how `field`, named `ident`, is stored, from its `#[lamport(..)]` attributes.
    ///
    /// # Errors
    ///
    /// Returns an error at an unknown or repeated `#[lamport(..)]` key.
    fn parse(field: &Field, ident: &syn::Ident) -> syn::Result<Self> {
        let mut key = None;
        let mut default = None;
        for attr in field.attrs.iter().filter(|attr| attr.path().is_ident("lamport")) {
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("rename") {
                    if key.is_some() {
                        return Err(meta.error("the field's key is set twice"));
                    }
                    key = Some(meta.value()?.parse::<LitStr>()?);
                    Ok(())
                } else if meta.path.is_ident("default") {
                    if default.is_some() {
                        return Err(meta.error("`default` is set twice"));
                    }
                    default = Some(meta.path.span());
                    Ok(())
                } else {
                    Err(meta.error("unknown `lamport` attribute on a field; expected `rename = \"...\"` or `default`"))
                }
            })?;
        }
        Ok(Self {
            key: key.unwrap_or_else(|| LitStr::new(&ident.unraw().to_string(), ident.span())),
            default,
        })
    }
}

/// Refuses `#[serde(..)]`: the derive writes the payload itself, so serde's attributes would not
/// change it.
///
/// # Errors
///
/// Returns an error at the first `#[serde(..)]` among `attrs`.
fn refuse_serde(attrs: &[syn::Attribute]) -> syn::Result<()> {
    match attrs.iter().find(|attr| attr.path().is_ident("serde")) {
        Some(attr) => Err(syn::Error::new(
            attr.path().span(),
            "`#[derive(Event)]` writes the payload itself, so `#[serde(..)]` would not change it; \
             use `#[lamport(rename = \"...\")]` or `#[lamport(default)]` on the field",
        )),
        None => Ok(()),
    }
}

/// Returns the struct's generics with `Serialize` and `DeserializeOwned` required of each type
/// parameter, as serde's own derive requires them.
fn serde_bounds(input: &DeriveInput) -> syn::Generics {
    let mut generics = input.generics.clone();
    let params: Vec<syn::Ident> = generics.type_params().map(|param| param.ident.clone()).collect();
    let where_clause = generics.make_where_clause();
    for param in params {
        where_clause.predicates.push(syn::parse_quote! {
            #param: ::lamport::__private::serde::Serialize + ::lamport::__private::serde::de::DeserializeOwned
        });
    }
    generics
}

/// Implements `Event` for a unit struct: it has no tags, and its payload is `null`.
fn unit(input: &DeriveInput, name: &LitStr) -> TokenStream2 {
    let ident = &input.ident;
    let (impl_generics, type_generics, where_clause) = input.generics.split_for_impl();
    quote! {
        impl #impl_generics ::lamport::Event for #ident #type_generics #where_clause {
            const NAME: &'static str = #name;

            fn tags(&self) -> ::lamport::Result<::std::vec::Vec<::lamport::Tag>> {
                ::core::result::Result::Ok(::std::vec::Vec::new())
            }

            fn encode(&self) -> ::lamport::Result<::lamport::Payload> {
                ::lamport::Payload::from_json("null")
            }

            fn decode(_payload: &::lamport::Payload) -> ::lamport::Result<Self> {
                ::core::result::Result::Ok(Self)
            }
        }
    }
}

/// Returns `literal` if it follows the rule every stored name follows: not empty, at most 255
/// bytes, no control characters. The rule is `lamport_core`'s, checked here at compile time.
///
/// # Errors
///
/// Returns an error at `literal`, naming the `kind` of name, if it breaks the rule.
fn checked(literal: LitStr, kind: &str) -> syn::Result<LitStr> {
    let value = literal.value();
    let problem = if value.is_empty() {
        "must not be empty"
    } else if value.len() > 255 {
        "must be at most 255 bytes"
    } else if value.chars().any(char::is_control) {
        "must not contain control characters"
    } else {
        return Ok(literal);
    };
    Err(syn::Error::new(literal.span(), format!("{kind} {problem}")))
}
