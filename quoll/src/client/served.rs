//! Where an api is served, which `Api::client` and [`Builder::build`](super::Builder::build) take: its URL, or a
//! server in the process.

/// Where an api is served, which `Api::client` and [`Builder::build`](super::Builder::build) take: a reference to its
/// URL, as `"http://localhost:8080"` or `&url`, or, with the feature `in-process`, to a `server::InProcess`, as
/// `&server`.
///
/// It is a `&` or a `&mut` to a `str`, a `String` or a `Cow<str>`, to a `server::InProcess`, or to std's pointers to
/// one, nested or not: `&`, `&mut`, `Box`, `Rc`, `Arc`, `cell::Ref` and `RefMut`, `MutexGuard`, the guards of an
/// `RwLock`, and `LazyLock`. Another type that derefs to a URL is given as `&*url`.
///
/// ```no_run
/// use std::sync::Arc;
///
/// use quoll::client;
/// # quoll::api! { pub api Api = "/api"; pub group Notes { GET "/notes" => list() -> String; } }
///
/// # fn run() -> quoll::Result<()> {
/// let api = Api::client("http://localhost:8080")?;
///
/// let url = format!("http://localhost:{}", 8080);
/// let api = client::builder().build::<Api>(&url)?;
///
/// let shared = Arc::new(url);
/// let api = Api::client(&shared)?;
/// # Ok(())
/// # }
/// ```
#[cfg_attr(
    not(feature = "in-process"),
    diagnostic::on_unimplemented(
        message = "`{Self}` is not where an api is served",
        label = "not the URL of an api",
        note = "give its URL, as `\"http://localhost:8080\"` or `&url`, or `&*url` when it derefs to one"
    )
)]
#[cfg_attr(
    feature = "in-process",
    diagnostic::on_unimplemented(
        message = "`{Self}` is not where an api is served",
        label = "not the URL of an api",
        note = "give its URL, as `\"http://localhost:8080\"` or `&url`, `&*url` when it derefs to one, or `&server` for a `server::InProcess`"
    )
)]
pub trait Served: sealed::Target {}

impl<T: sealed::Place + ?Sized> Served for &T {}

impl<T: sealed::Place + ?Sized> Served for &mut T {}

/// The chain `built` of a client of the api at `served`: with, last, the middleware that calls the server in the
/// process when `served` is one, whatever the middleware before, so that the request never reaches the network.
pub(crate) fn chain_to(
    built: reqwest_middleware::ClientBuilder,
    served: &impl Served,
) -> reqwest_middleware::ClientWithMiddleware {
    #[cfg(feature = "in-process")]
    if let Some(server) = served.server() {
        return built.with_arc(server).build();
    }

    #[cfg(not(feature = "in-process"))]
    let _ = served;

    built.build()
}

mod sealed {
    use std::borrow::Cow;
    use std::cell::{Ref, RefMut};
    use std::rc::Rc;
    use std::sync::{Arc, LazyLock, MutexGuard, RwLockReadGuard, RwLockWriteGuard};

    #[cfg(feature = "in-process")]
    use reqwest_middleware::Middleware;

    /// What a client is given of where an api is served, which no application calls.
    pub trait Target {
        /// The URL of the api, which a client parses and writes each route's path after.
        fn url(&self) -> &str;

        /// The middleware that answers each request in the process, last in the chain, for a server in the process.
        #[cfg(feature = "in-process")]
        fn server(&self) -> Option<Arc<dyn Middleware>>;
    }

    impl<T: Place + ?Sized> Target for &T {
        fn url(&self) -> &str {
            (**self).url()
        }

        #[cfg(feature = "in-process")]
        fn server(&self) -> Option<Arc<dyn Middleware>> {
            (**self).server()
        }
    }

    impl<T: Place + ?Sized> Target for &mut T {
        fn url(&self) -> &str {
            (**self).url()
        }

        #[cfg(feature = "in-process")]
        fn server(&self) -> Option<Arc<dyn Middleware>> {
            (**self).server()
        }
    }

    /// What a reference given as [`Served`](super::Served) points to: one impl per type, as overloads, since a
    /// blanket impl on `Deref` would conflict with the one on `str`.
    #[cfg_attr(
        not(feature = "in-process"),
        diagnostic::on_unimplemented(
            message = "`{Self}` is not where an api is served",
            label = "not the URL of an api",
            note = "give its URL, as `\"http://localhost:8080\"` or `&url`, or `&*url` when it derefs to one"
        )
    )]
    #[cfg_attr(
        feature = "in-process",
        diagnostic::on_unimplemented(
            message = "`{Self}` is not where an api is served",
            label = "not the URL of an api",
            note = "give its URL, as `\"http://localhost:8080\"` or `&url`, `&*url` when it derefs to one, or `&server` for a `server::InProcess`"
        )
    )]
    pub trait Place {
        /// The URL of the api.
        fn url(&self) -> &str;

        /// The middleware of a server in the process, and `None` for a URL.
        #[cfg(feature = "in-process")]
        fn server(&self) -> Option<Arc<dyn Middleware>> {
            None
        }
    }

    impl Place for str {
        fn url(&self) -> &str {
            self
        }
    }

    impl Place for String {
        fn url(&self) -> &str {
            self
        }
    }

    impl Place for Cow<'_, str> {
        fn url(&self) -> &str {
            self
        }
    }

    #[cfg(feature = "in-process")]
    impl Place for crate::server::InProcess {
        fn url(&self) -> &str {
            crate::server::in_process::ADDRESS
        }

        fn server(&self) -> Option<Arc<dyn Middleware>> {
            Some(self.calls())
        }
    }

    /// `Place` through each of std's pointers whose target is a `Place`.
    macro_rules! through {
        ($([$($bounds:tt)*] $pointer:ty;)*) => {
            $(
                impl<$($bounds)*> Place for $pointer {
                    fn url(&self) -> &str {
                        (**self).url()
                    }

                    #[cfg(feature = "in-process")]
                    fn server(&self) -> Option<Arc<dyn Middleware>> {
                        (**self).server()
                    }
                }
            )*
        };
    }

    through! {
        [T: Place + ?Sized] &T;
        [T: Place + ?Sized] &mut T;
        [T: Place + ?Sized] Box<T>;
        [T: Place + ?Sized] Rc<T>;
        [T: Place + ?Sized] Arc<T>;
        [T: Place + ?Sized] Ref<'_, T>;
        [T: Place + ?Sized] RefMut<'_, T>;
        [T: Place + ?Sized] MutexGuard<'_, T>;
        [T: Place + ?Sized] RwLockReadGuard<'_, T>;
        [T: Place + ?Sized] RwLockWriteGuard<'_, T>;
        [T: Place, F: FnOnce() -> T] LazyLock<T, F>;
    }
}
