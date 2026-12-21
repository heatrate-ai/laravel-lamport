//! The derives and attributes of Lamport for Laravel. Applications use them as `lamport::Event`,
//! `lamport::Command`, `#[lamport::event]`, and `#[lamport::command]`.
#![cfg_attr(
    test,
    allow(
        clippy::missing_errors_doc,
        clippy::missing_panics_doc,
        reason = "test helpers are private and undocumented; the library is checked in the non-test build"
    )
)]

use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::{quote, quote_spanned};
use syn::ext::IdentExt;
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::{Data, DeriveInput, Field, Fields, LitStr, Meta, Token, parse_macro_input};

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
/// A field marked `#[personal(subject = "...")]` is personal data of the person that tag names:
/// its type is `lamport::Personal<T>`, the derive lists it in `Event::PERSONAL`, and the store
/// keeps it apart from the event, so erasing that person deletes it. The subject is the key of
/// exactly one `#[tag]` field. Erasing matches that key as well as the value, so use one key for a
/// person in every event and command, or erase each key. A personal field is never a `#[tag]` itself, nor
/// `#[lamport(default)]`; it is written with `payload.personal(key, &self.field)` and read with
/// `fields.personal(key, subject)`, which gives `Personal::Erased` once its subject was erased.
///
/// ```
/// use lamport::Personal;
///
/// #[derive(lamport::Event)]
/// struct StudentRegistered {
///     #[tag]
///     student: String,
///     #[personal(subject = "student")]
///     email: Personal<String>,
/// }
///
/// assert_eq!(<StudentRegistered as lamport::Event>::PERSONAL[0].subject, "student");
/// ```
///
/// A field marked `#[tag(personal, subject = "...")]` is personal data too, and also a tag that
/// criteria select the event by, with `Tag::personal(key, value)`. It needs the feature
/// `personal-tags`. The value is kept neither with the event nor among its other tags, and erasing
/// the subject deletes it, so a rule such as "an email registers once" lets go of the address:
///
/// ```
/// use lamport::{NewEvent, Personal, Tag};
///
/// #[derive(lamport::Event)]
/// struct EmailRegistered {
///     #[tag]
///     student: String,
///     #[tag(personal, subject = "student")]
///     email: Personal<String>,
/// }
///
/// let event = NewEvent::from_event(&EmailRegistered {
///     student: "42".into(),
///     email: "ada@example.com".to_owned().into(),
/// })?;
///
/// assert_eq!(event.tags, [Tag::new("student", "42")?]);
/// assert_eq!(event.personal_tags[0].tag, Tag::personal("email", "ada@example.com")?);
/// # Ok::<(), lamport::Error>(())
/// ```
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
#[proc_macro_derive(Event, attributes(lamport, tag, personal))]
pub fn derive_event(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    expand(&input, cfg!(feature = "personal-tags"))
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Returns the `Event` impl for `input`; `personal_tags` says whether the feature of that name is
/// on.
///
/// # Errors
///
/// Returns the error to show at the offending token: an enum, a union, a tuple struct, an
/// unknown or repeated attribute, a name or tag key that breaks the rule for names, or a personal
/// tag without the feature.
fn expand(input: &DeriveInput, personal_tags: bool) -> syn::Result<TokenStream2> {
    let ident = &input.ident;
    refuse_serde(&input.attrs, "`#[derive(Event)]`")?;
    let name = event_name(input)?;
    let shape = Shape {
        derive: "`#[derive(Event)]`",
        tuple: "payload keys and tag keys come from field names",
        enumeration: "make each variant an event type of its own",
    };
    let generics = serde_bounds(input);
    let (impl_generics, type_generics, where_clause) = generics.split_for_impl();

    let Some(fields) = shape.named_fields(input)? else {
        let body = unit_payload();
        return Ok(quote! {
            impl #impl_generics ::lamport::Event for #ident #type_generics #where_clause {
                const NAME: &'static str = #name;

                fn tags(&self) -> ::lamport::Result<::std::vec::Vec<::lamport::Tag>> {
                    ::core::result::Result::Ok(::std::vec::Vec::new())
                }

                #body
            }
        });
    };
    let mut stored = stored_fields(&fields, shape.derive)?;

    let marks = tag_marks(&stored, personal_tags)?;
    let mut tags = Vec::new();
    let mut tag_keys = Vec::new();
    for mark in marks.iter().filter(|mark| mark.personal.is_none()) {
        tag_keys.push(mark.key.value());
        tags.push(mark.tag());
    }

    let mut personal = Vec::new();
    let mut personal_tags = Vec::new();
    let mut subjects = Vec::new();
    for (index, (field, stored)) in stored.iter().enumerate() {
        let tagged = marks.iter().find(|mark| mark.field == index && mark.personal.is_some());
        let subject = match tagged.and_then(|mark| Some((mark, mark.personal.clone()?))) {
            Some((mark, subject)) => {
                let subject = known_subject(subject, &tag_keys, Owner::Event)?;
                let tag = marks
                    .iter()
                    .find(|mark| mark.personal.is_none() && mark.key.value() == subject.value())
                    .map(TagMark::tag);
                personal_tags.push(mark.personal_tag(tag.as_ref()));
                Some(subject)
            }
            None => personal_subject(field, stored, &tag_keys, Owner::Event)?,
        };
        if let Some(subject) = &subject {
            let key = &stored.key;
            personal.push(quote! {
                ::lamport::PersonalField { key: #key, subject: #subject }
            });
        }
        subjects.push(subject);
    }
    for ((_, stored), subject) in stored.iter_mut().zip(subjects) {
        stored.subject = subject;
    }
    let personal = (!personal.is_empty()).then(|| {
        quote! {
            const PERSONAL: &'static [::lamport::PersonalField] = &[#(#personal),*];
        }
    });
    let personal_tags = (!personal_tags.is_empty()).then(|| {
        quote! {
            fn personal_tags(&self) -> ::lamport::Result<::std::vec::Vec<::lamport::PersonalTag>> {
                let mut tags = ::std::vec::Vec::new();
                #(#personal_tags)*
                ::core::result::Result::Ok(tags)
            }
        }
    });

    let body = payload(&stored, &quote!(#name));
    Ok(quote! {
        impl #impl_generics ::lamport::Event for #ident #type_generics #where_clause {
            const NAME: &'static str = #name;
            #personal

            fn tags(&self) -> ::lamport::Result<::std::vec::Vec<::lamport::Tag>> {
                ::core::result::Result::Ok(::std::vec![#(#tags),*])
            }

            #personal_tags

            #body
        }
    })
}

/// A field's `#[tag]`: the tag's key, and for a personal tag, its subject.
struct TagMark<'a> {
    /// The field's place among the struct's fields.
    field: usize,
    ident: &'a syn::Ident,
    ty: &'a syn::Type,
    key: LitStr,
    personal: Option<LitStr>,
}

impl TagMark<'_> {
    /// Returns the expression of the ordinary tag.
    fn tag(&self) -> TokenStream2 {
        let (key, ident) = (&self.key, self.ident);
        // Spanned on the field's type, so a type without `Display` is reported there.
        quote_spanned! {self.ty.span()=>
            ::lamport::Tag::new(#key, ::std::string::ToString::to_string(&self.#ident))?
        }
    }

    /// Returns the statement that adds the personal tag of a value not erased to `tags`, with
    /// its `subject`.
    fn personal_tag(&self, subject: Option<&TokenStream2>) -> TokenStream2 {
        let (key, ident) = (&self.key, self.ident);
        // Spanned on the field's type, so a type other than `Personal<T>` is reported there.
        quote_spanned! {self.ty.span()=>
            if let ::core::option::Option::Some(value) = ::lamport::Personal::known(&self.#ident) {
                tags.push(::lamport::PersonalTag {
                    tag: ::lamport::Tag::personal(#key, ::std::string::ToString::to_string(value))?,
                    subject: #subject,
                });
            }
        }
    }
}

/// Returns the `#[tag]`s of `stored`'s fields, in order; `personal_tags` says whether the feature
/// of that name is on.
///
/// # Errors
///
/// Returns an error at a `#[lamport(default)]` tag field, at an unknown attribute or a key that
/// breaks the rule for names, and at a personal tag without the feature, without a subject, or
/// on a field marked anything else.
fn tag_marks<'a>(stored: &'a [(&'a Field, Stored)], personal_tags: bool) -> syn::Result<Vec<TagMark<'a>>> {
    let mut marks = Vec::new();
    for (index, (field, stored)) in stored.iter().enumerate() {
        let attrs: Vec<_> = field.attrs.iter().filter(|attr| attr.path().is_ident("tag")).collect();
        for attr in &attrs {
            if let Some(default) = stored.default {
                return Err(syn::Error::new(
                    default,
                    "a `#[tag]` field cannot be `#[lamport(default)]`: events stored without it have no such tag",
                ));
            }
            let mut key = stored.key.clone();
            let mut personal = None;
            let mut subject: Option<LitStr> = None;
            if !matches!(attr.meta, Meta::Path(_)) {
                attr.parse_nested_meta(|meta| {
                    if meta.path.is_ident("key") {
                        key = checked(meta.value()?.parse()?, "a tag key")?;
                    } else if meta.path.is_ident("personal") {
                        personal = Some(meta.path.span());
                    } else if meta.path.is_ident("subject") {
                        subject = Some(meta.value()?.parse()?);
                    } else {
                        return Err(meta.error(
                            "unknown `tag` attribute; expected `key = \"...\"` or `personal, subject = \"...\"`",
                        ));
                    }
                    Ok(())
                })?;
            }
            let personal = match (personal, subject) {
                (None, None) => None,
                (None, Some(subject)) => {
                    return Err(syn::Error::new(
                        subject.span(),
                        "only a personal tag has a subject: `#[tag(personal, subject = \"...\")]`",
                    ));
                }
                (Some(span), subject) => Some(personal_tag_subject(field, attrs.len(), span, subject, personal_tags)?),
            };
            marks.push(TagMark {
                field: index,
                ident: &stored.ident,
                ty: &field.ty,
                key,
                personal,
            });
        }
    }
    Ok(marks)
}

/// Returns the `subject` of the personal tag at `span`, one of `tags` on `field`; `enabled` says
/// whether the feature `personal-tags` is on.
///
/// # Errors
///
/// Returns an error if the feature is off, the subject is missing, or the field has another
/// `#[tag]` or a `#[personal]`.
fn personal_tag_subject(
    field: &Field,
    tags: usize,
    span: proc_macro2::Span,
    subject: Option<LitStr>,
    enabled: bool,
) -> syn::Result<LitStr> {
    let refuse = |why: &str| Err(syn::Error::new(span, why));
    if !enabled {
        return refuse("a personal tag needs the feature `personal-tags` of `laravel-lamport`");
    }
    if field.attrs.iter().any(|attr| attr.path().is_ident("personal")) {
        return refuse("a personal tag's field is personal data already: remove its `#[personal]`");
    }
    if tags > 1 {
        return refuse("a personal tag is its field's only `#[tag]`: another would keep the value with the event");
    }
    match subject {
        Some(subject) => Ok(subject),
        None => refuse(
            "a personal tag names the tag of the person the value belongs to: `#[tag(personal, subject = \"...\")]`",
        ),
    }
}

/// What a personal field's subject names: one of an event's tags, or another of a command's
/// fields.
#[derive(Clone, Copy)]
enum Owner {
    Event,
    Command,
}

impl Owner {
    /// Returns what the subject must be, for an error naming a subject that isn't.
    fn subjects(self) -> &'static str {
        match self {
            Self::Event => "one of the event's tags; a subject is the key of a `#[tag]` field",
            Self::Command => {
                "one of the command's other fields; a subject is the key of a field that identifies the person"
            }
        }
    }
}

/// Returns the subject of `field` if it is marked `#[personal(subject = "...")]`: the key, among
/// `subject_keys`, of the person its value belongs to.
///
/// # Errors
///
/// Returns an error at a repeated or malformed `#[personal]`, at one on a `#[tag]` or
/// `#[lamport(default)]` field, or at a subject that is not exactly one of `subject_keys`.
fn personal_subject(
    field: &Field,
    stored: &Stored,
    subject_keys: &[String],
    owner: Owner,
) -> syn::Result<Option<LitStr>> {
    let mut marked = field.attrs.iter().filter(|attr| attr.path().is_ident("personal"));
    let Some(attr) = marked.next() else { return Ok(None) };
    if let Some(again) = marked.next() {
        return Err(syn::Error::new(again.path().span(), "`#[personal]` is set twice"));
    }
    if field.attrs.iter().any(|attr| attr.path().is_ident("tag")) {
        return Err(syn::Error::new(
            attr.path().span(),
            "a `#[personal]` field cannot be a `#[tag]`: a tag's value is kept with the event. To select events by \
             the value, mark the field `#[tag(personal, subject = \"...\")]` alone, with the feature `personal-tags`",
        ));
    }
    if let Some(default) = stored.default {
        return Err(syn::Error::new(
            default,
            "a `#[personal]` field cannot be `#[lamport(default)]`: a personal value that is missing \
             fails the read unless its subject was erased",
        ));
    }
    let needs_subject = "`#[personal]` names the tag of the person the value belongs to: \
                         `#[personal(subject = \"...\")]`";
    let mut subject: Option<LitStr> = None;
    if !matches!(attr.meta, Meta::List(_)) {
        return Err(syn::Error::new(attr.path().span(), needs_subject));
    }
    attr.parse_nested_meta(|meta| {
        if meta.path.is_ident("subject") {
            if subject.is_some() {
                return Err(meta.error("the subject is set twice"));
            }
            subject = Some(meta.value()?.parse()?);
            Ok(())
        } else {
            Err(meta.error("unknown `personal` attribute; expected `subject = \"...\"`"))
        }
    })?;
    let Some(subject) = subject else {
        return Err(syn::Error::new(attr.path().span(), needs_subject));
    };
    known_subject(subject, subject_keys, owner).map(Some)
}

/// Returns `subject` if it is exactly one of `subject_keys`.
///
/// # Errors
///
/// Returns an error at a subject that is none of them, or more than one.
fn known_subject(subject: LitStr, subject_keys: &[String], owner: Owner) -> syn::Result<LitStr> {
    match subject_keys.iter().filter(|key| **key == subject.value()).count() {
        1 => Ok(subject),
        0 => Err(syn::Error::new(
            subject.span(),
            format!("the subject `{}` is not {}", subject.value(), owner.subjects()),
        )),
        _ => Err(syn::Error::new(
            subject.span(),
            format!(
                "the subject `{}` is the key of two of the event's tags",
                subject.value()
            ),
        )),
    }
}

/// Implements [`Command`](trait@lamport::Command) for a command struct: how the inbox keeps it.
///
/// A durable command waits in the inbox as a JSON object with one key per field, in field order,
/// each value written by the field type's serde `Serialize` and read by its `Deserialize`, as
/// `#[derive(Event)]` writes an event's payload. The struct itself derives neither. A field's key
/// is its name unless `#[lamport(rename = "...")]` gives another, which keeps a renamed field
/// reading the commands already waiting. A field missing from a waiting command reads as `None`
/// if it is an `Option`, as `Default::default()` if it is marked `#[lamport(default)]`, and is an
/// error otherwise; keys the struct lacks are ignored. A struct without fields is kept as `null`.
/// `#[serde(..)]` attributes are refused, since they would not change the payload.
///
/// Errors name the command, from its [`Decider::NAME`](lamport::Decider::NAME), and the field,
/// never the value. The derive generates the `Command` impl and nothing else; the command still
/// implements `Decider` itself. A generic struct's type parameters must implement `Serialize`
/// and `DeserializeOwned`.
///
/// A field marked `#[personal(subject = "...")]` is kept apart as personal data, and erasing its
/// person deletes it. The subject is the key of another field, whose value identifies the person.
/// Erasing matches the key as well as the value, so it must be the key of the tag that names the
/// person in events: rename a field called otherwise.
///
/// # Examples
///
/// ```
/// #[derive(lamport::Command)]
/// struct Subscribe {
///     course: String,
///     #[lamport(rename = "student")]
///     student_id: String,
///     #[lamport(default)]
///     notify: bool,
/// }
/// # impl lamport::Decider for Subscribe {
/// #     const NAME: &'static str = "Subscribe";
/// #     type State = ();
/// #     type Rejection = String;
/// #     fn criteria(&self) -> lamport::Result<Vec<lamport::Criterion>> { Ok(Vec::new()) }
/// #     fn evolve(&self, (): (), _: &lamport::StoredEvent) -> lamport::Result<()> { Ok(()) }
/// #     fn decide(&self, (): &()) -> Result<lamport::Events, String> { Ok(lamport::Events::none()) }
/// # }
/// ```
///
/// expands to
///
/// ```
/// # struct Subscribe { course: String, student_id: String, notify: bool }
/// # impl lamport::Decider for Subscribe {
/// #     const NAME: &'static str = "Subscribe";
/// #     type State = ();
/// #     type Rejection = String;
/// #     fn criteria(&self) -> lamport::Result<Vec<lamport::Criterion>> { Ok(Vec::new()) }
/// #     fn evolve(&self, (): (), _: &lamport::StoredEvent) -> lamport::Result<()> { Ok(()) }
/// #     fn decide(&self, (): &()) -> Result<lamport::Events, String> { Ok(lamport::Events::none()) }
/// # }
/// impl ::lamport::Command for Subscribe {
///     fn encode(&self) -> ::lamport::Result<::lamport::Payload> {
///         let mut payload = ::lamport::__private::Writer::new(<Self as ::lamport::Decider>::NAME);
///         payload.field("course", &self.course)?;
///         payload.field("student", &self.student_id)?;
///         payload.field("notify", &self.notify)?;
///         ::core::result::Result::Ok(payload.finish())
///     }
///
///     fn decode(payload: &::lamport::Payload) -> ::lamport::Result<Self> {
///         let fields = ::lamport::__private::Reader::new(<Self as ::lamport::Decider>::NAME, payload)?;
///         ::core::result::Result::Ok(Self {
///             course: fields.field("course")?,
///             student_id: fields.field("student")?,
///             notify: fields.field_or_default("notify")?,
///         })
///     }
/// }
/// ```
///
/// Erasing the student `student=42` reaches the email of this command, whose field is
/// `student_id`:
///
/// ```
/// use lamport::{Command, Personal, Tag};
///
/// #[derive(lamport::Command)]
/// struct ChangeEmail {
///     #[lamport(rename = "student")]
///     student_id: u64,
///     #[personal(subject = "student")]
///     email: Personal<String>,
/// }
/// # impl lamport::Decider for ChangeEmail {
/// #     const NAME: &'static str = "ChangeEmail";
/// #     type State = ();
/// #     type Rejection = String;
/// #     fn criteria(&self) -> lamport::Result<Vec<lamport::Criterion>> { Ok(Vec::new()) }
/// #     fn evolve(&self, (): (), _: &lamport::StoredEvent) -> lamport::Result<()> { Ok(()) }
/// #     fn decide(&self, (): &()) -> Result<lamport::Events, String> { Ok(lamport::Events::none()) }
/// # }
///
/// let command = ChangeEmail { student_id: 42, email: "ada@example.com".to_owned().into() };
/// assert_eq!(command.subjects()?, [Tag::new("student", "42")?]);
/// # Ok::<(), lamport::Error>(())
/// ```
#[proc_macro_derive(Command, attributes(lamport, personal))]
pub fn derive_durable(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    expand_durable(&input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Returns the `Command` impl for `input`.
///
/// # Errors
///
/// Returns the error to show at the offending token: an enum, a union, a tuple struct, a
/// `#[lamport(..)]` on the struct, or an unknown or repeated field attribute.
fn expand_durable(input: &DeriveInput) -> syn::Result<TokenStream2> {
    let ident = &input.ident;
    refuse_serde(&input.attrs, "`#[derive(Command)]`")?;
    if let Some(attr) = input.attrs.iter().find(|attr| attr.path().is_ident("lamport")) {
        return Err(syn::Error::new(
            attr.path().span(),
            "`#[derive(Command)]` takes `#[lamport(..)]` on fields only: the command's name is its `Decider::NAME`",
        ));
    }
    let shape = Shape {
        derive: "`#[derive(Command)]`",
        tuple: "payload keys come from field names",
        enumeration: "make each variant a command of its own",
    };
    let (body, personal) = match shape.named_fields(input)? {
        Some(fields) => {
            let mut stored = stored_fields(&fields, shape.derive)?;
            let personal = command_personal(&mut stored)?;
            (payload(&stored, &quote!(<Self as ::lamport::Decider>::NAME)), personal)
        }
        None => (unit_payload(), None),
    };
    let generics = serde_bounds(input);
    let (impl_generics, type_generics, where_clause) = generics.split_for_impl();
    Ok(quote! {
        impl #impl_generics ::lamport::Command for #ident #type_generics #where_clause {
            #personal
            #body
        }
    })
}

/// Returns `PERSONAL` and `subjects` for a command's fields marked `#[personal(..)]`, whose
/// subjects are other fields, or `None` without any.
///
/// # Errors
///
/// Returns the errors of [`personal_subject`], against the keys of the fields that aren't
/// personal.
fn command_personal(stored: &mut [(&Field, Stored)]) -> syn::Result<Option<TokenStream2>> {
    let is_personal = |field: &Field| field.attrs.iter().any(|attr| attr.path().is_ident("personal"));
    let keys: Vec<String> = stored
        .iter()
        .filter(|(field, _)| !is_personal(field))
        .map(|(_, stored)| stored.key.value())
        .collect();
    let mut personal = Vec::new();
    let mut subjects: Vec<String> = Vec::new();
    for (field, stored) in stored.iter_mut() {
        let Some(subject) = personal_subject(field, stored, &keys, Owner::Command)? else {
            continue;
        };
        let key = &stored.key;
        personal.push(quote! {
            ::lamport::PersonalField { key: #key, subject: #subject }
        });
        if !subjects.contains(&subject.value()) {
            subjects.push(subject.value());
        }
        stored.subject = Some(subject);
    }
    if personal.is_empty() {
        return Ok(None);
    }
    let subject_tags = subjects.iter().filter_map(|subject| {
        let (field, stored) = stored.iter().find(|(_, stored)| stored.key.value() == *subject)?;
        let ident = &stored.ident;
        // Spanned on the field's type, so a type without `Display` is reported there.
        Some(quote_spanned! {field.ty.span()=>
            ::lamport::Tag::new(#subject, ::std::string::ToString::to_string(&self.#ident))?
        })
    });
    Ok(Some(quote! {
        const PERSONAL: &'static [::lamport::PersonalField] = &[#(#personal),*];

        fn subjects(&self) -> ::lamport::Result<::std::vec::Vec<::lamport::Tag>> {
            ::core::result::Result::Ok(::std::vec![#(#subject_tags),*])
        }
    }))
}

/// Declares an event: derives `Debug`, `Clone`, and [`Event`](macro@Event) on a struct.
///
/// Put it first among the struct's attributes. The struct's `#[lamport(name = "...")]`, its
/// fields' `#[tag]`, `#[personal(..)]`, and `#[lamport(..)]`, and every other derive stay as
/// written; a `Debug`,
/// `Clone`, or `Event` derive beside it is refused, since the attribute derives them itself. A
/// struct whose fields cannot all derive `Debug` and `Clone` uses `#[derive(lamport::Event)]`
/// instead.
///
/// The derived `Debug` shows the event's fields. Lamport itself never formats an event with it,
/// outside the assertions of `lamport::testing`.
///
/// # Examples
///
/// ```
/// #[lamport::event]
/// #[derive(PartialEq)]
/// struct CourseDefined {
///     #[tag]
///     course: String,
///     capacity: u32,
/// }
/// ```
///
/// expands to
///
/// ```
/// #[derive(::core::fmt::Debug, ::core::clone::Clone, ::lamport::Event)]
/// #[derive(PartialEq)]
/// struct CourseDefined {
///     #[tag]
///     course: String,
///     capacity: u32,
/// }
/// ```
#[proc_macro_attribute]
pub fn event(args: TokenStream, item: TokenStream) -> TokenStream {
    let declared = Declared {
        attribute: "`#[lamport::event]`",
        derive: quote!(::lamport::Event),
        derived: &["Debug", "Clone", "Event"],
        arguments: "name the event with `#[lamport(name = \"...\")]` below it",
        shape: Shape {
            derive: "`#[lamport::event]`",
            tuple: "payload keys and tag keys come from field names",
            enumeration: "make each variant an event type of its own",
        },
    };
    declared
        .expand(&args.into(), item.into())
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Declares a command: derives `Debug`, `Clone`, and [`Command`](macro@Command) on
/// a struct, so it can be run at once or registered with `add_command`.
///
/// Put it first among the struct's attributes, and implement `Decider` for the struct as usual.
/// The fields' `#[lamport(..)]` and every other derive stay as written; a `Debug`, `Clone`, or
/// `Command` derive beside it is refused, since the attribute derives them itself. A
/// command whose fields cannot all be stored, such as one holding a service handle, skips the
/// attribute and implements `Decider` alone.
///
/// The derived `Debug` shows the command's fields. Lamport itself never formats a command with
/// it, outside the assertions of `lamport::testing`.
///
/// # Examples
///
/// ```
/// #[lamport::command]
/// struct Subscribe {
///     course: String,
///     student: String,
/// }
/// # impl lamport::Decider for Subscribe {
/// #     const NAME: &'static str = "Subscribe";
/// #     type State = ();
/// #     type Rejection = String;
/// #     fn criteria(&self) -> lamport::Result<Vec<lamport::Criterion>> { Ok(Vec::new()) }
/// #     fn evolve(&self, (): (), _: &lamport::StoredEvent) -> lamport::Result<()> { Ok(()) }
/// #     fn decide(&self, (): &()) -> Result<lamport::Events, String> { Ok(lamport::Events::none()) }
/// # }
/// ```
///
/// expands to
///
/// ```
/// #[derive(::core::fmt::Debug, ::core::clone::Clone, ::lamport::Command)]
/// struct Subscribe {
///     course: String,
///     student: String,
/// }
/// # impl lamport::Decider for Subscribe {
/// #     const NAME: &'static str = "Subscribe";
/// #     type State = ();
/// #     type Rejection = String;
/// #     fn criteria(&self) -> lamport::Result<Vec<lamport::Criterion>> { Ok(Vec::new()) }
/// #     fn evolve(&self, (): (), _: &lamport::StoredEvent) -> lamport::Result<()> { Ok(()) }
/// #     fn decide(&self, (): &()) -> Result<lamport::Events, String> { Ok(lamport::Events::none()) }
/// # }
/// ```
#[proc_macro_attribute]
pub fn command(args: TokenStream, item: TokenStream) -> TokenStream {
    let declared = Declared {
        attribute: "`#[lamport::command]`",
        derive: quote!(::lamport::Command),
        derived: &["Debug", "Clone", "Command"],
        arguments: "the command's name is its `Decider::NAME`",
        shape: Shape {
            derive: "`#[lamport::command]`",
            tuple: "payload keys come from field names",
            enumeration: "make each variant a command of its own",
        },
    };
    declared
        .expand(&args.into(), item.into())
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// What one of the attributes derives, and what it refuses.
struct Declared {
    attribute: &'static str,
    derive: TokenStream2,
    derived: &'static [&'static str],
    arguments: &'static str,
    shape: Shape,
}

impl Declared {
    /// Returns `item` with the attribute's derives put first among its attributes.
    ///
    /// # Errors
    ///
    /// Returns an error at arguments to the attribute, at an item that is not a struct with named
    /// fields or none, or at a derive the attribute makes itself.
    fn expand(&self, args: &TokenStream2, item: TokenStream2) -> syn::Result<TokenStream2> {
        let attribute = self.attribute;
        if !args.is_empty() {
            return Err(syn::Error::new(
                args.span(),
                format!("{attribute} takes no arguments; {}", self.arguments),
            ));
        }
        let input: DeriveInput = syn::parse2(item)
            .map_err(|error| syn::Error::new(error.span(), format!("{attribute} goes on a struct")))?;
        self.shape.named_fields(&input)?;
        for path in derived_paths(&input.attrs)? {
            let Some(last) = path.segments.last() else { continue };
            if let Some(derived) = self.derived.iter().find(|derived| last.ident == **derived) {
                return Err(syn::Error::new(
                    last.ident.span(),
                    format!("{attribute} derives `{derived}` itself; remove it"),
                ));
            }
        }
        let derive = &self.derive;
        Ok(quote! {
            #[derive(::core::fmt::Debug, ::core::clone::Clone, #derive)]
            #input
        })
    }
}

/// Returns the paths every `#[derive(..)]` among `attrs` names, including those inside a
/// `#[cfg_attr(.., derive(..))]`.
///
/// # Errors
///
/// Returns an error at a `derive` or `cfg_attr` whose arguments do not parse.
fn derived_paths(attrs: &[syn::Attribute]) -> syn::Result<Vec<syn::Path>> {
    let mut paths = Vec::new();
    for attr in attrs {
        if attr.path().is_ident("derive") {
            paths.extend(attr.parse_args_with(Punctuated::<syn::Path, Token![,]>::parse_terminated)?);
        } else if attr.path().is_ident("cfg_attr") {
            let metas = attr.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)?;
            // The first is the condition; the rest are the attributes it applies.
            for meta in metas.iter().skip(1) {
                if let Meta::List(list) = meta
                    && list.path.is_ident("derive")
                {
                    paths.extend(list.parse_args_with(Punctuated::<syn::Path, Token![,]>::parse_terminated)?);
                }
            }
        }
    }
    Ok(paths)
}

/// What a derive accepts: a struct with named fields, or none.
struct Shape {
    derive: &'static str,
    tuple: &'static str,
    enumeration: &'static str,
}

impl Shape {
    /// Returns the struct's named fields, or `None` for a unit struct.
    ///
    /// # Errors
    ///
    /// Returns an error at a tuple struct, an enum, or a union.
    fn named_fields<'a>(&self, input: &'a DeriveInput) -> syn::Result<Option<Vec<&'a Field>>> {
        let derive = self.derive;
        match &input.data {
            Data::Struct(data) => match &data.fields {
                Fields::Named(fields) => Ok(Some(fields.named.iter().collect())),
                Fields::Unit => Ok(None),
                Fields::Unnamed(fields) => Err(syn::Error::new(
                    fields.span(),
                    format!("{derive} needs named fields: {}", self.tuple),
                )),
            },
            Data::Enum(data) => Err(syn::Error::new(
                data.enum_token.span,
                format!("{derive} works on structs; {}", self.enumeration),
            )),
            Data::Union(data) => Err(syn::Error::new(
                data.union_token.span,
                format!("{derive} works on structs"),
            )),
        }
    }
}

/// Returns each field with how it is stored.
///
/// # Errors
///
/// Returns an error at a `#[serde(..)]`, an unknown or repeated `#[lamport(..)]` key, or a key
/// two fields are stored under.
fn stored_fields<'a>(fields: &[&'a Field], derive: &str) -> syn::Result<Vec<(&'a Field, Stored)>> {
    let mut stored: Vec<(&Field, Stored)> = Vec::new();
    for field in fields {
        let Some(ident) = &field.ident else { continue };
        refuse_serde(&field.attrs, derive)?;
        let this = Stored::parse(field, ident)?;
        if stored.iter().any(|(_, other)| other.key.value() == this.key.value()) {
            return Err(syn::Error::new(
                this.key.span(),
                format!("two fields are stored under the key `{}`", this.key.value()),
            ));
        }
        stored.push((field, this));
    }
    Ok(stored)
}

/// Returns `encode` and `decode` for `stored`, a payload of the event or command `name`.
fn payload(stored: &[(&Field, Stored)], name: &TokenStream2) -> TokenStream2 {
    let mut writes = Vec::new();
    let mut reads = Vec::new();
    for (field, stored) in stored {
        let (ident, key) = (&stored.ident, &stored.key);
        if let Some(subject) = &stored.subject {
            // Spanned on the field's type, so a type other than `Personal<T>` is reported there.
            writes.push(quote_spanned! {field.ty.span()=>
                payload.personal(#key, &self.#ident)?;
            });
            reads.push(quote_spanned! {field.ty.span()=> #ident: fields.personal(#key, #subject)? });
            continue;
        }
        // Spanned on the field's type, so a type without serde's traits is reported there.
        writes.push(quote_spanned! {field.ty.span()=>
            payload.field(#key, &self.#ident)?;
        });
        reads.push(if stored.default.is_some() {
            quote_spanned! {field.ty.span()=> #ident: fields.field_or_default(#key)? }
        } else {
            quote_spanned! {field.ty.span()=> #ident: fields.field(#key)? }
        });
    }
    quote! {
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
}

/// Returns `encode` and `decode` for a unit struct, which is kept as `null`.
fn unit_payload() -> TokenStream2 {
    quote! {
        fn encode(&self) -> ::lamport::Result<::lamport::Payload> {
            ::lamport::Payload::from_json("null")
        }

        fn decode(_payload: &::lamport::Payload) -> ::lamport::Result<Self> {
            ::core::result::Result::Ok(Self)
        }
    }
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

/// How one field is stored: its key in the payload, whether older payloads may lack it, and the
/// subject it is personal data of.
struct Stored {
    ident: syn::Ident,
    key: LitStr,
    default: Option<proc_macro2::Span>,
    subject: Option<LitStr>,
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
            ident: ident.clone(),
            key: key.unwrap_or_else(|| LitStr::new(&ident.unraw().to_string(), ident.span())),
            default,
            subject: None,
        })
    }
}

/// Refuses `#[serde(..)]`: the derive writes the payload itself, so serde's attributes would not
/// change it.
///
/// # Errors
///
/// Returns an error at the first `#[serde(..)]` among `attrs`, naming `derive`.
fn refuse_serde(attrs: &[syn::Attribute], derive: &str) -> syn::Result<()> {
    match attrs.iter().find(|attr| attr.path().is_ident("serde")) {
        Some(attr) => Err(syn::Error::new(
            attr.path().span(),
            format!(
                "{derive} writes the payload itself, so `#[serde(..)]` would not change it; \
                 use `#[lamport(rename = \"...\")]` or `#[lamport(default)]` on the field"
            ),
        )),
        None => Ok(()),
    }
}

/// Returns the struct's generics with `Serialize` and `DeserializeOwned` required of each field's
/// type, when the struct has type parameters.
///
/// The bounds go on the fields' types, not on the parameters, so a parameter only named in a
/// field such as `PhantomData<M>` needs no serde of its own.
fn serde_bounds(input: &DeriveInput) -> syn::Generics {
    let mut generics = input.generics.clone();
    if generics.type_params().next().is_none() {
        return generics;
    }
    let types: Vec<&syn::Type> = match &input.data {
        Data::Struct(data) => data.fields.iter().map(|field| &field.ty).collect(),
        Data::Enum(_) | Data::Union(_) => Vec::new(),
    };
    let where_clause = generics.make_where_clause();
    for ty in types {
        where_clause.predicates.push(syn::parse_quote_spanned! {ty.span()=>
            #ty: ::lamport::__private::serde::Serialize + ::lamport::__private::serde::de::DeserializeOwned
        });
    }
    generics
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

#[cfg(test)]
mod tests {
    use super::expand;

    /// The tests of the package run with the feature, so the refusal without it is tested here.
    #[test]
    fn a_personal_tag_without_the_feature_names_the_feature() {
        let input = syn::parse_quote! {
            struct Registered {
                #[tag]
                student: String,
                #[tag(personal, subject = "student")]
                email: Personal<String>,
            }
        };

        let refused = expand(&input, false).map(|_| ()).map_err(|error| error.to_string());

        assert_eq!(
            refused,
            Err("a personal tag needs the feature `personal-tags` of `laravel-lamport`".to_owned())
        );
        expand(&input, true).unwrap();
    }
}
