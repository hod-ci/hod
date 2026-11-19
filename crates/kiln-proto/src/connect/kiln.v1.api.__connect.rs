///Shorthand for `OwnedView<TriggerRunRequestView<'static>>`.
pub type OwnedTriggerRunRequestView = ::buffa::view::OwnedView<
    crate::generated::kiln::v1::__buffa::view::TriggerRunRequestView<'static>,
>;
///Shorthand for `OwnedView<TriggerRunResponseView<'static>>`.
pub type OwnedTriggerRunResponseView = ::buffa::view::OwnedView<
    crate::generated::kiln::v1::__buffa::view::TriggerRunResponseView<'static>,
>;
///Shorthand for `OwnedView<GetRunRequestView<'static>>`.
pub type OwnedGetRunRequestView = ::buffa::view::OwnedView<
    crate::generated::kiln::v1::__buffa::view::GetRunRequestView<'static>,
>;
///Shorthand for `OwnedView<GetRunResponseView<'static>>`.
pub type OwnedGetRunResponseView = ::buffa::view::OwnedView<
    crate::generated::kiln::v1::__buffa::view::GetRunResponseView<'static>,
>;
///Shorthand for `OwnedView<ListRunsRequestView<'static>>`.
pub type OwnedListRunsRequestView = ::buffa::view::OwnedView<
    crate::generated::kiln::v1::__buffa::view::ListRunsRequestView<'static>,
>;
///Shorthand for `OwnedView<ListRunsResponseView<'static>>`.
pub type OwnedListRunsResponseView = ::buffa::view::OwnedView<
    crate::generated::kiln::v1::__buffa::view::ListRunsResponseView<'static>,
>;
///Shorthand for `OwnedView<CancelRunRequestView<'static>>`.
pub type OwnedCancelRunRequestView = ::buffa::view::OwnedView<
    crate::generated::kiln::v1::__buffa::view::CancelRunRequestView<'static>,
>;
///Shorthand for `OwnedView<CancelRunResponseView<'static>>`.
pub type OwnedCancelRunResponseView = ::buffa::view::OwnedView<
    crate::generated::kiln::v1::__buffa::view::CancelRunResponseView<'static>,
>;
///Shorthand for `OwnedView<GetLogsRequestView<'static>>`.
pub type OwnedGetLogsRequestView = ::buffa::view::OwnedView<
    crate::generated::kiln::v1::__buffa::view::GetLogsRequestView<'static>,
>;
///Shorthand for `OwnedView<GetLogsResponseView<'static>>`.
pub type OwnedGetLogsResponseView = ::buffa::view::OwnedView<
    crate::generated::kiln::v1::__buffa::view::GetLogsResponseView<'static>,
>;
impl ::connectrpc::Encodable<crate::generated::kiln::v1::TriggerRunResponse>
for crate::generated::kiln::v1::__buffa::view::TriggerRunResponseView<'_> {
    fn encode(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::buffa::bytes::Bytes, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body(self, codec)
    }
}
impl ::connectrpc::Encodable<crate::generated::kiln::v1::TriggerRunResponse>
for ::buffa::view::OwnedView<
    crate::generated::kiln::v1::__buffa::view::TriggerRunResponseView<'static>,
> {
    fn encode(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::buffa::bytes::Bytes, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body(self.reborrow(), codec)
    }
    /// An `OwnedView` still holds the buffer it was decoded from, so
    /// its large fields can be handed to the response body by
    /// reference count instead of copied. The bare view impl above
    /// cannot do this: it has borrows but no buffer to name.
    fn encode_segments(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::connectrpc::EncodedBody, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body_segments(
            self.reborrow(),
            self.bytes(),
            codec,
        )
    }
}
impl ::connectrpc::Encodable<crate::generated::kiln::v1::GetRunResponse>
for crate::generated::kiln::v1::__buffa::view::GetRunResponseView<'_> {
    fn encode(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::buffa::bytes::Bytes, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body(self, codec)
    }
}
impl ::connectrpc::Encodable<crate::generated::kiln::v1::GetRunResponse>
for ::buffa::view::OwnedView<
    crate::generated::kiln::v1::__buffa::view::GetRunResponseView<'static>,
> {
    fn encode(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::buffa::bytes::Bytes, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body(self.reborrow(), codec)
    }
    /// An `OwnedView` still holds the buffer it was decoded from, so
    /// its large fields can be handed to the response body by
    /// reference count instead of copied. The bare view impl above
    /// cannot do this: it has borrows but no buffer to name.
    fn encode_segments(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::connectrpc::EncodedBody, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body_segments(
            self.reborrow(),
            self.bytes(),
            codec,
        )
    }
}
impl ::connectrpc::Encodable<crate::generated::kiln::v1::ListRunsResponse>
for crate::generated::kiln::v1::__buffa::view::ListRunsResponseView<'_> {
    fn encode(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::buffa::bytes::Bytes, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body(self, codec)
    }
}
impl ::connectrpc::Encodable<crate::generated::kiln::v1::ListRunsResponse>
for ::buffa::view::OwnedView<
    crate::generated::kiln::v1::__buffa::view::ListRunsResponseView<'static>,
> {
    fn encode(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::buffa::bytes::Bytes, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body(self.reborrow(), codec)
    }
    /// An `OwnedView` still holds the buffer it was decoded from, so
    /// its large fields can be handed to the response body by
    /// reference count instead of copied. The bare view impl above
    /// cannot do this: it has borrows but no buffer to name.
    fn encode_segments(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::connectrpc::EncodedBody, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body_segments(
            self.reborrow(),
            self.bytes(),
            codec,
        )
    }
}
impl ::connectrpc::Encodable<crate::generated::kiln::v1::CancelRunResponse>
for crate::generated::kiln::v1::__buffa::view::CancelRunResponseView<'_> {
    fn encode(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::buffa::bytes::Bytes, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body(self, codec)
    }
}
impl ::connectrpc::Encodable<crate::generated::kiln::v1::CancelRunResponse>
for ::buffa::view::OwnedView<
    crate::generated::kiln::v1::__buffa::view::CancelRunResponseView<'static>,
> {
    fn encode(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::buffa::bytes::Bytes, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body(self.reborrow(), codec)
    }
    /// An `OwnedView` still holds the buffer it was decoded from, so
    /// its large fields can be handed to the response body by
    /// reference count instead of copied. The bare view impl above
    /// cannot do this: it has borrows but no buffer to name.
    fn encode_segments(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::connectrpc::EncodedBody, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body_segments(
            self.reborrow(),
            self.bytes(),
            codec,
        )
    }
}
impl ::connectrpc::Encodable<crate::generated::kiln::v1::GetLogsResponse>
for crate::generated::kiln::v1::__buffa::view::GetLogsResponseView<'_> {
    fn encode(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::buffa::bytes::Bytes, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body(self, codec)
    }
}
impl ::connectrpc::Encodable<crate::generated::kiln::v1::GetLogsResponse>
for ::buffa::view::OwnedView<
    crate::generated::kiln::v1::__buffa::view::GetLogsResponseView<'static>,
> {
    fn encode(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::buffa::bytes::Bytes, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body(self.reborrow(), codec)
    }
    /// An `OwnedView` still holds the buffer it was decoded from, so
    /// its large fields can be handed to the response body by
    /// reference count instead of copied. The bare view impl above
    /// cannot do this: it has borrows but no buffer to name.
    fn encode_segments(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::connectrpc::EncodedBody, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body_segments(
            self.reborrow(),
            self.bytes(),
            codec,
        )
    }
}
/// Full service name for this service.
pub const RUN_SERVICE_SERVICE_NAME: &str = "kiln.v1.RunService";
/// Static [`Spec`](::connectrpc::Spec) for the `TriggerRun` RPC, as seen by the server; the generated client passes it with [`origin`](::connectrpc::Spec::origin) `Client` (compare across sides with [`Spec::same_method`](::connectrpc::Spec::same_method)).
pub const RUN_SERVICE_TRIGGER_RUN_SPEC: ::connectrpc::Spec = ::connectrpc::Spec::server(
        "/kiln.v1.RunService/TriggerRun",
        ::connectrpc::StreamType::Unary,
    )
    .with_idempotency_level(::connectrpc::IdempotencyLevel::Unknown);
/// Static [`Spec`](::connectrpc::Spec) for the `GetRun` RPC, as seen by the server; the generated client passes it with [`origin`](::connectrpc::Spec::origin) `Client` (compare across sides with [`Spec::same_method`](::connectrpc::Spec::same_method)).
pub const RUN_SERVICE_GET_RUN_SPEC: ::connectrpc::Spec = ::connectrpc::Spec::server(
        "/kiln.v1.RunService/GetRun",
        ::connectrpc::StreamType::Unary,
    )
    .with_idempotency_level(::connectrpc::IdempotencyLevel::Unknown);
/// Static [`Spec`](::connectrpc::Spec) for the `ListRuns` RPC, as seen by the server; the generated client passes it with [`origin`](::connectrpc::Spec::origin) `Client` (compare across sides with [`Spec::same_method`](::connectrpc::Spec::same_method)).
pub const RUN_SERVICE_LIST_RUNS_SPEC: ::connectrpc::Spec = ::connectrpc::Spec::server(
        "/kiln.v1.RunService/ListRuns",
        ::connectrpc::StreamType::Unary,
    )
    .with_idempotency_level(::connectrpc::IdempotencyLevel::Unknown);
/// Static [`Spec`](::connectrpc::Spec) for the `CancelRun` RPC, as seen by the server; the generated client passes it with [`origin`](::connectrpc::Spec::origin) `Client` (compare across sides with [`Spec::same_method`](::connectrpc::Spec::same_method)).
pub const RUN_SERVICE_CANCEL_RUN_SPEC: ::connectrpc::Spec = ::connectrpc::Spec::server(
        "/kiln.v1.RunService/CancelRun",
        ::connectrpc::StreamType::Unary,
    )
    .with_idempotency_level(::connectrpc::IdempotencyLevel::Unknown);
/// Static [`Spec`](::connectrpc::Spec) for the `GetLogs` RPC, as seen by the server; the generated client passes it with [`origin`](::connectrpc::Spec::origin) `Client` (compare across sides with [`Spec::same_method`](::connectrpc::Spec::same_method)).
pub const RUN_SERVICE_GET_LOGS_SPEC: ::connectrpc::Spec = ::connectrpc::Spec::server(
        "/kiln.v1.RunService/GetLogs",
        ::connectrpc::StreamType::Unary,
    )
    .with_idempotency_level(::connectrpc::IdempotencyLevel::Unknown);
/// RunService is the public API for runs: what the `kiln` CLI (and later the
/// web UI) calls. For now every call needs the admin token.
///
/// Shapes follow Google's API guidelines: custom methods named verb + noun
/// (AIP-136), and list calls paginated from the start (AIP-158).
///
/// # Implementing handlers
///
/// Implement methods with plain `async fn`; the returned future satisfies
/// the `Send` bound automatically.
///
/// **Unary and server-streaming requests** arrive as
/// [`ServiceRequest<'_, Req>`](::connectrpc::ServiceRequest): a zero-copy
/// view of the request plus its body, valid for the duration of the call.
/// Fields are read directly (`request.name` is a `&str` into the decoded
/// buffer) and the borrow may be held across `.await` points. Anything
/// that must outlive the call — `tokio::spawn`, channels, server state,
/// or data captured by a returned response stream — takes owned data:
/// call `request.to_owned_message()` (or copy the specific fields)
/// first.
///
/// **Client-streaming and bidi requests** arrive as
/// [`InboundStream<Req>`](::connectrpc::InboundStream) — a
/// `ServiceStream` of [`StreamMessage`](::connectrpc::StreamMessage)s.
/// Each item owns its decoded buffer and is `Send + 'static`, so items
/// can be buffered or moved into spawned tasks; read fields zero-copy
/// through the generated accessor methods (`item.name()`) or `.view()`,
/// convert with `.to_owned_message()`, or yield an item back unchanged —
/// `StreamMessage<M>` implements `Encodable<M>`.
///
/// Request types resolved through `extern_path` (e.g. well-known types
/// from another crate) use the same wrappers; the crate that owns the
/// type must be generated with buffa ≥ 0.9.0 and views enabled so the
/// backing `HasMessageView` impl exists.
///
/// The `impl Encodable<Out>` return bound accepts the owned `Out`, the
/// generated `OutView<'_>` / `OwnedOutView`,
/// [`MaybeBorrowed`](::connectrpc::MaybeBorrowed), or
/// [`PreEncoded`](::connectrpc::PreEncoded) for handlers that encode a
/// non-`'static` view internally and pass the bytes across the handler
/// boundary. View bodies are not emitted for output types mapped via
/// `extern_path` (the impl would be an orphan); return owned for
/// WKT/extern outputs.
///
/// Server-streaming and bidi-streaming methods return
/// `ServiceStream<impl Encodable<Out> + Send + use<Self>>`. The
/// `use<Self>` precise-capturing clause excludes `&self`'s lifetime and
/// the request's lifetime (unary methods use `use<'a, Self>` and may
/// borrow from `&self`), so stream items must be `'static` and cannot
/// borrow from the request. To stream view-encoded data, encode each
/// item inside the stream body and yield
/// [`PreEncoded`](::connectrpc::PreEncoded) — see its `# Streaming
/// example` doc.
#[allow(clippy::type_complexity)]
pub trait RunService: Send + Sync + 'static {
    /// TriggerRun starts a manual run of a repository at a commit. The server
    /// fetches .kiln/pipeline.yaml at that commit, compiles it, and stores the
    /// run with its jobs; jobs with nothing to wait for are queued at once.
    /// The project is created on the first trigger for a repository URL.
    ///
    /// `'a` lets the response body borrow from `&self` (e.g. server-resident state).
    ///
    /// `request` is borrowed from the request body and is valid for the
    /// duration of the call; message fields are read directly on it
    /// (zero-copy). The response cannot borrow from `request` — use
    /// `.to_owned_message()` (or copy the specific fields) for anything
    /// returned, stored, or moved into `tokio::spawn`.
    fn trigger_run<'a>(
        &'a self,
        ctx: ::connectrpc::RequestContext,
        request: ::connectrpc::ServiceRequest<
            '_,
            crate::generated::kiln::v1::TriggerRunRequest,
        >,
    ) -> impl ::std::future::Future<
        Output = ::connectrpc::ServiceResult<
            impl ::connectrpc::Encodable<
                crate::generated::kiln::v1::TriggerRunResponse,
            > + Send + use<'a, Self>,
        >,
    > + Send;
    /// GetRun returns a run and its jobs.
    ///
    /// `'a` lets the response body borrow from `&self` (e.g. server-resident state).
    ///
    /// `request` is borrowed from the request body and is valid for the
    /// duration of the call; message fields are read directly on it
    /// (zero-copy). The response cannot borrow from `request` — use
    /// `.to_owned_message()` (or copy the specific fields) for anything
    /// returned, stored, or moved into `tokio::spawn`.
    fn get_run<'a>(
        &'a self,
        ctx: ::connectrpc::RequestContext,
        request: ::connectrpc::ServiceRequest<
            '_,
            crate::generated::kiln::v1::GetRunRequest,
        >,
    ) -> impl ::std::future::Future<
        Output = ::connectrpc::ServiceResult<
            impl ::connectrpc::Encodable<
                crate::generated::kiln::v1::GetRunResponse,
            > + Send + use<'a, Self>,
        >,
    > + Send;
    /// ListRuns returns runs, newest first, without their jobs.
    ///
    /// `'a` lets the response body borrow from `&self` (e.g. server-resident state).
    ///
    /// `request` is borrowed from the request body and is valid for the
    /// duration of the call; message fields are read directly on it
    /// (zero-copy). The response cannot borrow from `request` — use
    /// `.to_owned_message()` (or copy the specific fields) for anything
    /// returned, stored, or moved into `tokio::spawn`.
    fn list_runs<'a>(
        &'a self,
        ctx: ::connectrpc::RequestContext,
        request: ::connectrpc::ServiceRequest<
            '_,
            crate::generated::kiln::v1::ListRunsRequest,
        >,
    ) -> impl ::std::future::Future<
        Output = ::connectrpc::ServiceResult<
            impl ::connectrpc::Encodable<
                crate::generated::kiln::v1::ListRunsResponse,
            > + Send + use<'a, Self>,
        >,
    > + Send;
    /// CancelRun cancels a run: jobs that haven't started never will, and
    /// running jobs are stopped. Cancelling a finished run changes nothing.
    ///
    /// `'a` lets the response body borrow from `&self` (e.g. server-resident state).
    ///
    /// `request` is borrowed from the request body and is valid for the
    /// duration of the call; message fields are read directly on it
    /// (zero-copy). The response cannot borrow from `request` — use
    /// `.to_owned_message()` (or copy the specific fields) for anything
    /// returned, stored, or moved into `tokio::spawn`.
    fn cancel_run<'a>(
        &'a self,
        ctx: ::connectrpc::RequestContext,
        request: ::connectrpc::ServiceRequest<
            '_,
            crate::generated::kiln::v1::CancelRunRequest,
        >,
    ) -> impl ::std::future::Future<
        Output = ::connectrpc::ServiceResult<
            impl ::connectrpc::Encodable<
                crate::generated::kiln::v1::CancelRunResponse,
            > + Send + use<'a, Self>,
        >,
    > + Send;
    /// GetLogs returns a job's log from a byte offset. Poll it with the
    /// returned offset to follow a running job.
    ///
    /// `'a` lets the response body borrow from `&self` (e.g. server-resident state).
    ///
    /// `request` is borrowed from the request body and is valid for the
    /// duration of the call; message fields are read directly on it
    /// (zero-copy). The response cannot borrow from `request` — use
    /// `.to_owned_message()` (or copy the specific fields) for anything
    /// returned, stored, or moved into `tokio::spawn`.
    fn get_logs<'a>(
        &'a self,
        ctx: ::connectrpc::RequestContext,
        request: ::connectrpc::ServiceRequest<
            '_,
            crate::generated::kiln::v1::GetLogsRequest,
        >,
    ) -> impl ::std::future::Future<
        Output = ::connectrpc::ServiceResult<
            impl ::connectrpc::Encodable<
                crate::generated::kiln::v1::GetLogsResponse,
            > + Send + use<'a, Self>,
        >,
    > + Send;
}
/// Extension trait for registering a service implementation with a Router.
///
/// This trait is automatically implemented for all types that implement the service trait.
/// Prefer [`Router::add_service`](::connectrpc::Router::add_service) for
/// top-down registration; `register` remains available for compatibility
/// and cases where the service-first call shape is more convenient.
///
/// # Example
///
/// ```rust,ignore
/// use std::sync::Arc;
///
/// let service = Arc::new(MyServiceImpl);
/// let router = service.register(Router::new());
/// ```
pub trait RunServiceExt: RunService {
    /// Register this service implementation with a Router.
    ///
    /// Takes ownership of the `Arc<Self>` and returns a new Router with
    /// this service's methods registered.
    fn register(
        self: ::std::sync::Arc<Self>,
        router: ::connectrpc::Router,
    ) -> ::connectrpc::Router;
}
impl<S: RunService> RunServiceExt for S {
    fn register(
        self: ::std::sync::Arc<Self>,
        router: ::connectrpc::Router,
    ) -> ::connectrpc::Router {
        router
            .route_view(
                RUN_SERVICE_SERVICE_NAME,
                "TriggerRun",
                {
                    let svc = ::std::sync::Arc::clone(&self);
                    ::connectrpc::view_handler_fn(move |
                        ctx,
                        req: ::buffa::view::OwnedView<
                            crate::generated::kiln::v1::__buffa::view::TriggerRunRequestView<
                                'static,
                            >,
                        >,
                        format|
                    {
                        let svc = ::std::sync::Arc::clone(&svc);
                        async move {
                            let sreq = ::connectrpc::ServiceRequest::<
                                crate::generated::kiln::v1::TriggerRunRequest,
                            >::from_parts(req.reborrow(), req.bytes());
                            svc.trigger_run(ctx, sreq)
                                .await?
                                .encode::<
                                    crate::generated::kiln::v1::TriggerRunResponse,
                                >(format)
                        }
                    })
                },
            )
            .with_spec(RUN_SERVICE_TRIGGER_RUN_SPEC)
            .route_view(
                RUN_SERVICE_SERVICE_NAME,
                "GetRun",
                {
                    let svc = ::std::sync::Arc::clone(&self);
                    ::connectrpc::view_handler_fn(move |
                        ctx,
                        req: ::buffa::view::OwnedView<
                            crate::generated::kiln::v1::__buffa::view::GetRunRequestView<
                                'static,
                            >,
                        >,
                        format|
                    {
                        let svc = ::std::sync::Arc::clone(&svc);
                        async move {
                            let sreq = ::connectrpc::ServiceRequest::<
                                crate::generated::kiln::v1::GetRunRequest,
                            >::from_parts(req.reborrow(), req.bytes());
                            svc.get_run(ctx, sreq)
                                .await?
                                .encode::<
                                    crate::generated::kiln::v1::GetRunResponse,
                                >(format)
                        }
                    })
                },
            )
            .with_spec(RUN_SERVICE_GET_RUN_SPEC)
            .route_view(
                RUN_SERVICE_SERVICE_NAME,
                "ListRuns",
                {
                    let svc = ::std::sync::Arc::clone(&self);
                    ::connectrpc::view_handler_fn(move |
                        ctx,
                        req: ::buffa::view::OwnedView<
                            crate::generated::kiln::v1::__buffa::view::ListRunsRequestView<
                                'static,
                            >,
                        >,
                        format|
                    {
                        let svc = ::std::sync::Arc::clone(&svc);
                        async move {
                            let sreq = ::connectrpc::ServiceRequest::<
                                crate::generated::kiln::v1::ListRunsRequest,
                            >::from_parts(req.reborrow(), req.bytes());
                            svc.list_runs(ctx, sreq)
                                .await?
                                .encode::<
                                    crate::generated::kiln::v1::ListRunsResponse,
                                >(format)
                        }
                    })
                },
            )
            .with_spec(RUN_SERVICE_LIST_RUNS_SPEC)
            .route_view(
                RUN_SERVICE_SERVICE_NAME,
                "CancelRun",
                {
                    let svc = ::std::sync::Arc::clone(&self);
                    ::connectrpc::view_handler_fn(move |
                        ctx,
                        req: ::buffa::view::OwnedView<
                            crate::generated::kiln::v1::__buffa::view::CancelRunRequestView<
                                'static,
                            >,
                        >,
                        format|
                    {
                        let svc = ::std::sync::Arc::clone(&svc);
                        async move {
                            let sreq = ::connectrpc::ServiceRequest::<
                                crate::generated::kiln::v1::CancelRunRequest,
                            >::from_parts(req.reborrow(), req.bytes());
                            svc.cancel_run(ctx, sreq)
                                .await?
                                .encode::<
                                    crate::generated::kiln::v1::CancelRunResponse,
                                >(format)
                        }
                    })
                },
            )
            .with_spec(RUN_SERVICE_CANCEL_RUN_SPEC)
            .route_view(
                RUN_SERVICE_SERVICE_NAME,
                "GetLogs",
                {
                    let svc = ::std::sync::Arc::clone(&self);
                    ::connectrpc::view_handler_fn(move |
                        ctx,
                        req: ::buffa::view::OwnedView<
                            crate::generated::kiln::v1::__buffa::view::GetLogsRequestView<
                                'static,
                            >,
                        >,
                        format|
                    {
                        let svc = ::std::sync::Arc::clone(&svc);
                        async move {
                            let sreq = ::connectrpc::ServiceRequest::<
                                crate::generated::kiln::v1::GetLogsRequest,
                            >::from_parts(req.reborrow(), req.bytes());
                            svc.get_logs(ctx, sreq)
                                .await?
                                .encode::<
                                    crate::generated::kiln::v1::GetLogsResponse,
                                >(format)
                        }
                    })
                },
            )
            .with_spec(RUN_SERVICE_GET_LOGS_SPEC)
    }
}
/// Type-inference marker used by [`Router::add_service`](::connectrpc::Router::add_service).
#[doc(hidden)]
pub struct RunServiceRegisterMarker;
impl<S: RunService> ::connectrpc::ServiceRegister<RunServiceRegisterMarker>
for ::std::sync::Arc<S> {
    fn register_service(self, router: ::connectrpc::Router) -> ::connectrpc::Router {
        <S as RunServiceExt>::register(self, router)
    }
}
/// Monomorphic dispatcher for `RunService`.
///
/// Unlike `.register(Router)` which type-erases each method into an `Arc<dyn ErasedHandler>` stored in a `HashMap`, this struct dispatches via a compile-time `match` on method name: no vtable, no hash lookup.
///
/// # Example
///
/// ```rust,ignore
/// use connectrpc::ConnectRpcService;
///
/// let server = RunServiceServer::new(MyImpl);
/// let service = ConnectRpcService::new(server);
/// // hand `service` to axum/hyper as a fallback_service
/// ```
pub struct RunServiceServer<T> {
    inner: ::std::sync::Arc<T>,
}
impl<T: RunService> RunServiceServer<T> {
    /// Wrap a service implementation in a monomorphic dispatcher.
    pub fn new(service: T) -> Self {
        Self {
            inner: ::std::sync::Arc::new(service),
        }
    }
    /// Wrap an already-`Arc`'d service implementation.
    pub fn from_arc(inner: ::std::sync::Arc<T>) -> Self {
        Self { inner }
    }
}
impl<T> Clone for RunServiceServer<T> {
    fn clone(&self) -> Self {
        Self {
            inner: ::std::sync::Arc::clone(&self.inner),
        }
    }
}
impl<T: RunService> ::connectrpc::Dispatcher for RunServiceServer<T> {
    #[inline]
    fn lookup(
        &self,
        path: &str,
    ) -> Option<::connectrpc::dispatcher::codegen::MethodDescriptor> {
        let method = path.strip_prefix("kiln.v1.RunService/")?;
        match method {
            "TriggerRun" => {
                Some(
                    ::connectrpc::dispatcher::codegen::MethodDescriptor::unary(false)
                        .with_spec(RUN_SERVICE_TRIGGER_RUN_SPEC),
                )
            }
            "GetRun" => {
                Some(
                    ::connectrpc::dispatcher::codegen::MethodDescriptor::unary(false)
                        .with_spec(RUN_SERVICE_GET_RUN_SPEC),
                )
            }
            "ListRuns" => {
                Some(
                    ::connectrpc::dispatcher::codegen::MethodDescriptor::unary(false)
                        .with_spec(RUN_SERVICE_LIST_RUNS_SPEC),
                )
            }
            "CancelRun" => {
                Some(
                    ::connectrpc::dispatcher::codegen::MethodDescriptor::unary(false)
                        .with_spec(RUN_SERVICE_CANCEL_RUN_SPEC),
                )
            }
            "GetLogs" => {
                Some(
                    ::connectrpc::dispatcher::codegen::MethodDescriptor::unary(false)
                        .with_spec(RUN_SERVICE_GET_LOGS_SPEC),
                )
            }
            _ => None,
        }
    }
    fn call_unary(
        &self,
        path: &str,
        ctx: ::connectrpc::RequestContext,
        request: ::connectrpc::Payload,
        format: ::connectrpc::CodecFormat,
    ) -> ::connectrpc::dispatcher::codegen::UnaryResult {
        let Some(method) = path.strip_prefix("kiln.v1.RunService/") else {
            return ::connectrpc::dispatcher::codegen::unimplemented_unary(path);
        };
        let _ = (&ctx, &request, &format);
        match method {
            "TriggerRun" => {
                let svc = ::std::sync::Arc::clone(&self.inner);
                Box::pin(async move {
                    let body = ::connectrpc::dispatcher::codegen::request_proto_bytes::<
                        crate::generated::kiln::v1::TriggerRunRequest,
                    >(request.encoded()?, format)?;
                    let req: crate::generated::kiln::v1::__buffa::view::TriggerRunRequestView<
                        '_,
                    > = ::connectrpc::dispatcher::codegen::decode_borrowed_request_view(
                        &body,
                        ctx.decode_options(),
                    )?;
                    let req = ::connectrpc::ServiceRequest::<
                        crate::generated::kiln::v1::TriggerRunRequest,
                    >::from_parts(&req, &body);
                    svc.trigger_run(ctx, req)
                        .await?
                        .encode::<crate::generated::kiln::v1::TriggerRunResponse>(format)
                })
            }
            "GetRun" => {
                let svc = ::std::sync::Arc::clone(&self.inner);
                Box::pin(async move {
                    let body = ::connectrpc::dispatcher::codegen::request_proto_bytes::<
                        crate::generated::kiln::v1::GetRunRequest,
                    >(request.encoded()?, format)?;
                    let req: crate::generated::kiln::v1::__buffa::view::GetRunRequestView<
                        '_,
                    > = ::connectrpc::dispatcher::codegen::decode_borrowed_request_view(
                        &body,
                        ctx.decode_options(),
                    )?;
                    let req = ::connectrpc::ServiceRequest::<
                        crate::generated::kiln::v1::GetRunRequest,
                    >::from_parts(&req, &body);
                    svc.get_run(ctx, req)
                        .await?
                        .encode::<crate::generated::kiln::v1::GetRunResponse>(format)
                })
            }
            "ListRuns" => {
                let svc = ::std::sync::Arc::clone(&self.inner);
                Box::pin(async move {
                    let body = ::connectrpc::dispatcher::codegen::request_proto_bytes::<
                        crate::generated::kiln::v1::ListRunsRequest,
                    >(request.encoded()?, format)?;
                    let req: crate::generated::kiln::v1::__buffa::view::ListRunsRequestView<
                        '_,
                    > = ::connectrpc::dispatcher::codegen::decode_borrowed_request_view(
                        &body,
                        ctx.decode_options(),
                    )?;
                    let req = ::connectrpc::ServiceRequest::<
                        crate::generated::kiln::v1::ListRunsRequest,
                    >::from_parts(&req, &body);
                    svc.list_runs(ctx, req)
                        .await?
                        .encode::<crate::generated::kiln::v1::ListRunsResponse>(format)
                })
            }
            "CancelRun" => {
                let svc = ::std::sync::Arc::clone(&self.inner);
                Box::pin(async move {
                    let body = ::connectrpc::dispatcher::codegen::request_proto_bytes::<
                        crate::generated::kiln::v1::CancelRunRequest,
                    >(request.encoded()?, format)?;
                    let req: crate::generated::kiln::v1::__buffa::view::CancelRunRequestView<
                        '_,
                    > = ::connectrpc::dispatcher::codegen::decode_borrowed_request_view(
                        &body,
                        ctx.decode_options(),
                    )?;
                    let req = ::connectrpc::ServiceRequest::<
                        crate::generated::kiln::v1::CancelRunRequest,
                    >::from_parts(&req, &body);
                    svc.cancel_run(ctx, req)
                        .await?
                        .encode::<crate::generated::kiln::v1::CancelRunResponse>(format)
                })
            }
            "GetLogs" => {
                let svc = ::std::sync::Arc::clone(&self.inner);
                Box::pin(async move {
                    let body = ::connectrpc::dispatcher::codegen::request_proto_bytes::<
                        crate::generated::kiln::v1::GetLogsRequest,
                    >(request.encoded()?, format)?;
                    let req: crate::generated::kiln::v1::__buffa::view::GetLogsRequestView<
                        '_,
                    > = ::connectrpc::dispatcher::codegen::decode_borrowed_request_view(
                        &body,
                        ctx.decode_options(),
                    )?;
                    let req = ::connectrpc::ServiceRequest::<
                        crate::generated::kiln::v1::GetLogsRequest,
                    >::from_parts(&req, &body);
                    svc.get_logs(ctx, req)
                        .await?
                        .encode::<crate::generated::kiln::v1::GetLogsResponse>(format)
                })
            }
            _ => ::connectrpc::dispatcher::codegen::unimplemented_unary(path),
        }
    }
    fn call_server_streaming(
        &self,
        path: &str,
        ctx: ::connectrpc::RequestContext,
        request: ::buffa::bytes::Bytes,
        format: ::connectrpc::CodecFormat,
    ) -> ::connectrpc::dispatcher::codegen::StreamingResult {
        let Some(method) = path.strip_prefix("kiln.v1.RunService/") else {
            return ::connectrpc::dispatcher::codegen::unimplemented_streaming(path);
        };
        let _ = (&ctx, &request, &format);
        match method {
            _ => ::connectrpc::dispatcher::codegen::unimplemented_streaming(path),
        }
    }
    fn call_client_streaming(
        &self,
        path: &str,
        ctx: ::connectrpc::RequestContext,
        requests: ::connectrpc::dispatcher::codegen::RequestStream,
        format: ::connectrpc::CodecFormat,
    ) -> ::connectrpc::dispatcher::codegen::UnaryResult {
        let Some(method) = path.strip_prefix("kiln.v1.RunService/") else {
            return ::connectrpc::dispatcher::codegen::unimplemented_unary(path);
        };
        let _ = (&ctx, &requests, &format);
        match method {
            _ => ::connectrpc::dispatcher::codegen::unimplemented_unary(path),
        }
    }
    fn call_bidi_streaming(
        &self,
        path: &str,
        ctx: ::connectrpc::RequestContext,
        requests: ::connectrpc::dispatcher::codegen::RequestStream,
        format: ::connectrpc::CodecFormat,
    ) -> ::connectrpc::dispatcher::codegen::StreamingResult {
        let Some(method) = path.strip_prefix("kiln.v1.RunService/") else {
            return ::connectrpc::dispatcher::codegen::unimplemented_streaming(path);
        };
        let _ = (&ctx, &requests, &format);
        match method {
            _ => ::connectrpc::dispatcher::codegen::unimplemented_streaming(path),
        }
    }
}
/// Client for this service.
///
/// Generic over `T: ClientTransport`. For **gRPC** (HTTP/2), use
/// `Http2Connection` — it has honest `poll_ready` and composes with
/// `tower::balance` for multi-connection load balancing. For **Connect
/// over HTTP/1.1** (or unknown protocol), use `HttpClient`.
///
/// # Example (gRPC / HTTP/2)
///
/// ```rust,ignore
/// use connectrpc::client::{Http2Connection, ClientConfig};
/// use connectrpc::Protocol;
///
/// let uri: http::Uri = "http://localhost:8080".parse()?;
/// let conn = Http2Connection::connect_plaintext(uri.clone()).await?.shared(1024);
/// let config = ClientConfig::new(uri).with_protocol(Protocol::Grpc);
///
/// let client = RunServiceClient::new(conn, config);
/// let response = client.trigger_run(request).await?;
/// ```
///
/// # Example (Connect / HTTP/1.1 or ALPN)
///
/// ```rust,ignore
/// use connectrpc::client::{HttpClient, ClientConfig};
///
/// let http = HttpClient::plaintext();  // cleartext http:// only
/// let config = ClientConfig::new("http://localhost:8080".parse()?);
///
/// let client = RunServiceClient::new(http, config);
/// let response = client.trigger_run(request).await?;
/// ```
///
/// # Working with the response
///
/// Unary calls return [`UnaryResponse<OwnedView<FooView>>`](::connectrpc::client::UnaryResponse).
/// [`view()`](::connectrpc::client::UnaryResponse::view) borrows the response
/// message, so field access is zero-copy:
///
/// ```rust,ignore
/// let resp = client.trigger_run(request).await?;
/// let name: &str = resp.view().name;  // borrow into the response buffer
/// ```
///
/// If you need the owned struct (e.g. to store or pass by value), use
/// [`into_owned()`](::connectrpc::client::UnaryResponse::into_owned):
///
/// ```rust,ignore
/// let owned = client.trigger_run(request).await?.into_owned();
/// ```
///
/// [`into_view()`](::connectrpc::client::UnaryResponse::into_view) keeps the
/// zero-copy decoded body (an `OwnedView`) without copying; field access on it
/// goes through `.reborrow()`. Streaming responses yield one
/// [`StreamMessage`](::connectrpc::StreamMessage) per received message from
/// `.message().await` — read fields zero-copy through the generated accessor
/// methods (`msg.name()`) or `.view()`, or convert with `.to_owned_message()`.
#[cfg(feature = "client")]
#[derive(Clone)]
pub struct RunServiceClient<T> {
    transport: T,
    config: ::connectrpc::client::ClientConfig,
}
#[cfg(feature = "client")]
impl<T> RunServiceClient<T>
where
    T: ::connectrpc::client::ClientTransport,
    <T::ResponseBody as ::connectrpc::http_body::Body>::Error: ::std::fmt::Display,
{
    /// Create a new client with the given transport and configuration.
    pub fn new(transport: T, config: ::connectrpc::client::ClientConfig) -> Self {
        Self { transport, config }
    }
    /// Get the client configuration.
    pub fn config(&self) -> &::connectrpc::client::ClientConfig {
        &self.config
    }
    /// Get a mutable reference to the client configuration.
    pub fn config_mut(&mut self) -> &mut ::connectrpc::client::ClientConfig {
        &mut self.config
    }
    /// Call the TriggerRun RPC. Sends a request to /kiln.v1.RunService/TriggerRun.
    pub async fn trigger_run(
        &self,
        request: crate::generated::kiln::v1::TriggerRunRequest,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::generated::kiln::v1::__buffa::view::TriggerRunResponseView<
                    'static,
                >,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        self.trigger_run_with_options(
                request,
                ::connectrpc::client::CallOptions::default(),
            )
            .await
    }
    /// Call the TriggerRun RPC with explicit per-call options. Options override [`ClientConfig`](::connectrpc::client::ClientConfig) defaults.
    pub async fn trigger_run_with_options(
        &self,
        request: crate::generated::kiln::v1::TriggerRunRequest,
        options: ::connectrpc::client::CallOptions,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::generated::kiln::v1::__buffa::view::TriggerRunResponseView<
                    'static,
                >,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        ::connectrpc::client::call_unary(
                &self.transport,
                &self.config,
                RUN_SERVICE_TRIGGER_RUN_SPEC
                    .with_origin(::connectrpc::SpecOrigin::Client),
                request,
                options,
            )
            .await
    }
    /// Call the GetRun RPC. Sends a request to /kiln.v1.RunService/GetRun.
    pub async fn get_run(
        &self,
        request: crate::generated::kiln::v1::GetRunRequest,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::generated::kiln::v1::__buffa::view::GetRunResponseView<'static>,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        self.get_run_with_options(request, ::connectrpc::client::CallOptions::default())
            .await
    }
    /// Call the GetRun RPC with explicit per-call options. Options override [`ClientConfig`](::connectrpc::client::ClientConfig) defaults.
    pub async fn get_run_with_options(
        &self,
        request: crate::generated::kiln::v1::GetRunRequest,
        options: ::connectrpc::client::CallOptions,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::generated::kiln::v1::__buffa::view::GetRunResponseView<'static>,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        ::connectrpc::client::call_unary(
                &self.transport,
                &self.config,
                RUN_SERVICE_GET_RUN_SPEC.with_origin(::connectrpc::SpecOrigin::Client),
                request,
                options,
            )
            .await
    }
    /// Call the ListRuns RPC. Sends a request to /kiln.v1.RunService/ListRuns.
    pub async fn list_runs(
        &self,
        request: crate::generated::kiln::v1::ListRunsRequest,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::generated::kiln::v1::__buffa::view::ListRunsResponseView<'static>,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        self.list_runs_with_options(
                request,
                ::connectrpc::client::CallOptions::default(),
            )
            .await
    }
    /// Call the ListRuns RPC with explicit per-call options. Options override [`ClientConfig`](::connectrpc::client::ClientConfig) defaults.
    pub async fn list_runs_with_options(
        &self,
        request: crate::generated::kiln::v1::ListRunsRequest,
        options: ::connectrpc::client::CallOptions,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::generated::kiln::v1::__buffa::view::ListRunsResponseView<'static>,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        ::connectrpc::client::call_unary(
                &self.transport,
                &self.config,
                RUN_SERVICE_LIST_RUNS_SPEC.with_origin(::connectrpc::SpecOrigin::Client),
                request,
                options,
            )
            .await
    }
    /// Call the CancelRun RPC. Sends a request to /kiln.v1.RunService/CancelRun.
    pub async fn cancel_run(
        &self,
        request: crate::generated::kiln::v1::CancelRunRequest,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::generated::kiln::v1::__buffa::view::CancelRunResponseView<'static>,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        self.cancel_run_with_options(
                request,
                ::connectrpc::client::CallOptions::default(),
            )
            .await
    }
    /// Call the CancelRun RPC with explicit per-call options. Options override [`ClientConfig`](::connectrpc::client::ClientConfig) defaults.
    pub async fn cancel_run_with_options(
        &self,
        request: crate::generated::kiln::v1::CancelRunRequest,
        options: ::connectrpc::client::CallOptions,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::generated::kiln::v1::__buffa::view::CancelRunResponseView<'static>,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        ::connectrpc::client::call_unary(
                &self.transport,
                &self.config,
                RUN_SERVICE_CANCEL_RUN_SPEC
                    .with_origin(::connectrpc::SpecOrigin::Client),
                request,
                options,
            )
            .await
    }
    /// Call the GetLogs RPC. Sends a request to /kiln.v1.RunService/GetLogs.
    pub async fn get_logs(
        &self,
        request: crate::generated::kiln::v1::GetLogsRequest,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::generated::kiln::v1::__buffa::view::GetLogsResponseView<'static>,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        self.get_logs_with_options(request, ::connectrpc::client::CallOptions::default())
            .await
    }
    /// Call the GetLogs RPC with explicit per-call options. Options override [`ClientConfig`](::connectrpc::client::ClientConfig) defaults.
    pub async fn get_logs_with_options(
        &self,
        request: crate::generated::kiln::v1::GetLogsRequest,
        options: ::connectrpc::client::CallOptions,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::generated::kiln::v1::__buffa::view::GetLogsResponseView<'static>,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        ::connectrpc::client::call_unary(
                &self.transport,
                &self.config,
                RUN_SERVICE_GET_LOGS_SPEC.with_origin(::connectrpc::SpecOrigin::Client),
                request,
                options,
            )
            .await
    }
}
