//! `#[derive(RlpEncodable, RlpDecodable)]` for `quorum-rlp`.
//!
//! A struct is encoded as an RLP list of its fields in declaration order, like Go's
//! reflection-driven struct encoder. Field attributes mirror Go's `rlp:"..."` struct tags:
//!
//! | attribute | Go tag | meaning |
//! |---|---|---|
//! | `#[rlp(skip)]` | `rlp:"-"` | field is ignored (decoded as `Default::default()`) |
//! | `#[rlp(tail)]` | `rlp:"tail"` | last field, a `Vec<T>`: on decoding swallows all remaining list elements (encoding writes the elements inline, without a list header, as Go's `makeSliceWriter` does for tail fields) |
//! | `#[rlp(nil)]` | `rlp:"nil"` | `Option<T>` field: `None` is the empty value of `T`'s default nil kind (string for integers/bool/strings/byte arrays, list otherwise) |
//! | `#[rlp(nil_string)]` / `#[rlp(nil_list)]` | `rlp:"nilString"` / `rlp:"nilList"` | `Option<T>` field with an explicit nil kind |
//! | `#[rlp(optional)]` | `rlp:"optional"` (go-ethereum >= 1.10.4; **not** in the 1.10.3 tree this port follows) | trailing field that may be absent; absent means `Default::default()` / `None`; trailing default values are omitted when encoding |
//!
//! `Vec<T>` fields (`T` other than `u8`) are encoded as RLP lists of `T`; `Vec<u8>` is a string.
//! A field attribute `#[rlp(go_name = "Field")]` sets the field name used in error contexts
//! (`decoding into (main.T).Field`); the default is the Rust field name.
//! The struct attribute `#[rlp(go_name = "types.AccessTuple")]` sets the type name used in
//! decode error messages (Go's `reflect.Type.String()`); the default is the Rust type name.

use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::{format_ident, quote};
use syn::{
    parse_macro_input, Data, DeriveInput, Error, Field, Fields, GenericArgument, Ident, LitStr, PathArguments,
    Type,
};

#[derive(PartialEq, Clone, Copy)]
enum NilTag {
    None,
    Default,
    String,
    List,
}

struct FieldInfo<'a> {
    ident: &'a Ident,
    name: String,
    ty: &'a Type,
    skip: bool,
    tail: bool,
    optional: bool,
    nil: NilTag,
    /// `Some(T)` when the field type is `Vec<T>` with `T != u8`.
    vec_elem: Option<&'a Type>,
    /// `Some(T)` when the field type is `Option<T>`.
    opt_inner: Option<&'a Type>,
}

fn generic_arg<'a>(ty: &'a Type, outer: &str) -> Option<&'a Type> {
    if let Type::Path(p) = ty {
        if p.qself.is_none() {
            if let Some(seg) = p.path.segments.last() {
                if seg.ident == outer {
                    if let PathArguments::AngleBracketed(a) = &seg.arguments {
                        if a.args.len() == 1 {
                            if let GenericArgument::Type(t) = &a.args[0] {
                                return Some(t);
                            }
                        }
                    }
                }
            }
        }
    }
    None
}

/// Strips `Box<..>` wrappers: a Go pointer's nil kind is the nil kind of its pointee.
fn peel_box(mut ty: &Type) -> &Type {
    while let Some(inner) = generic_arg(ty, "Box") {
        ty = inner;
    }
    ty
}

fn is_u8(ty: &Type) -> bool {
    matches!(ty, Type::Path(p) if p.qself.is_none() && p.path.is_ident("u8"))
}

fn parse_fields(data: &Data) -> Result<Vec<FieldInfo<'_>>, Error> {
    let fields = match data {
        Data::Struct(s) => match &s.fields {
            Fields::Named(n) => &n.named,
            _ => return Err(Error::new_spanned(&s.fields, "RLP derive supports structs with named fields only")),
        },
        Data::Enum(e) => return Err(Error::new_spanned(e.enum_token, "RLP derive supports structs only")),
        Data::Union(u) => return Err(Error::new_spanned(u.union_token, "RLP derive supports structs only")),
    };
    let mut out = Vec::new();
    for f in fields {
        out.push(parse_field(f)?);
    }
    // Go typecache rules (structFields/parseStructTag) plus upstream `optional` rules.
    let live: Vec<&FieldInfo> = out.iter().filter(|f| !f.skip).collect();
    for (i, f) in live.iter().enumerate() {
        let last = i + 1 == live.len();
        if f.tail && !last {
            return Err(Error::new_spanned(f.ident, "rlp: invalid struct tag \"tail\" (must be on last field)"));
        }
        if f.tail && f.vec_elem.is_none() {
            return Err(Error::new_spanned(f.ident, "rlp: invalid struct tag \"tail\" (field type is not slice)"));
        }
        if f.tail && f.optional {
            return Err(Error::new_spanned(f.ident, "rlp: struct tags \"tail\" and \"optional\" cannot be combined"));
        }
        if f.nil != NilTag::None && f.opt_inner.is_none() {
            return Err(Error::new_spanned(f.ident, "rlp: invalid struct tag \"nil\" (field is not a pointer)"));
        }
        if !f.optional && live[..i].iter().any(|g| g.optional) && !f.tail {
            return Err(Error::new_spanned(
                f.ident,
                "rlp: invalid struct tag \"optional\" (must be on all trailing fields)",
            ));
        }
    }
    Ok(out)
}

fn parse_field(f: &Field) -> Result<FieldInfo<'_>, Error> {
    let ident = f.ident.as_ref().expect("named");
    let mut info = FieldInfo {
        ident,
        name: ident.to_string(),
        ty: &f.ty,
        skip: false,
        tail: false,
        optional: false,
        nil: NilTag::None,
        vec_elem: generic_arg(&f.ty, "Vec").filter(|t| !is_u8(t)),
        opt_inner: generic_arg(&f.ty, "Option"),
    };
    for attr in &f.attrs {
        if !attr.path().is_ident("rlp") {
            continue;
        }
        attr.parse_nested_meta(|m| {
            let p = &m.path;
            if p.is_ident("skip") {
                info.skip = true;
            } else if p.is_ident("tail") {
                info.tail = true;
            } else if p.is_ident("optional") {
                info.optional = true;
            } else if p.is_ident("nil") {
                info.nil = NilTag::Default;
            } else if p.is_ident("nil_string") {
                info.nil = NilTag::String;
            } else if p.is_ident("nil_list") {
                info.nil = NilTag::List;
            } else if p.is_ident("go_name") {
                info.name = m.value()?.parse::<LitStr>()?.value();
            } else {
                return Err(m.error("rlp: unknown struct tag (expected skip, tail, nil, nil_string, nil_list, optional, go_name)"));
            }
            Ok(())
        })?;
    }
    Ok(info)
}

fn go_name(input: &DeriveInput) -> Result<Option<LitStr>, Error> {
    let mut name = None;
    for attr in &input.attrs {
        if attr.path().is_ident("rlp") {
            attr.parse_nested_meta(|m| {
                if m.path.is_ident("go_name") {
                    name = Some(m.value()?.parse::<LitStr>()?);
                    Ok(())
                } else {
                    Err(m.error("unknown rlp struct attribute (expected go_name = \"...\")"))
                }
            })?;
        }
    }
    Ok(name)
}

fn nil_kind_expr(f: &FieldInfo<'_>, encode: bool) -> TokenStream2 {
    let inner = peel_box(f.opt_inner.expect("checked"));
    match f.nil {
        NilTag::String => quote!(::quorum_rlp::Kind::String),
        NilTag::List => quote!(::quorum_rlp::Kind::List),
        _ if encode => quote!(<#inner as ::quorum_rlp::Encodable>::rlp_nil_kind()),
        _ => quote!(<#inner as ::quorum_rlp::Decodable>::rlp_nil_kind()),
    }
}

fn add_bounds(generics: &syn::Generics, bound: TokenStream2) -> syn::Generics {
    let mut g = generics.clone();
    for p in g.type_params_mut() {
        p.bounds.push(syn::parse2(bound.clone()).expect("bound"));
    }
    g
}

/// Derives `quorum_rlp::Encodable` for a struct (encoded as a list of its fields).
#[proc_macro_derive(RlpEncodable, attributes(rlp))]
pub fn derive_encodable(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    expand_encodable(&input).unwrap_or_else(|e| e.to_compile_error()).into()
}

/// Derives `quorum_rlp::Decodable` for a struct (decoded from a list of its fields).
#[proc_macro_derive(RlpDecodable, attributes(rlp))]
pub fn derive_decodable(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    expand_decodable(&input).unwrap_or_else(|e| e.to_compile_error()).into()
}

fn expand_encodable(input: &DeriveInput) -> Result<TokenStream2, Error> {
    let fields = parse_fields(&input.data)?;
    let name = &input.ident;
    let generics = add_bounds(&input.generics, quote!(::quorum_rlp::Encodable));
    let (ig, tg, wc) = generics.split_for_impl();

    let mut required = Vec::new();
    let mut optional = Vec::new();
    for f in fields.iter().filter(|f| !f.skip) {
        let id = f.ident;
        // Encoding of the field value `v` (an expression of type &T).
        let enc = |v: TokenStream2| -> TokenStream2 {
            if f.nil != NilTag::None {
                let k = nil_kind_expr(f, true);
                quote!(::quorum_rlp::append_option(__o, #v, #k);)
            } else if let (None, Some(_), false) = (f.vec_elem, f.opt_inner, f.optional) {
                // Untagged Go pointer field: nil is the empty value of the pointee's kind.
                let k = nil_kind_expr(f, true);
                quote!(::quorum_rlp::append_option(__o, #v, #k);)
            } else if f.tail {
                // Go makeSliceWriter with the tail tag: elements are written inline, no list header.
                quote!(for __x in (#v).iter() { ::quorum_rlp::Encodable::rlp_append(__x, __o); })
            } else if f.vec_elem.is_some() {
                quote!(::quorum_rlp::encode_slice(__o, #v);)
            } else if f.optional && f.opt_inner.is_some() {
                // Option<T> optional without nil tag: a non-trailing None is the empty value.
                let inner = peel_box(f.opt_inner.unwrap());
                quote!(match #v {
                    Some(__x) => ::quorum_rlp::Encodable::rlp_append(__x, __o),
                    None => ::quorum_rlp::append_nil(__o, <#inner as ::quorum_rlp::Encodable>::rlp_nil_kind()),
                })
            } else {
                quote!(::quorum_rlp::Encodable::rlp_append(#v, __o);)
            }
        };
        if f.optional {
            let absent = if f.opt_inner.is_some() {
                quote!(self.#id.is_none())
            } else if f.vec_elem.is_some() {
                quote!(self.#id.is_empty())
            } else {
                { let ty = f.ty; quote!(::core::cmp::PartialEq::eq(&self.#id, &<#ty as ::core::default::Default>::default())) }
            };
            optional.push((enc(quote!(&self.#id)), absent));
        } else {
            required.push(enc(quote!(&self.#id)));
        }
    }
    let n_opt = optional.len();
    let opt_absent: Vec<_> = optional.iter().map(|(_, a)| a.clone()).collect();
    let opt_enc: Vec<TokenStream2> = optional
        .iter()
        .enumerate()
        .map(|(i, (e, _))| {
            let idx = i + 1;
            quote!(if __n >= #idx { #e })
        })
        .collect();
    let opt_count = if n_opt == 0 {
        quote!()
    } else {
        let checks: Vec<TokenStream2> = (0..n_opt)
            .rev()
            .map(|i| {
                let a = &opt_absent[i];
                let idx = i; // number of fields kept if field i (and everything after) is absent
                quote!(if __n == #i + 1 && #a { __n = #idx; })
            })
            .collect();
        quote!(let mut __n: usize = #n_opt; #(#checks)*)
    };
    Ok(quote! {
        impl #ig ::quorum_rlp::Encodable for #name #tg #wc {
            fn rlp_append(&self, __out: &mut ::std::vec::Vec<u8>) {
                ::quorum_rlp::encode_list(__out, |__o| {
                    #(#required)*
                    #opt_count
                    #(#opt_enc)*
                });
            }
        }
    })
}

fn expand_decodable(input: &DeriveInput) -> Result<TokenStream2, Error> {
    let fields = parse_fields(&input.data)?;
    let name = &input.ident;
    let generics = add_bounds(&input.generics, quote!(::quorum_rlp::Decodable));
    let (ig, tg, wc) = generics.split_for_impl();
    let go = go_name(input)?;
    let type_name_fn = match go {
        Some(lit) => quote! {
            fn rlp_type_name() -> ::quorum_rlp::__private::Cow<'static, str> {
                ::quorum_rlp::__private::Cow::Borrowed(#lit)
            }
        },
        None => quote!(),
    };

    let mut lets = Vec::new();
    let mut inits = Vec::new();
    for (i, f) in fields.iter().enumerate() {
        let id = f.ident;
        let var = format_ident!("__f{}", i);
        let ty = f.ty;
        let nm = &f.name;
        let expr = if f.skip {
            quote!(::core::default::Default::default())
        } else if f.tail {
            let el = f.vec_elem.unwrap();
            quote!(::quorum_rlp::__private::field_tail::<#el>(&mut __l, #nm)?)
        } else {
            let inner = if f.nil != NilTag::None {
                let t = f.opt_inner.unwrap();
                let k = nil_kind_expr(f, false);
                quote!(::quorum_rlp::__private::field_nil::<#t, Self>(&mut __l, #nm, #k)?)
            } else if let Some(el) = f.vec_elem {
                quote!(::quorum_rlp::__private::field_vec::<#el, Self>(&mut __l, #nm)?)
            } else if f.optional && f.opt_inner.is_some() {
                let t = f.opt_inner.unwrap();
                quote!(Some(__l.field::<#t, Self>(#nm)?))
            } else {
                quote!(__l.field::<#ty, Self>(#nm)?)
            };
            if f.optional {
                let absent = if f.opt_inner.is_some() {
                    quote!(None)
                } else {
                    quote!(::core::default::Default::default())
                };
                quote!(if __l.is_empty() { #absent } else { #inner })
            } else {
                inner
            }
        };
        lets.push(quote!(let #var = #expr;));
        inits.push(quote!(#id: #var));
    }
    Ok(quote! {
        impl #ig ::quorum_rlp::Decodable for #name #tg #wc {
            fn rlp_decode(__buf: &mut &[u8]) -> ::quorum_rlp::Result<Self> {
                let mut __l = ::quorum_rlp::ListDecoder::new_for::<Self>(__buf)?;
                #(#lets)*
                __l.finish_for::<Self>()?;
                Ok(Self { #(#inits),* })
            }
            #type_name_fn
        }
    })
}
