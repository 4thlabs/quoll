//! The server's code of the routes with a `#[cache(...)]`: a cache per route, made with the router, keyed by a struct
//! that derives `Clone`, `Eq` and `Hash` from the route's credential and arguments, and the writes of the group, which
//! forget the group's cached answers once their handler succeeds.
//!
//! A field of the key is the type the contract writes, so that an argument or a credential with no `Hash` or `Eq` is
//! one error of rustc's per missing trait, on its type: the derived impls exist whatever their fields, and nothing
//! else asks for those traits.

use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote, quote_spanned};
use syn::Ident;

use crate::model::{Group, Method, Route};

/// The cached routes of a group, each with the names of its cache and of its key.
pub(super) struct Caches {
    routes: Vec<Cached>,
}

/// A route with a `#[cache(...)]`.
struct Cached {
    index: usize,
    cache: Ident,
    key: Ident,
    credential: Ident,
}

impl Caches {
    pub(super) fn of(group: &Group) -> Self {
        let routes = group
            .routes
            .iter()
            .enumerate()
            .filter(|(_, route)| route.cache.is_some())
            .map(|(index, _)| Cached {
                index,
                cache: format_ident!("__quoll_cache_{}", index, span = Span::mixed_site()),
                key: format_ident!("__QuollKey{}", index, span = Span::mixed_site()),
                credential: format_ident!("__QuollCredential{}", index, span = Span::mixed_site()),
            })
            .collect();

        Self { routes }
    }

    fn own(&self, index: usize) -> Option<&Cached> {
        self.routes.iter().find(|cached| cached.index == index)
    }

    /// The key of each cached route, and its cache, made with the router: two routers share none.
    pub(super) fn made(&self, group: &Group) -> TokenStream {
        let made = self.routes.iter().map(|cached| {
            let route = &group.routes[cached.index];
            let attr = route.cache.as_ref().expect("a cached route");
            let (fresh, stale) = (attr.fresh_ms, attr.stale_ms);
            let capacity = match attr.capacity {
                Some(capacity) => quote! { ::core::option::Option::Some(#capacity) },
                None => quote! { ::core::option::Option::None },
            };
            let (key, cache) = (&cached.key, &cached.cache);
            let types = route.params.iter().map(|param| &param.ty);
            let credential = route.auth.as_ref().map(|auth| {
                let name = &cached.credential;
                let schemes = crate::scheme::schemes_type(&auth.schemes);
                let span = auth
                    .schemes
                    .first()
                    .map_or_else(Span::call_site, |scheme| scheme.span());
                // Spanned on the scheme, which a credential with no `Hash` or `Eq` is the mistake of.
                let found = quote_spanned! {span=>
                    ::core::option::Option<<#schemes as ::quoll::__private::server::Credentials>::Found>
                };

                quote! {
                    #[derive(::core::clone::Clone, ::core::cmp::PartialEq, ::core::cmp::Eq, ::core::hash::Hash)]
                    struct #name(#found);
                }
            });
            let credential_field = route.auth.as_ref().map(|_| {
                let name = &cached.credential;

                quote! { #name, }
            });

            quote! {
                #credential

                #[derive(::core::clone::Clone, ::core::cmp::PartialEq, ::core::cmp::Eq, ::core::hash::Hash)]
                struct #key(#credential_field #(#types),*);

                let #cache = ::quoll::__private::server::RouteCache::<#key>::new(#fresh, #stale, #capacity);
            }
        });

        quote! { #(#made)* }
    }

    /// The reads of a cached route's caller: the credential, kept for the key, then the caller the service makes of
    /// it. `None` for a route that is not cached.
    pub(super) fn authenticate(
        &self,
        index: usize,
        route: &Route,
        names: &Names,
    ) -> Option<TokenStream> {
        let cached = self.own(index)?;
        let auth = route.auth.as_ref()?;
        let Names {
            service,
            request,
            caller,
            credential,
        } = names;
        let challenges = crate::scheme::schemes_type(&auth.schemes);
        let wrapper = &cached.credential;
        let required = (!auth.optional).then(|| {
            quote! {
                let #caller = ::quoll::__private::server::required(#caller)?;
            }
        });

        Some(quote! {
            let #credential = #wrapper(#request.credential::<#challenges, _>(&*#service)?);
            let #caller = ::quoll::__private::server::caller::<#challenges, _>(
                &*#service,
                ::core::clone::Clone::clone(&#credential).0,
            )
            .await?;
            #required
        })
    }

    /// How a cached route's handler takes its caller, which the run of its load shares: `None` for a route that is
    /// not cached.
    pub(super) fn caller_arg(
        &self,
        index: usize,
        route: &Route,
        caller: &Ident,
    ) -> Option<TokenStream> {
        self.own(index)?;

        let auth = route.auth.as_ref()?;

        Some(if auth.optional {
            quote! { ::core::option::Option::as_ref(&*#caller), }
        } else {
            quote! { &*#caller, }
        })
    }

    /// The answer of a cached route, `answer` being the handler's: the key made of the credential and the arguments,
    /// and the run of the handler, with this request's caller and arguments, which the load of the key runs.
    pub(super) fn answer(
        &self,
        index: usize,
        route: &Route,
        names: &Names,
        answer: TokenStream,
    ) -> TokenStream {
        let Some(cached) = self.own(index) else {
            return answer;
        };
        let Names {
            service,
            request,
            caller,
            credential,
        } = names;
        let (cache, key_type) = (&cached.cache, &cached.key);
        let key = Ident::new("key", Span::mixed_site());
        let run = Ident::new("run", Span::mixed_site());
        let challenges =
            crate::scheme::schemes_type(route.auth.as_ref().map_or(&[], |auth| &auth.schemes));
        let args: Vec<&Ident> = route.params.iter().map(|param| &param.name).collect();
        let (credential_field, credential_pattern, shared_caller, cloned_caller) = match route.auth
        {
            Some(_) => (
                quote! { #credential, },
                quote! { _, },
                quote! { let #caller = ::std::sync::Arc::new(#caller); },
                quote! { let #caller = ::std::sync::Arc::clone(&#caller); },
            ),
            None => Default::default(),
        };

        quote! {
            let #key = #key_type(#credential_field #(#args),*);
            #shared_caller
            let #run = {
                let #key = ::core::clone::Clone::clone(&#key);

                move || {
                    let #service = ::std::sync::Arc::clone(&#service);
                    #cloned_caller
                    let #key_type(#credential_pattern #(#args),*) = ::core::clone::Clone::clone(&#key);

                    async move { #answer }
                }
            };

            ::core::result::Result::Ok(
                #cache.answer::<#challenges, _, _>(#key, #request.detached(), #run).await
            )
        }
    }

    /// The call of a write's handler, which forgets the answers of the group's cached routes once it succeeds: a write
    /// refused, with a 4xx or a 5xx, forgets nothing.
    pub(super) fn forgetting(&self, route: &Route, call: TokenStream) -> TokenStream {
        if !self.forgets(route) {
            return call;
        }

        let result = Ident::new("result", Span::mixed_site());
        let caches = self.routes.iter().map(|cached| &cached.cache);

        quote! {
            {
                let #result = #call;

                if #result.is_ok() {
                    #(#caches.forget_all();)*
                }

                #result
            }
        }
    }

    fn forgets(&self, route: &Route) -> bool {
        !self.routes.is_empty() && !matches!(route.method, Method::Get | Method::Head)
    }

    /// The caches a route's handler holds: its own, or the group's for a write.
    pub(super) fn held(&self, index: usize, route: &Route) -> Vec<&Ident> {
        if self.forgets(route) {
            return self.routes.iter().map(|cached| &cached.cache).collect();
        }

        self.own(index)
            .map(|cached| &cached.cache)
            .into_iter()
            .collect()
    }

    pub(super) fn is_cached(&self, index: usize) -> bool {
        self.own(index).is_some()
    }
}

/// The names the handler of a route binds.
pub(super) struct Names {
    pub(super) service: Ident,
    pub(super) request: Ident,
    pub(super) caller: Ident,
    pub(super) credential: Ident,
}
