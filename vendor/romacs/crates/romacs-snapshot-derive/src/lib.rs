//! `#[derive(Snapshot)]`: what a world image may hold of a type, from the
//! type's definition (romacs-snapshot's `SnapshotSafe` and `Schema`).
//!
//! The derive sees every field and every variant, so none can be left out:
//! each is walked (`Walk::field`, which requires it SnapshotSafe) and
//! settled, but those declared `#[snapshot(at_rest)]`.
//!
//! - `#[snapshot(at_rest)]` on a variant: its payload is the type's to keep
//!   inert in an image (romacs-vm's `Object::foreign_resource` refuses a live
//!   one), and is neither walked nor settled.
//! - `#[snapshot(root)]` on a struct: the image's root, which enters an image
//!   only through a door that validates it (romacs-vm's
//!   `world::image::capture`), so it is not made SnapshotSafe. Only a root
//!   may have at-rest fields (`#[snapshot(at_rest)]` on a field): the
//!   restoring process remakes them as their defaults (`Schema::renew`).
//!
//! - `#[snapshot(fresh)]` on a field: a copy (`Schema::copy`) makes it anew
//!   as its default, for what the copy's process makes for itself (a
//!   derived cache), settled as any other field is
//!   (`romacs_snapshot::copy::fresh`): no empty hash table in it points at
//!   the executable.
//! - `#[snapshot(copied = PATH)]` on a struct: a copy (`Schema::copy`) is
//!   passed through the function PATH, which makes of it what an image
//!   needs of a copy of this type (a table made dense, say).
//!
//! A copy (`Schema::copy`) copies every field but the at-rest ones, which
//! take their defaults, and disarms an at-rest variant through the type's
//! `Disarm`. A struct is copied in steps field by field
//! (`Schema::copy_step`), resuming in the field it stopped in.
//!
//! A type parameter is required SnapshotSafe and Schema itself.
use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as Tokens};
use quote::{format_ident, quote};
use syn::{Attribute, Data, DeriveInput, Error, Fields, Index, Member, parse_macro_input};

#[proc_macro_derive(Snapshot, attributes(snapshot))]
pub fn derive_snapshot(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    expand(&input).unwrap_or_else(Error::into_compile_error).into()
}

/// What `#[snapshot(...)]` says of an item.
#[derive(Default)]
struct Marks {
    root: bool,
    at_rest: bool,
    fresh: bool,
    copied: Option<syn::Path>,
}

fn marks(attrs: &[Attribute]) -> syn::Result<Marks> {
    let mut marks = Marks::default();
    for attr in attrs.iter().filter(|attr| attr.path().is_ident("snapshot")) {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("root") {
                marks.root = true;
            } else if meta.path.is_ident("at_rest") {
                marks.at_rest = true;
            } else if meta.path.is_ident("fresh") {
                marks.fresh = true;
            } else if meta.path.is_ident("copied") {
                marks.copied = Some(meta.value()?.parse()?);
            } else {
                return Err(meta.error("expected `root`, `at_rest`, `fresh` or `copied`"));
            }
            Ok(())
        })?;
    }
    Ok(marks)
}

/// The `#[cfg(...)]` attributes of an item, which its generated code keeps.
fn cfgs(attrs: &[Attribute]) -> Vec<&Attribute> {
    attrs.iter().filter(|attr| attr.path().is_ident("cfg")).collect()
}

/// One field: how the code names it, the label a census shows, and whether
/// it is at rest.
struct Field<'a> {
    member: Member,
    label: String,
    ty: &'a syn::Type,
    cfgs: Vec<&'a Attribute>,
    at_rest: bool,
    fresh: bool,
}

fn fields(fields: &Fields) -> syn::Result<Vec<Field<'_>>> {
    fields.iter().enumerate().map(|(at, field)| {
        let (member, label) = if let Some(name) = &field.ident {
            (Member::Named(name.clone()), name.to_string())
        } else {
            (Member::Unnamed(Index::from(at)), at.to_string())
        };
        let marks = marks(&field.attrs)?;
        Ok(Field { member, label, ty: &field.ty, cfgs: cfgs(&field.attrs), at_rest: marks.at_rest, fresh: marks.fresh })
    }).collect()
}

fn expand(input: &DeriveInput) -> syn::Result<Tokens> {
    let name = &input.ident;
    let Marks { root, copied, .. } = marks(&input.attrs)?;
    if let Some(lifetime) = input.generics.lifetimes().next() {
        return Err(Error::new_spanned(lifetime, "an image holds no borrow: a Snapshot type has no lifetime"));
    }
    let mut generics = input.generics.clone();
    for parameter in generics.type_params_mut() {
        parameter.bounds.push(syn::parse_quote!(::romacs_snapshot::SnapshotSafe));
        parameter.bounds.push(syn::parse_quote!(::romacs_snapshot::Schema));
    }
    let (impl_generics, type_generics, where_clause) = generics.split_for_impl();
    let (walk, settle, renew, copy) = match &input.data {
        Data::Struct(data) => {
            let fields = fields(&data.fields)?;
            if !root && let Some(field) = fields.iter().find(|field| field.at_rest) {
                return Err(Error::new_spanned(&field.member, "only a `#[snapshot(root)]` has at-rest fields: no restore remakes one anywhere else"));
            }
            let (walk, settle, renew) = struct_bodies(&fields);
            (walk, settle, renew, struct_copy(&fields, copied.as_ref()))
        }
        Data::Enum(data) => {
            if root || copied.is_some() {
                return Err(Error::new(Span::call_site(), "a root, or a type with a copy's fix-up, is a struct"));
            }
            let (walk, settle, renew) = enum_bodies(data)?;
            (walk, settle, renew, enum_copy(data)?)
        }
        Data::Union(data) => return Err(Error::new_spanned(data.union_token, "a union's fields cannot be walked")),
    };
    let safe = (!root).then(|| quote! {
        // SAFETY: derived from the definition: every field is walked and
        // required SnapshotSafe (`Walk::field`), but declared at-rest
        // variants, which the type keeps inert in an image.
        unsafe impl #impl_generics ::romacs_snapshot::SnapshotSafe for #name #type_generics #where_clause {}
    });
    // Only a root has fields to remake; every other type keeps the default.
    let renew = root.then(|| quote! { fn renew(&mut self) { #renew } });
    Ok(quote! {
        #safe
        impl #impl_generics ::romacs_snapshot::Schema for #name #type_generics #where_clause {
            fn walk(&self, w: &mut ::romacs_snapshot::Walk<'_>) { let _ = &w; #walk }
            fn any(&self) -> ::std::option::Option<&dyn ::std::any::Any> { ::std::option::Option::Some(self) }
            fn settle(&mut self, s: &mut ::romacs_snapshot::Settle) { let _ = &s; #settle }
            #renew
            #copy
        }
    })
}

/// A struct's copy, whole and in steps: each walked field copied, in order,
/// each at-rest one its default, and each fresh one its default settled
/// (`copy::fresh`); the struct made from them passed through COPIED.
fn struct_copy(fields: &[Field<'_>], copied: Option<&syn::Path>) -> Tokens {
    let (walked, rest): (Vec<_>, Vec<_>) = fields.iter().partition(|field| !field.at_rest && !field.fresh);
    let fix = |made: Tokens| copied.map_or_else(|| made.clone(), |path| quote! { #path(#made) });
    let defaults: Vec<_> = rest.iter().map(|Field { member, ty, cfgs, fresh, .. }| if *fresh {
        quote! { #(#cfgs)* #member: ::romacs_snapshot::copy::fresh::<#ty>(), }
    } else {
        quote! { #(#cfgs)* #member: ::std::default::Default::default(), }
    }).collect();
    let copies = walked.iter().map(|Field { member, cfgs, .. }| quote! { #(#cfgs)* #member: ::romacs_snapshot::Schema::copy(&self.#member, c), });
    let whole = fix(quote! { Self { #(#copies)* #(#defaults)* } });
    let steps = walked.iter().map(|Field { member, cfgs, .. }| quote! {
        #(#cfgs)* {
            if p.at == k {
                match ::romacs_snapshot::Schema::copy_step(&self.#member, p.inner(), c) {
                    ::std::option::Option::Some(copy) => p.field(copy),
                    ::std::option::Option::None => return ::std::option::Option::None,
                }
                if c.tick() {
                    return ::std::option::Option::None;
                }
            }
            k += 1;
        }
    });
    let assembled = walked.iter().map(|Field { member, ty, cfgs, .. }| quote! { #(#cfgs)* #member: ::romacs_snapshot::copy::next_field::<#ty>(&mut copied), });
    let stepped = fix(quote! { Self { #(#assembled)* #(#defaults)* } });
    let weigh = walked.iter().map(|Field { member, cfgs, .. }| quote! { #(#cfgs)* if *budget == 0 { return; } ::romacs_snapshot::Schema::weigh(&self.#member, budget); });
    quote! {
        fn weigh(&self, budget: &mut usize) { #(#weigh)* let _ = budget; }
        fn copy(&self, c: &mut ::romacs_snapshot::Copier) -> Self { let _ = &c; #whole }
        fn copy_step(&self, p: &mut ::romacs_snapshot::Partial, c: &mut ::romacs_snapshot::Copier) -> ::std::option::Option<Self> {
            let mut k = 0usize;
            #(#steps)*
            let _ = (k, &c);
            let mut copied = p.take_fields();
            let _ = &mut copied;
            ::std::option::Option::Some(#stepped)
        }
    }
}

/// An enum's copy: each variant's payload copied field by field; an at-rest
/// variant disarmed by the type (`Disarm`).
fn enum_copy(data: &syn::DataEnum) -> syn::Result<Tokens> {
    let mut arms = Vec::new();
    for variant in &data.variants {
        let ident = &variant.ident;
        let cfgs = cfgs(&variant.attrs);
        let fields = fields(&variant.fields)?;
        if marks(&variant.attrs)?.at_rest {
            let pattern = match &variant.fields {
                Fields::Named(_) => quote! { Self::#ident { .. } },
                Fields::Unnamed(_) => quote! { Self::#ident(..) },
                Fields::Unit => quote! { Self::#ident },
            };
            arms.push(quote! { #(#cfgs)* #pattern => ::romacs_snapshot::Disarm::disarmed(self, c), });
            continue;
        }
        let bindings: Vec<_> = (0..fields.len()).map(|at| format_ident!("f{}", at)).collect();
        let members: Vec<_> = fields.iter().map(|field| &field.member).collect();
        let arm = match &variant.fields {
            Fields::Named(_) => quote! {
                Self::#ident { #(#members: #bindings),* } => Self::#ident { #(#members: ::romacs_snapshot::Schema::copy(#bindings, c)),* },
            },
            Fields::Unnamed(_) => quote! {
                Self::#ident(#(#bindings),*) => Self::#ident(#(::romacs_snapshot::Schema::copy(#bindings, c)),*),
            },
            Fields::Unit => quote! { Self::#ident => Self::#ident, },
        };
        arms.push(quote! { #(#cfgs)* #arm });
    }
    let body = if data.variants.is_empty() { quote! { match *self {} } } else { quote! { match self { #(#arms)* } } };
    let steps = enum_copy_steps(data)?;
    Ok(quote! {
        fn copy(&self, c: &mut ::romacs_snapshot::Copier) -> Self { let _ = &c; #body }
        #steps
    })
}

/// An enum's copy in steps and its weight: a variant's payload field by
/// field, as a struct's (`struct_copy`); an at-rest variant, and one with
/// no fields, in one step and weighing nothing.
fn enum_copy_steps(data: &syn::DataEnum) -> syn::Result<Tokens> {
    if data.variants.is_empty() {
        return Ok(Tokens::new());
    }
    let arms = data.variants.iter().map(variant_copy_step).collect::<syn::Result<Vec<_>>>()?;
    let weigh = data.variants.iter().map(variant_weigh);
    Ok(quote! {
        fn copy_step(&self, p: &mut ::romacs_snapshot::Partial, c: &mut ::romacs_snapshot::Copier) -> ::std::option::Option<Self> {
            match self { #(#arms)* }
        }
        fn weigh(&self, budget: &mut usize) {
            match self { #(#weigh)* }
        }
    })
}

/// VARIANT's pattern ignoring its fields.
fn any_fields(variant: &syn::Variant) -> Tokens {
    let ident = &variant.ident;
    match &variant.fields {
        Fields::Named(_) => quote! { Self::#ident { .. } },
        Fields::Unnamed(_) => quote! { Self::#ident(..) },
        Fields::Unit => quote! { Self::#ident },
    }
}

/// Whether VARIANT is copied in one step and weighs nothing: at rest, or
/// with no fields.
fn in_one_step(variant: &syn::Variant) -> bool {
    variant.fields.is_empty() || marks(&variant.attrs).is_ok_and(|marks| marks.at_rest)
}

/// VARIANT's arm of an enum's `copy_step`.
fn variant_copy_step(variant: &syn::Variant) -> syn::Result<Tokens> {
    let (ident, cfgs) = (&variant.ident, cfgs(&variant.attrs));
    let fields = fields(&variant.fields)?;
    marks(&variant.attrs)?;
    if in_one_step(variant) {
        let pattern = any_fields(variant);
        return Ok(quote! { #(#cfgs)* #pattern => ::std::option::Option::Some(::romacs_snapshot::Schema::copy(self, c)), });
    }
    let bindings: Vec<_> = (0..fields.len()).map(|at| format_ident!("f{}", at)).collect();
    let members: Vec<_> = fields.iter().map(|field| &field.member).collect();
    let types: Vec<_> = fields.iter().map(|field| field.ty).collect();
    let steps = bindings.iter().map(|binding| quote! {
        {
            if p.at == k {
                match ::romacs_snapshot::Schema::copy_step(#binding, p.inner(), c) {
                    ::std::option::Option::Some(copy) => p.field(copy),
                    ::std::option::Option::None => return ::std::option::Option::None,
                }
                if c.tick() {
                    return ::std::option::Option::None;
                }
            }
            k += 1;
        }
    });
    let (pattern, made) = if let Fields::Named(_) = &variant.fields {
        (quote! { Self::#ident { #(#members: #bindings),* } },
         quote! { Self::#ident { #(#members: ::romacs_snapshot::copy::next_field::<#types>(&mut copied)),* } })
    } else {
        (quote! { Self::#ident(#(#bindings),*) },
         quote! { Self::#ident(#(::romacs_snapshot::copy::next_field::<#types>(&mut copied)),*) })
    };
    Ok(quote! {
        #(#cfgs)* #pattern => {
            let mut k = 0usize;
            #(#steps)*
            let _ = k;
            let mut copied = p.take_fields();
            ::std::option::Option::Some(#made)
        }
    })
}

/// VARIANT's arm of an enum's `weigh`: its fields', in order.
fn variant_weigh(variant: &syn::Variant) -> Tokens {
    let (ident, cfgs) = (&variant.ident, cfgs(&variant.attrs));
    if in_one_step(variant) {
        let pattern = any_fields(variant);
        return quote! { #(#cfgs)* #pattern => {} };
    }
    let bindings: Vec<_> = (0..variant.fields.len()).map(|at| format_ident!("f{}", at)).collect();
    let members = variant.fields.iter().enumerate().map(|(at, field)| field.ident.clone().map_or_else(|| Member::Unnamed(Index::from(at)), Member::Named));
    let pattern = match &variant.fields {
        Fields::Named(_) => quote! { Self::#ident { #(#members: #bindings),* } },
        _ => quote! { Self::#ident(#(#bindings),*) },
    };
    quote! { #(#cfgs)* #pattern => { #(::romacs_snapshot::Schema::weigh(#bindings, budget);)* } }
}

/// A struct's walk, settling and renewal, field by field.
fn struct_bodies(fields: &[Field<'_>]) -> (Tokens, Tokens, Tokens) {
    let (walked, rest): (Vec<_>, Vec<_>) = fields.iter().partition(|field| !field.at_rest);
    let walk = walked.iter().map(|Field { member, label, cfgs, .. }| quote! { #(#cfgs)* w.field(#label, &self.#member); });
    let settle = walked.iter().map(|Field { member, cfgs, .. }| quote! { #(#cfgs)* ::romacs_snapshot::Schema::settle(&mut self.#member, s); });
    let renew = rest.iter().map(|Field { member, cfgs, .. }| quote! { #(#cfgs)* { self.#member = ::std::default::Default::default(); } });
    (quote! { #(#walk)* }, quote! { #(#settle)* }, quote! { #(#renew)* })
}

/// An enum's walk and settling, variant by variant: a variant is named to
/// the walk, then its payload's fields are met, unless it is at rest.
fn enum_bodies(data: &syn::DataEnum) -> syn::Result<(Tokens, Tokens, Tokens)> {
    let mut walk = Vec::new();
    let mut settle = Vec::new();
    for variant in &data.variants {
        let ident = &variant.ident;
        let label = ident.to_string();
        let cfgs = cfgs(&variant.attrs);
        let fields = fields(&variant.fields)?;
        if let Some(field) = fields.iter().find(|field| field.at_rest || field.fresh) {
            return Err(Error::new_spanned(&field.member, "a variant's payload is at rest or copied whole: mark the variant, or a struct's field"));
        }
        if marks(&variant.attrs)?.at_rest || fields.is_empty() {
            let pattern = match &variant.fields {
                Fields::Named(_) => quote! { Self::#ident { .. } },
                Fields::Unnamed(_) => quote! { Self::#ident(..) },
                Fields::Unit => quote! { Self::#ident },
            };
            walk.push(quote! { #(#cfgs)* #pattern => w.variant(#label), });
            settle.push(quote! { #(#cfgs)* #pattern => {} });
            continue;
        }
        // Bound to names of the derive's own, never a field's, which could be
        // the walk's or the settling's argument.
        let bindings: Vec<_> = (0..fields.len()).map(|at| format_ident!("f{}", at)).collect();
        let members = fields.iter().map(|field| &field.member);
        let pattern = if let Fields::Named(_) = &variant.fields {
            quote! { Self::#ident { #(#members: #bindings),* } }
        } else {
            quote! { Self::#ident(#(#bindings),*) }
        };
        let labels = fields.iter().map(|field| &field.label);
        walk.push(quote! { #(#cfgs)* #pattern => { w.variant(#label); #(w.field(#labels, #bindings);)* } });
        settle.push(quote! { #(#cfgs)* #pattern => { #(::romacs_snapshot::Schema::settle(#bindings, s);)* } });
    }
    let empty = data.variants.is_empty();
    let (walk, settle) = if empty {
        (quote! { match *self {} }, quote! { match *self {} })
    } else {
        (quote! { match self { #(#walk)* } }, quote! { match self { #(#settle)* } })
    };
    Ok((walk, settle, Tokens::new()))
}

#[cfg(test)]
mod tests {
    use super::marks;

    #[test]
    fn marks_are_read_and_an_unknown_one_is_refused() {
        let root: syn::DeriveInput = syn::parse_quote! { #[snapshot(root)] struct Kept { values: Vec<u8> } };
        let item = marks(&root.attrs).expect("parsed");
        assert!(item.root && !item.at_rest);
        let unknown: syn::DeriveInput = syn::parse_quote! { #[snapshot(other)] struct Kept { values: Vec<u8> } };
        assert!(marks(&unknown.attrs).is_err());
    }
}
