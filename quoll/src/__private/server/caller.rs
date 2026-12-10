//! The caller of a route that takes a scheme: the one its service makes of the request's credential, or the one the
//! app gave a tool call with `Tools::with_caller`, which no credential of the request is read for.

use std::ops::Deref;
use std::sync::Arc;

use http::Extensions;

use crate::{Authenticate, ServerScheme};

/// The caller a route's handler receives, by reference.
#[derive(Debug)]
pub enum RouteCaller<T> {
    /// The service's, made of the request's credential: the request's own.
    Authenticated(T),
    /// The app's, given to a tool call: its other calls share it.
    Given(Arc<T>),
}

impl<T> Deref for RouteCaller<T> {
    type Target = T;

    fn deref(&self) -> &T {
        match self {
            Self::Authenticated(caller) => caller,
            Self::Given(caller) => caller,
        }
    }
}

/// Whether a cached route's caller is one the app gave: `()` on a route that takes no scheme, and an `Option` on one
/// whose scheme is optional.
pub trait IsGiven {
    /// Whether the app gave it.
    fn is_given(&self) -> bool;
}

impl IsGiven for () {
    fn is_given(&self) -> bool {
        false
    }
}

impl<T> IsGiven for RouteCaller<T> {
    fn is_given(&self) -> bool {
        matches!(self, Self::Given(_))
    }
}

impl<T: IsGiven> IsGiven for Option<T> {
    fn is_given(&self) -> bool {
        self.as_ref().is_some_and(T::is_given)
    }
}

/// The caller the app gave the service `A` for the scheme `S`, in the extensions of a tool call's request: a type of
/// its own for each service and each scheme. It is the crate's own, so that neither the network nor the model's
/// arguments give one.
struct Given<A: Authenticate<S>, S: ServerScheme>(Arc<A::Caller>);

impl<A: Authenticate<S>, S: ServerScheme> Clone for Given<A, S> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

/// Gives `caller` to the service `A` for the scheme `S`, in `extensions`, in the place of the one given before.
pub(crate) fn give<A: Authenticate<S>, S: ServerScheme>(
    extensions: &mut Extensions,
    caller: A::Caller,
) {
    extensions.insert(Given::<A, S>(Arc::new(caller)));
}

/// The caller that `extensions`, those of a request, give the service `A` for the scheme `S`.
pub(super) fn given<A: Authenticate<S>, S: ServerScheme>(
    extensions: &Extensions,
) -> Option<Arc<A::Caller>> {
    extensions
        .get()
        .map(|Given::<A, S>(caller)| Arc::clone(caller))
}
