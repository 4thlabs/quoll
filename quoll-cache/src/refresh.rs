//! The load an event starts, which its caller may await.

use std::fmt;
use std::future::IntoFuture;

use futures_util::future::BoxFuture;

use crate::Error;
use crate::table::{Done, outcome};

/// The load that [`Cache::refresh`](crate::Cache::refresh) starts.
///
/// The load runs whether this is awaited or dropped. Awaited, it gives the value of a load that started after the
/// call, or that load's error.
pub struct Refresh<V> {
    done: Done<V>,
}

impl<V> Refresh<V> {
    pub(crate) fn new(done: Done<V>) -> Self {
        Self { done }
    }
}

impl<V> fmt::Debug for Refresh<V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Refresh").finish_non_exhaustive()
    }
}

impl<V> IntoFuture for Refresh<V>
where
    V: Clone + Send + Sync + 'static,
{
    type Output = Result<V, Error>;
    type IntoFuture = BoxFuture<'static, Result<V, Error>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(outcome(self.done))
    }
}
