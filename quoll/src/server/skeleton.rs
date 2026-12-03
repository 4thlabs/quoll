//! The part of each layer of [`server`](super) that is the same in all: its `Layer`, which wraps a route in its
//! service, and the `Service` of that, ready when the route is, whose answer is a
//! [`ResponseFuture`](super::layer::ResponseFuture) that never fails.

/// The `Layer` impl of `$layer` and the `Service` impl of `$service`, ready when its field `$inner` is: each layer
/// keeps what it does in `layer` and `call`, and the bounds its service puts on the route's.
macro_rules! layer_and_service {
    (
        $layer:ident => $service:ident, ready when $inner:tt is;
        where { $($bounds:tt)* }
        fn layer(&$layer_self:ident, $route:ident) $layer_body:block
        fn call(&mut $call_self:ident, $request:pat) $call_body:block
    ) => {
        impl<S> ::tower_layer::Layer<S> for $layer {
            type Service = $service<S>;

            fn layer(&$layer_self, $route: S) -> Self::Service $layer_body
        }

        impl<S> ::tower_service::Service<::axum::extract::Request> for $service<S>
        where
            $($bounds)*
        {
            type Response = ::axum::response::Response;
            type Error = ::std::convert::Infallible;
            type Future = $crate::server::layer::ResponseFuture;

            fn poll_ready(
                &mut self,
                cx: &mut ::std::task::Context<'_>,
            ) -> ::std::task::Poll<Result<(), ::std::convert::Infallible>> {
                self.$inner.poll_ready(cx)
            }

            fn call(&mut $call_self, $request: ::axum::extract::Request) -> Self::Future $call_body
        }
    };
}

pub(crate) use layer_and_service;
