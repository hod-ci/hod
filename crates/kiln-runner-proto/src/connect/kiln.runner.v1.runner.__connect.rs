///Shorthand for `OwnedView<RegisterRunnerRequestView<'static>>`.
pub type OwnedRegisterRunnerRequestView = ::buffa::view::OwnedView<
    crate::generated::kiln::runner::v1::__buffa::view::RegisterRunnerRequestView<'static>,
>;
///Shorthand for `OwnedView<RegisterRunnerResponseView<'static>>`.
pub type OwnedRegisterRunnerResponseView = ::buffa::view::OwnedView<
    crate::generated::kiln::runner::v1::__buffa::view::RegisterRunnerResponseView<
        'static,
    >,
>;
///Shorthand for `OwnedView<GetAccessTokenRequestView<'static>>`.
pub type OwnedGetAccessTokenRequestView = ::buffa::view::OwnedView<
    crate::generated::kiln::runner::v1::__buffa::view::GetAccessTokenRequestView<'static>,
>;
///Shorthand for `OwnedView<GetAccessTokenResponseView<'static>>`.
pub type OwnedGetAccessTokenResponseView = ::buffa::view::OwnedView<
    crate::generated::kiln::runner::v1::__buffa::view::GetAccessTokenResponseView<
        'static,
    >,
>;
///Shorthand for `OwnedView<SyncRequestView<'static>>`.
pub type OwnedSyncRequestView = ::buffa::view::OwnedView<
    crate::generated::kiln::runner::v1::__buffa::view::SyncRequestView<'static>,
>;
///Shorthand for `OwnedView<SyncResponseView<'static>>`.
pub type OwnedSyncResponseView = ::buffa::view::OwnedView<
    crate::generated::kiln::runner::v1::__buffa::view::SyncResponseView<'static>,
>;
///Shorthand for `OwnedView<PushJobEventsRequestView<'static>>`.
pub type OwnedPushJobEventsRequestView = ::buffa::view::OwnedView<
    crate::generated::kiln::runner::v1::__buffa::view::PushJobEventsRequestView<'static>,
>;
///Shorthand for `OwnedView<PushJobEventsResponseView<'static>>`.
pub type OwnedPushJobEventsResponseView = ::buffa::view::OwnedView<
    crate::generated::kiln::runner::v1::__buffa::view::PushJobEventsResponseView<'static>,
>;
///Shorthand for `OwnedView<CompleteJobRequestView<'static>>`.
pub type OwnedCompleteJobRequestView = ::buffa::view::OwnedView<
    crate::generated::kiln::runner::v1::__buffa::view::CompleteJobRequestView<'static>,
>;
///Shorthand for `OwnedView<CompleteJobResponseView<'static>>`.
pub type OwnedCompleteJobResponseView = ::buffa::view::OwnedView<
    crate::generated::kiln::runner::v1::__buffa::view::CompleteJobResponseView<'static>,
>;
///Shorthand for `OwnedView<LookupCacheRequestView<'static>>`.
pub type OwnedLookupCacheRequestView = ::buffa::view::OwnedView<
    crate::generated::kiln::runner::v1::__buffa::view::LookupCacheRequestView<'static>,
>;
///Shorthand for `OwnedView<LookupCacheResponseView<'static>>`.
pub type OwnedLookupCacheResponseView = ::buffa::view::OwnedView<
    crate::generated::kiln::runner::v1::__buffa::view::LookupCacheResponseView<'static>,
>;
///Shorthand for `OwnedView<CommitCacheRequestView<'static>>`.
pub type OwnedCommitCacheRequestView = ::buffa::view::OwnedView<
    crate::generated::kiln::runner::v1::__buffa::view::CommitCacheRequestView<'static>,
>;
///Shorthand for `OwnedView<CommitCacheResponseView<'static>>`.
pub type OwnedCommitCacheResponseView = ::buffa::view::OwnedView<
    crate::generated::kiln::runner::v1::__buffa::view::CommitCacheResponseView<'static>,
>;
///Shorthand for `OwnedView<PrepareUploadRequestView<'static>>`.
pub type OwnedPrepareUploadRequestView = ::buffa::view::OwnedView<
    crate::generated::kiln::runner::v1::__buffa::view::PrepareUploadRequestView<'static>,
>;
///Shorthand for `OwnedView<PrepareUploadResponseView<'static>>`.
pub type OwnedPrepareUploadResponseView = ::buffa::view::OwnedView<
    crate::generated::kiln::runner::v1::__buffa::view::PrepareUploadResponseView<'static>,
>;
///Shorthand for `OwnedView<MintIdentityRequestView<'static>>`.
pub type OwnedMintIdentityRequestView = ::buffa::view::OwnedView<
    crate::generated::kiln::runner::v1::__buffa::view::MintIdentityRequestView<'static>,
>;
///Shorthand for `OwnedView<MintIdentityResponseView<'static>>`.
pub type OwnedMintIdentityResponseView = ::buffa::view::OwnedView<
    crate::generated::kiln::runner::v1::__buffa::view::MintIdentityResponseView<'static>,
>;
impl ::connectrpc::Encodable<crate::generated::kiln::runner::v1::RegisterRunnerResponse>
for crate::generated::kiln::runner::v1::__buffa::view::RegisterRunnerResponseView<'_> {
    fn encode(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::buffa::bytes::Bytes, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body(self, codec)
    }
}
impl ::connectrpc::Encodable<crate::generated::kiln::runner::v1::RegisterRunnerResponse>
for ::buffa::view::OwnedView<
    crate::generated::kiln::runner::v1::__buffa::view::RegisterRunnerResponseView<
        'static,
    >,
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
impl ::connectrpc::Encodable<crate::generated::kiln::runner::v1::GetAccessTokenResponse>
for crate::generated::kiln::runner::v1::__buffa::view::GetAccessTokenResponseView<'_> {
    fn encode(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::buffa::bytes::Bytes, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body(self, codec)
    }
}
impl ::connectrpc::Encodable<crate::generated::kiln::runner::v1::GetAccessTokenResponse>
for ::buffa::view::OwnedView<
    crate::generated::kiln::runner::v1::__buffa::view::GetAccessTokenResponseView<
        'static,
    >,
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
impl ::connectrpc::Encodable<crate::generated::kiln::runner::v1::SyncResponse>
for crate::generated::kiln::runner::v1::__buffa::view::SyncResponseView<'_> {
    fn encode(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::buffa::bytes::Bytes, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body(self, codec)
    }
}
impl ::connectrpc::Encodable<crate::generated::kiln::runner::v1::SyncResponse>
for ::buffa::view::OwnedView<
    crate::generated::kiln::runner::v1::__buffa::view::SyncResponseView<'static>,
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
impl ::connectrpc::Encodable<crate::generated::kiln::runner::v1::PushJobEventsResponse>
for crate::generated::kiln::runner::v1::__buffa::view::PushJobEventsResponseView<'_> {
    fn encode(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::buffa::bytes::Bytes, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body(self, codec)
    }
}
impl ::connectrpc::Encodable<crate::generated::kiln::runner::v1::PushJobEventsResponse>
for ::buffa::view::OwnedView<
    crate::generated::kiln::runner::v1::__buffa::view::PushJobEventsResponseView<'static>,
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
impl ::connectrpc::Encodable<crate::generated::kiln::runner::v1::CompleteJobResponse>
for crate::generated::kiln::runner::v1::__buffa::view::CompleteJobResponseView<'_> {
    fn encode(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::buffa::bytes::Bytes, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body(self, codec)
    }
}
impl ::connectrpc::Encodable<crate::generated::kiln::runner::v1::CompleteJobResponse>
for ::buffa::view::OwnedView<
    crate::generated::kiln::runner::v1::__buffa::view::CompleteJobResponseView<'static>,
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
impl ::connectrpc::Encodable<crate::generated::kiln::runner::v1::LookupCacheResponse>
for crate::generated::kiln::runner::v1::__buffa::view::LookupCacheResponseView<'_> {
    fn encode(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::buffa::bytes::Bytes, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body(self, codec)
    }
}
impl ::connectrpc::Encodable<crate::generated::kiln::runner::v1::LookupCacheResponse>
for ::buffa::view::OwnedView<
    crate::generated::kiln::runner::v1::__buffa::view::LookupCacheResponseView<'static>,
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
impl ::connectrpc::Encodable<crate::generated::kiln::runner::v1::CommitCacheResponse>
for crate::generated::kiln::runner::v1::__buffa::view::CommitCacheResponseView<'_> {
    fn encode(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::buffa::bytes::Bytes, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body(self, codec)
    }
}
impl ::connectrpc::Encodable<crate::generated::kiln::runner::v1::CommitCacheResponse>
for ::buffa::view::OwnedView<
    crate::generated::kiln::runner::v1::__buffa::view::CommitCacheResponseView<'static>,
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
impl ::connectrpc::Encodable<crate::generated::kiln::runner::v1::PrepareUploadResponse>
for crate::generated::kiln::runner::v1::__buffa::view::PrepareUploadResponseView<'_> {
    fn encode(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::buffa::bytes::Bytes, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body(self, codec)
    }
}
impl ::connectrpc::Encodable<crate::generated::kiln::runner::v1::PrepareUploadResponse>
for ::buffa::view::OwnedView<
    crate::generated::kiln::runner::v1::__buffa::view::PrepareUploadResponseView<'static>,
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
impl ::connectrpc::Encodable<crate::generated::kiln::runner::v1::MintIdentityResponse>
for crate::generated::kiln::runner::v1::__buffa::view::MintIdentityResponseView<'_> {
    fn encode(
        &self,
        codec: ::connectrpc::CodecFormat,
    ) -> ::std::result::Result<::buffa::bytes::Bytes, ::connectrpc::ConnectError> {
        ::connectrpc::__codegen::encode_view_body(self, codec)
    }
}
impl ::connectrpc::Encodable<crate::generated::kiln::runner::v1::MintIdentityResponse>
for ::buffa::view::OwnedView<
    crate::generated::kiln::runner::v1::__buffa::view::MintIdentityResponseView<'static>,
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
pub const RUNNER_SERVICE_SERVICE_NAME: &str = "kiln.runner.v1.RunnerService";
/// Static [`Spec`](::connectrpc::Spec) for the `RegisterRunner` RPC, as seen by the server; the generated client passes it with [`origin`](::connectrpc::Spec::origin) `Client` (compare across sides with [`Spec::same_method`](::connectrpc::Spec::same_method)).
pub const RUNNER_SERVICE_REGISTER_RUNNER_SPEC: ::connectrpc::Spec = ::connectrpc::Spec::server(
        "/kiln.runner.v1.RunnerService/RegisterRunner",
        ::connectrpc::StreamType::Unary,
    )
    .with_idempotency_level(::connectrpc::IdempotencyLevel::Unknown);
/// Static [`Spec`](::connectrpc::Spec) for the `GetAccessToken` RPC, as seen by the server; the generated client passes it with [`origin`](::connectrpc::Spec::origin) `Client` (compare across sides with [`Spec::same_method`](::connectrpc::Spec::same_method)).
pub const RUNNER_SERVICE_GET_ACCESS_TOKEN_SPEC: ::connectrpc::Spec = ::connectrpc::Spec::server(
        "/kiln.runner.v1.RunnerService/GetAccessToken",
        ::connectrpc::StreamType::Unary,
    )
    .with_idempotency_level(::connectrpc::IdempotencyLevel::Unknown);
/// Static [`Spec`](::connectrpc::Spec) for the `Sync` RPC, as seen by the server; the generated client passes it with [`origin`](::connectrpc::Spec::origin) `Client` (compare across sides with [`Spec::same_method`](::connectrpc::Spec::same_method)).
pub const RUNNER_SERVICE_SYNC_SPEC: ::connectrpc::Spec = ::connectrpc::Spec::server(
        "/kiln.runner.v1.RunnerService/Sync",
        ::connectrpc::StreamType::Unary,
    )
    .with_idempotency_level(::connectrpc::IdempotencyLevel::Unknown);
/// Static [`Spec`](::connectrpc::Spec) for the `PushJobEvents` RPC, as seen by the server; the generated client passes it with [`origin`](::connectrpc::Spec::origin) `Client` (compare across sides with [`Spec::same_method`](::connectrpc::Spec::same_method)).
pub const RUNNER_SERVICE_PUSH_JOB_EVENTS_SPEC: ::connectrpc::Spec = ::connectrpc::Spec::server(
        "/kiln.runner.v1.RunnerService/PushJobEvents",
        ::connectrpc::StreamType::Unary,
    )
    .with_idempotency_level(::connectrpc::IdempotencyLevel::Unknown);
/// Static [`Spec`](::connectrpc::Spec) for the `CompleteJob` RPC, as seen by the server; the generated client passes it with [`origin`](::connectrpc::Spec::origin) `Client` (compare across sides with [`Spec::same_method`](::connectrpc::Spec::same_method)).
pub const RUNNER_SERVICE_COMPLETE_JOB_SPEC: ::connectrpc::Spec = ::connectrpc::Spec::server(
        "/kiln.runner.v1.RunnerService/CompleteJob",
        ::connectrpc::StreamType::Unary,
    )
    .with_idempotency_level(::connectrpc::IdempotencyLevel::Unknown);
/// Static [`Spec`](::connectrpc::Spec) for the `LookupCache` RPC, as seen by the server; the generated client passes it with [`origin`](::connectrpc::Spec::origin) `Client` (compare across sides with [`Spec::same_method`](::connectrpc::Spec::same_method)).
pub const RUNNER_SERVICE_LOOKUP_CACHE_SPEC: ::connectrpc::Spec = ::connectrpc::Spec::server(
        "/kiln.runner.v1.RunnerService/LookupCache",
        ::connectrpc::StreamType::Unary,
    )
    .with_idempotency_level(::connectrpc::IdempotencyLevel::Unknown);
/// Static [`Spec`](::connectrpc::Spec) for the `CommitCache` RPC, as seen by the server; the generated client passes it with [`origin`](::connectrpc::Spec::origin) `Client` (compare across sides with [`Spec::same_method`](::connectrpc::Spec::same_method)).
pub const RUNNER_SERVICE_COMMIT_CACHE_SPEC: ::connectrpc::Spec = ::connectrpc::Spec::server(
        "/kiln.runner.v1.RunnerService/CommitCache",
        ::connectrpc::StreamType::Unary,
    )
    .with_idempotency_level(::connectrpc::IdempotencyLevel::Unknown);
/// Static [`Spec`](::connectrpc::Spec) for the `PrepareUpload` RPC, as seen by the server; the generated client passes it with [`origin`](::connectrpc::Spec::origin) `Client` (compare across sides with [`Spec::same_method`](::connectrpc::Spec::same_method)).
pub const RUNNER_SERVICE_PREPARE_UPLOAD_SPEC: ::connectrpc::Spec = ::connectrpc::Spec::server(
        "/kiln.runner.v1.RunnerService/PrepareUpload",
        ::connectrpc::StreamType::Unary,
    )
    .with_idempotency_level(::connectrpc::IdempotencyLevel::Unknown);
/// Static [`Spec`](::connectrpc::Spec) for the `MintIdentity` RPC, as seen by the server; the generated client passes it with [`origin`](::connectrpc::Spec::origin) `Client` (compare across sides with [`Spec::same_method`](::connectrpc::Spec::same_method)).
pub const RUNNER_SERVICE_MINT_IDENTITY_SPEC: ::connectrpc::Spec = ::connectrpc::Spec::server(
        "/kiln.runner.v1.RunnerService/MintIdentity",
        ::connectrpc::StreamType::Unary,
    )
    .with_idempotency_level(::connectrpc::IdempotencyLevel::Unknown);
/// RunnerService is what `kiln runner` calls on the server
/// (docs/design/runner-protocol.md). The runner always calls the server, and
/// every call is unary and safe to retry.
///
/// RegisterRunner and GetAccessToken need no bearer token, Sync the runner's
/// access token, and a job's own RPCs (PushJobEvents, CompleteJob,
/// LookupCache, CommitCache, PrepareUpload, MintIdentity) its job token from the
/// assignment. A job token is for one job and one lease: once the job ends or
/// is given to another runner, its calls fail with UNAUTHENTICATED.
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
pub trait RunnerService: Send + Sync + 'static {
    /// RegisterRunner exchanges a pool's registration token and the runner's
    /// public key for a runner ID and a first access token. Called once per
    /// runner identity: a restarted runner keeps its ID and key.
    ///
    /// `'a` lets the response body borrow from `&self` (e.g. server-resident state).
    ///
    /// `request` is borrowed from the request body and is valid for the
    /// duration of the call; message fields are read directly on it
    /// (zero-copy). The response cannot borrow from `request` — use
    /// `.to_owned_message()` (or copy the specific fields) for anything
    /// returned, stored, or moved into `tokio::spawn`.
    fn register_runner<'a>(
        &'a self,
        ctx: ::connectrpc::RequestContext,
        request: ::connectrpc::ServiceRequest<
            '_,
            crate::generated::kiln::runner::v1::RegisterRunnerRequest,
        >,
    ) -> impl ::std::future::Future<
        Output = ::connectrpc::ServiceResult<
            impl ::connectrpc::Encodable<
                crate::generated::kiln::runner::v1::RegisterRunnerResponse,
            > + Send + use<'a, Self>,
        >,
    > + Send;
    /// GetAccessToken exchanges an assertion signed with the runner's key for a
    /// fresh access token. Needs no bearer token. The runner calls it at start
    /// and before its access token expires.
    ///
    /// `'a` lets the response body borrow from `&self` (e.g. server-resident state).
    ///
    /// `request` is borrowed from the request body and is valid for the
    /// duration of the call; message fields are read directly on it
    /// (zero-copy). The response cannot borrow from `request` — use
    /// `.to_owned_message()` (or copy the specific fields) for anything
    /// returned, stored, or moved into `tokio::spawn`.
    fn get_access_token<'a>(
        &'a self,
        ctx: ::connectrpc::RequestContext,
        request: ::connectrpc::ServiceRequest<
            '_,
            crate::generated::kiln::runner::v1::GetAccessTokenRequest,
        >,
    ) -> impl ::std::future::Future<
        Output = ::connectrpc::ServiceResult<
            impl ::connectrpc::Encodable<
                crate::generated::kiln::runner::v1::GetAccessTokenResponse,
            > + Send + use<'a, Self>,
        >,
    > + Send;
    /// Sync reports the runner's state, renews the leases of its jobs, and
    /// returns what to do next. Long-polls while the runner has free slots.
    ///
    /// `'a` lets the response body borrow from `&self` (e.g. server-resident state).
    ///
    /// `request` is borrowed from the request body and is valid for the
    /// duration of the call; message fields are read directly on it
    /// (zero-copy). The response cannot borrow from `request` — use
    /// `.to_owned_message()` (or copy the specific fields) for anything
    /// returned, stored, or moved into `tokio::spawn`.
    fn sync<'a>(
        &'a self,
        ctx: ::connectrpc::RequestContext,
        request: ::connectrpc::ServiceRequest<
            '_,
            crate::generated::kiln::runner::v1::SyncRequest,
        >,
    ) -> impl ::std::future::Future<
        Output = ::connectrpc::ServiceResult<
            impl ::connectrpc::Encodable<
                crate::generated::kiln::runner::v1::SyncResponse,
            > + Send + use<'a, Self>,
        >,
    > + Send;
    /// PushJobEvents sends a batch of a job's step events and log chunks.
    ///
    /// `'a` lets the response body borrow from `&self` (e.g. server-resident state).
    ///
    /// `request` is borrowed from the request body and is valid for the
    /// duration of the call; message fields are read directly on it
    /// (zero-copy). The response cannot borrow from `request` — use
    /// `.to_owned_message()` (or copy the specific fields) for anything
    /// returned, stored, or moved into `tokio::spawn`.
    fn push_job_events<'a>(
        &'a self,
        ctx: ::connectrpc::RequestContext,
        request: ::connectrpc::ServiceRequest<
            '_,
            crate::generated::kiln::runner::v1::PushJobEventsRequest,
        >,
    ) -> impl ::std::future::Future<
        Output = ::connectrpc::ServiceResult<
            impl ::connectrpc::Encodable<
                crate::generated::kiln::runner::v1::PushJobEventsResponse,
            > + Send + use<'a, Self>,
        >,
    > + Send;
    /// CompleteJob reports how a job ended. Its lease ends with it. Idempotent:
    /// a retry with the same lease and result succeeds.
    ///
    /// `'a` lets the response body borrow from `&self` (e.g. server-resident state).
    ///
    /// `request` is borrowed from the request body and is valid for the
    /// duration of the call; message fields are read directly on it
    /// (zero-copy). The response cannot borrow from `request` — use
    /// `.to_owned_message()` (or copy the specific fields) for anything
    /// returned, stored, or moved into `tokio::spawn`.
    fn complete_job<'a>(
        &'a self,
        ctx: ::connectrpc::RequestContext,
        request: ::connectrpc::ServiceRequest<
            '_,
            crate::generated::kiln::runner::v1::CompleteJobRequest,
        >,
    ) -> impl ::std::future::Future<
        Output = ::connectrpc::ServiceResult<
            impl ::connectrpc::Encodable<
                crate::generated::kiln::runner::v1::CompleteJobResponse,
            > + Send + use<'a, Self>,
        >,
    > + Send;
    /// LookupCache checks the step cache for a key.
    ///
    /// `'a` lets the response body borrow from `&self` (e.g. server-resident state).
    ///
    /// `request` is borrowed from the request body and is valid for the
    /// duration of the call; message fields are read directly on it
    /// (zero-copy). The response cannot borrow from `request` — use
    /// `.to_owned_message()` (or copy the specific fields) for anything
    /// returned, stored, or moved into `tokio::spawn`.
    fn lookup_cache<'a>(
        &'a self,
        ctx: ::connectrpc::RequestContext,
        request: ::connectrpc::ServiceRequest<
            '_,
            crate::generated::kiln::runner::v1::LookupCacheRequest,
        >,
    ) -> impl ::std::future::Future<
        Output = ::connectrpc::ServiceResult<
            impl ::connectrpc::Encodable<
                crate::generated::kiln::runner::v1::LookupCacheResponse,
            > + Send + use<'a, Self>,
        >,
    > + Send;
    /// CommitCache stores an uploaded blob as a step cache entry. The first
    /// commit for a key wins.
    ///
    /// `'a` lets the response body borrow from `&self` (e.g. server-resident state).
    ///
    /// `request` is borrowed from the request body and is valid for the
    /// duration of the call; message fields are read directly on it
    /// (zero-copy). The response cannot borrow from `request` — use
    /// `.to_owned_message()` (or copy the specific fields) for anything
    /// returned, stored, or moved into `tokio::spawn`.
    fn commit_cache<'a>(
        &'a self,
        ctx: ::connectrpc::RequestContext,
        request: ::connectrpc::ServiceRequest<
            '_,
            crate::generated::kiln::runner::v1::CommitCacheRequest,
        >,
    ) -> impl ::std::future::Future<
        Output = ::connectrpc::ServiceResult<
            impl ::connectrpc::Encodable<
                crate::generated::kiln::runner::v1::CommitCacheResponse,
            > + Send + use<'a, Self>,
        >,
    > + Send;
    /// PrepareUpload returns a presigned URL to upload one blob to object
    /// storage.
    ///
    /// `'a` lets the response body borrow from `&self` (e.g. server-resident state).
    ///
    /// `request` is borrowed from the request body and is valid for the
    /// duration of the call; message fields are read directly on it
    /// (zero-copy). The response cannot borrow from `request` — use
    /// `.to_owned_message()` (or copy the specific fields) for anything
    /// returned, stored, or moved into `tokio::spawn`.
    fn prepare_upload<'a>(
        &'a self,
        ctx: ::connectrpc::RequestContext,
        request: ::connectrpc::ServiceRequest<
            '_,
            crate::generated::kiln::runner::v1::PrepareUploadRequest,
        >,
    ) -> impl ::std::future::Future<
        Output = ::connectrpc::ServiceResult<
            impl ::connectrpc::Encodable<
                crate::generated::kiln::runner::v1::PrepareUploadResponse,
            > + Send + use<'a, Self>,
        >,
    > + Send;
    /// MintIdentity signs an OIDC token for a step granted `identity:`
    /// (docs/design/secrets.md, phase S6). The supervisor asks for one before
    /// the step starts and again before it expires; the job process never
    /// holds a credential that can mint. Refused for runs from forks.
    ///
    /// `'a` lets the response body borrow from `&self` (e.g. server-resident state).
    ///
    /// `request` is borrowed from the request body and is valid for the
    /// duration of the call; message fields are read directly on it
    /// (zero-copy). The response cannot borrow from `request` — use
    /// `.to_owned_message()` (or copy the specific fields) for anything
    /// returned, stored, or moved into `tokio::spawn`.
    fn mint_identity<'a>(
        &'a self,
        ctx: ::connectrpc::RequestContext,
        request: ::connectrpc::ServiceRequest<
            '_,
            crate::generated::kiln::runner::v1::MintIdentityRequest,
        >,
    ) -> impl ::std::future::Future<
        Output = ::connectrpc::ServiceResult<
            impl ::connectrpc::Encodable<
                crate::generated::kiln::runner::v1::MintIdentityResponse,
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
pub trait RunnerServiceExt: RunnerService {
    /// Register this service implementation with a Router.
    ///
    /// Takes ownership of the `Arc<Self>` and returns a new Router with
    /// this service's methods registered.
    fn register(
        self: ::std::sync::Arc<Self>,
        router: ::connectrpc::Router,
    ) -> ::connectrpc::Router;
}
impl<S: RunnerService> RunnerServiceExt for S {
    fn register(
        self: ::std::sync::Arc<Self>,
        router: ::connectrpc::Router,
    ) -> ::connectrpc::Router {
        router
            .route_view(
                RUNNER_SERVICE_SERVICE_NAME,
                "RegisterRunner",
                {
                    let svc = ::std::sync::Arc::clone(&self);
                    ::connectrpc::view_handler_fn(move |
                        ctx,
                        req: ::buffa::view::OwnedView<
                            crate::generated::kiln::runner::v1::__buffa::view::RegisterRunnerRequestView<
                                'static,
                            >,
                        >,
                        format|
                    {
                        let svc = ::std::sync::Arc::clone(&svc);
                        async move {
                            let sreq = ::connectrpc::ServiceRequest::<
                                crate::generated::kiln::runner::v1::RegisterRunnerRequest,
                            >::from_parts(req.reborrow(), req.bytes());
                            svc.register_runner(ctx, sreq)
                                .await?
                                .encode::<
                                    crate::generated::kiln::runner::v1::RegisterRunnerResponse,
                                >(format)
                        }
                    })
                },
            )
            .with_spec(RUNNER_SERVICE_REGISTER_RUNNER_SPEC)
            .route_view(
                RUNNER_SERVICE_SERVICE_NAME,
                "GetAccessToken",
                {
                    let svc = ::std::sync::Arc::clone(&self);
                    ::connectrpc::view_handler_fn(move |
                        ctx,
                        req: ::buffa::view::OwnedView<
                            crate::generated::kiln::runner::v1::__buffa::view::GetAccessTokenRequestView<
                                'static,
                            >,
                        >,
                        format|
                    {
                        let svc = ::std::sync::Arc::clone(&svc);
                        async move {
                            let sreq = ::connectrpc::ServiceRequest::<
                                crate::generated::kiln::runner::v1::GetAccessTokenRequest,
                            >::from_parts(req.reborrow(), req.bytes());
                            svc.get_access_token(ctx, sreq)
                                .await?
                                .encode::<
                                    crate::generated::kiln::runner::v1::GetAccessTokenResponse,
                                >(format)
                        }
                    })
                },
            )
            .with_spec(RUNNER_SERVICE_GET_ACCESS_TOKEN_SPEC)
            .route_view(
                RUNNER_SERVICE_SERVICE_NAME,
                "Sync",
                {
                    let svc = ::std::sync::Arc::clone(&self);
                    ::connectrpc::view_handler_fn(move |
                        ctx,
                        req: ::buffa::view::OwnedView<
                            crate::generated::kiln::runner::v1::__buffa::view::SyncRequestView<
                                'static,
                            >,
                        >,
                        format|
                    {
                        let svc = ::std::sync::Arc::clone(&svc);
                        async move {
                            let sreq = ::connectrpc::ServiceRequest::<
                                crate::generated::kiln::runner::v1::SyncRequest,
                            >::from_parts(req.reborrow(), req.bytes());
                            svc.sync(ctx, sreq)
                                .await?
                                .encode::<
                                    crate::generated::kiln::runner::v1::SyncResponse,
                                >(format)
                        }
                    })
                },
            )
            .with_spec(RUNNER_SERVICE_SYNC_SPEC)
            .route_view(
                RUNNER_SERVICE_SERVICE_NAME,
                "PushJobEvents",
                {
                    let svc = ::std::sync::Arc::clone(&self);
                    ::connectrpc::view_handler_fn(move |
                        ctx,
                        req: ::buffa::view::OwnedView<
                            crate::generated::kiln::runner::v1::__buffa::view::PushJobEventsRequestView<
                                'static,
                            >,
                        >,
                        format|
                    {
                        let svc = ::std::sync::Arc::clone(&svc);
                        async move {
                            let sreq = ::connectrpc::ServiceRequest::<
                                crate::generated::kiln::runner::v1::PushJobEventsRequest,
                            >::from_parts(req.reborrow(), req.bytes());
                            svc.push_job_events(ctx, sreq)
                                .await?
                                .encode::<
                                    crate::generated::kiln::runner::v1::PushJobEventsResponse,
                                >(format)
                        }
                    })
                },
            )
            .with_spec(RUNNER_SERVICE_PUSH_JOB_EVENTS_SPEC)
            .route_view(
                RUNNER_SERVICE_SERVICE_NAME,
                "CompleteJob",
                {
                    let svc = ::std::sync::Arc::clone(&self);
                    ::connectrpc::view_handler_fn(move |
                        ctx,
                        req: ::buffa::view::OwnedView<
                            crate::generated::kiln::runner::v1::__buffa::view::CompleteJobRequestView<
                                'static,
                            >,
                        >,
                        format|
                    {
                        let svc = ::std::sync::Arc::clone(&svc);
                        async move {
                            let sreq = ::connectrpc::ServiceRequest::<
                                crate::generated::kiln::runner::v1::CompleteJobRequest,
                            >::from_parts(req.reborrow(), req.bytes());
                            svc.complete_job(ctx, sreq)
                                .await?
                                .encode::<
                                    crate::generated::kiln::runner::v1::CompleteJobResponse,
                                >(format)
                        }
                    })
                },
            )
            .with_spec(RUNNER_SERVICE_COMPLETE_JOB_SPEC)
            .route_view(
                RUNNER_SERVICE_SERVICE_NAME,
                "LookupCache",
                {
                    let svc = ::std::sync::Arc::clone(&self);
                    ::connectrpc::view_handler_fn(move |
                        ctx,
                        req: ::buffa::view::OwnedView<
                            crate::generated::kiln::runner::v1::__buffa::view::LookupCacheRequestView<
                                'static,
                            >,
                        >,
                        format|
                    {
                        let svc = ::std::sync::Arc::clone(&svc);
                        async move {
                            let sreq = ::connectrpc::ServiceRequest::<
                                crate::generated::kiln::runner::v1::LookupCacheRequest,
                            >::from_parts(req.reborrow(), req.bytes());
                            svc.lookup_cache(ctx, sreq)
                                .await?
                                .encode::<
                                    crate::generated::kiln::runner::v1::LookupCacheResponse,
                                >(format)
                        }
                    })
                },
            )
            .with_spec(RUNNER_SERVICE_LOOKUP_CACHE_SPEC)
            .route_view(
                RUNNER_SERVICE_SERVICE_NAME,
                "CommitCache",
                {
                    let svc = ::std::sync::Arc::clone(&self);
                    ::connectrpc::view_handler_fn(move |
                        ctx,
                        req: ::buffa::view::OwnedView<
                            crate::generated::kiln::runner::v1::__buffa::view::CommitCacheRequestView<
                                'static,
                            >,
                        >,
                        format|
                    {
                        let svc = ::std::sync::Arc::clone(&svc);
                        async move {
                            let sreq = ::connectrpc::ServiceRequest::<
                                crate::generated::kiln::runner::v1::CommitCacheRequest,
                            >::from_parts(req.reborrow(), req.bytes());
                            svc.commit_cache(ctx, sreq)
                                .await?
                                .encode::<
                                    crate::generated::kiln::runner::v1::CommitCacheResponse,
                                >(format)
                        }
                    })
                },
            )
            .with_spec(RUNNER_SERVICE_COMMIT_CACHE_SPEC)
            .route_view(
                RUNNER_SERVICE_SERVICE_NAME,
                "PrepareUpload",
                {
                    let svc = ::std::sync::Arc::clone(&self);
                    ::connectrpc::view_handler_fn(move |
                        ctx,
                        req: ::buffa::view::OwnedView<
                            crate::generated::kiln::runner::v1::__buffa::view::PrepareUploadRequestView<
                                'static,
                            >,
                        >,
                        format|
                    {
                        let svc = ::std::sync::Arc::clone(&svc);
                        async move {
                            let sreq = ::connectrpc::ServiceRequest::<
                                crate::generated::kiln::runner::v1::PrepareUploadRequest,
                            >::from_parts(req.reborrow(), req.bytes());
                            svc.prepare_upload(ctx, sreq)
                                .await?
                                .encode::<
                                    crate::generated::kiln::runner::v1::PrepareUploadResponse,
                                >(format)
                        }
                    })
                },
            )
            .with_spec(RUNNER_SERVICE_PREPARE_UPLOAD_SPEC)
            .route_view(
                RUNNER_SERVICE_SERVICE_NAME,
                "MintIdentity",
                {
                    let svc = ::std::sync::Arc::clone(&self);
                    ::connectrpc::view_handler_fn(move |
                        ctx,
                        req: ::buffa::view::OwnedView<
                            crate::generated::kiln::runner::v1::__buffa::view::MintIdentityRequestView<
                                'static,
                            >,
                        >,
                        format|
                    {
                        let svc = ::std::sync::Arc::clone(&svc);
                        async move {
                            let sreq = ::connectrpc::ServiceRequest::<
                                crate::generated::kiln::runner::v1::MintIdentityRequest,
                            >::from_parts(req.reborrow(), req.bytes());
                            svc.mint_identity(ctx, sreq)
                                .await?
                                .encode::<
                                    crate::generated::kiln::runner::v1::MintIdentityResponse,
                                >(format)
                        }
                    })
                },
            )
            .with_spec(RUNNER_SERVICE_MINT_IDENTITY_SPEC)
    }
}
/// Type-inference marker used by [`Router::add_service`](::connectrpc::Router::add_service).
#[doc(hidden)]
pub struct RunnerServiceRegisterMarker;
impl<S: RunnerService> ::connectrpc::ServiceRegister<RunnerServiceRegisterMarker>
for ::std::sync::Arc<S> {
    fn register_service(self, router: ::connectrpc::Router) -> ::connectrpc::Router {
        <S as RunnerServiceExt>::register(self, router)
    }
}
/// Monomorphic dispatcher for `RunnerService`.
///
/// Unlike `.register(Router)` which type-erases each method into an `Arc<dyn ErasedHandler>` stored in a `HashMap`, this struct dispatches via a compile-time `match` on method name: no vtable, no hash lookup.
///
/// # Example
///
/// ```rust,ignore
/// use connectrpc::ConnectRpcService;
///
/// let server = RunnerServiceServer::new(MyImpl);
/// let service = ConnectRpcService::new(server);
/// // hand `service` to axum/hyper as a fallback_service
/// ```
pub struct RunnerServiceServer<T> {
    inner: ::std::sync::Arc<T>,
}
impl<T: RunnerService> RunnerServiceServer<T> {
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
impl<T> Clone for RunnerServiceServer<T> {
    fn clone(&self) -> Self {
        Self {
            inner: ::std::sync::Arc::clone(&self.inner),
        }
    }
}
impl<T: RunnerService> ::connectrpc::Dispatcher for RunnerServiceServer<T> {
    #[inline]
    fn lookup(
        &self,
        path: &str,
    ) -> Option<::connectrpc::dispatcher::codegen::MethodDescriptor> {
        let method = path.strip_prefix("kiln.runner.v1.RunnerService/")?;
        match method {
            "RegisterRunner" => {
                Some(
                    ::connectrpc::dispatcher::codegen::MethodDescriptor::unary(false)
                        .with_spec(RUNNER_SERVICE_REGISTER_RUNNER_SPEC),
                )
            }
            "GetAccessToken" => {
                Some(
                    ::connectrpc::dispatcher::codegen::MethodDescriptor::unary(false)
                        .with_spec(RUNNER_SERVICE_GET_ACCESS_TOKEN_SPEC),
                )
            }
            "Sync" => {
                Some(
                    ::connectrpc::dispatcher::codegen::MethodDescriptor::unary(false)
                        .with_spec(RUNNER_SERVICE_SYNC_SPEC),
                )
            }
            "PushJobEvents" => {
                Some(
                    ::connectrpc::dispatcher::codegen::MethodDescriptor::unary(false)
                        .with_spec(RUNNER_SERVICE_PUSH_JOB_EVENTS_SPEC),
                )
            }
            "CompleteJob" => {
                Some(
                    ::connectrpc::dispatcher::codegen::MethodDescriptor::unary(false)
                        .with_spec(RUNNER_SERVICE_COMPLETE_JOB_SPEC),
                )
            }
            "LookupCache" => {
                Some(
                    ::connectrpc::dispatcher::codegen::MethodDescriptor::unary(false)
                        .with_spec(RUNNER_SERVICE_LOOKUP_CACHE_SPEC),
                )
            }
            "CommitCache" => {
                Some(
                    ::connectrpc::dispatcher::codegen::MethodDescriptor::unary(false)
                        .with_spec(RUNNER_SERVICE_COMMIT_CACHE_SPEC),
                )
            }
            "PrepareUpload" => {
                Some(
                    ::connectrpc::dispatcher::codegen::MethodDescriptor::unary(false)
                        .with_spec(RUNNER_SERVICE_PREPARE_UPLOAD_SPEC),
                )
            }
            "MintIdentity" => {
                Some(
                    ::connectrpc::dispatcher::codegen::MethodDescriptor::unary(false)
                        .with_spec(RUNNER_SERVICE_MINT_IDENTITY_SPEC),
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
        let Some(method) = path.strip_prefix("kiln.runner.v1.RunnerService/") else {
            return ::connectrpc::dispatcher::codegen::unimplemented_unary(path);
        };
        let _ = (&ctx, &request, &format);
        match method {
            "RegisterRunner" => {
                let svc = ::std::sync::Arc::clone(&self.inner);
                Box::pin(async move {
                    let body = ::connectrpc::dispatcher::codegen::request_proto_bytes::<
                        crate::generated::kiln::runner::v1::RegisterRunnerRequest,
                    >(request.encoded()?, format)?;
                    let req: crate::generated::kiln::runner::v1::__buffa::view::RegisterRunnerRequestView<
                        '_,
                    > = ::connectrpc::dispatcher::codegen::decode_borrowed_request_view(
                        &body,
                        ctx.decode_options(),
                    )?;
                    let req = ::connectrpc::ServiceRequest::<
                        crate::generated::kiln::runner::v1::RegisterRunnerRequest,
                    >::from_parts(&req, &body);
                    svc.register_runner(ctx, req)
                        .await?
                        .encode::<
                            crate::generated::kiln::runner::v1::RegisterRunnerResponse,
                        >(format)
                })
            }
            "GetAccessToken" => {
                let svc = ::std::sync::Arc::clone(&self.inner);
                Box::pin(async move {
                    let body = ::connectrpc::dispatcher::codegen::request_proto_bytes::<
                        crate::generated::kiln::runner::v1::GetAccessTokenRequest,
                    >(request.encoded()?, format)?;
                    let req: crate::generated::kiln::runner::v1::__buffa::view::GetAccessTokenRequestView<
                        '_,
                    > = ::connectrpc::dispatcher::codegen::decode_borrowed_request_view(
                        &body,
                        ctx.decode_options(),
                    )?;
                    let req = ::connectrpc::ServiceRequest::<
                        crate::generated::kiln::runner::v1::GetAccessTokenRequest,
                    >::from_parts(&req, &body);
                    svc.get_access_token(ctx, req)
                        .await?
                        .encode::<
                            crate::generated::kiln::runner::v1::GetAccessTokenResponse,
                        >(format)
                })
            }
            "Sync" => {
                let svc = ::std::sync::Arc::clone(&self.inner);
                Box::pin(async move {
                    let body = ::connectrpc::dispatcher::codegen::request_proto_bytes::<
                        crate::generated::kiln::runner::v1::SyncRequest,
                    >(request.encoded()?, format)?;
                    let req: crate::generated::kiln::runner::v1::__buffa::view::SyncRequestView<
                        '_,
                    > = ::connectrpc::dispatcher::codegen::decode_borrowed_request_view(
                        &body,
                        ctx.decode_options(),
                    )?;
                    let req = ::connectrpc::ServiceRequest::<
                        crate::generated::kiln::runner::v1::SyncRequest,
                    >::from_parts(&req, &body);
                    svc.sync(ctx, req)
                        .await?
                        .encode::<
                            crate::generated::kiln::runner::v1::SyncResponse,
                        >(format)
                })
            }
            "PushJobEvents" => {
                let svc = ::std::sync::Arc::clone(&self.inner);
                Box::pin(async move {
                    let body = ::connectrpc::dispatcher::codegen::request_proto_bytes::<
                        crate::generated::kiln::runner::v1::PushJobEventsRequest,
                    >(request.encoded()?, format)?;
                    let req: crate::generated::kiln::runner::v1::__buffa::view::PushJobEventsRequestView<
                        '_,
                    > = ::connectrpc::dispatcher::codegen::decode_borrowed_request_view(
                        &body,
                        ctx.decode_options(),
                    )?;
                    let req = ::connectrpc::ServiceRequest::<
                        crate::generated::kiln::runner::v1::PushJobEventsRequest,
                    >::from_parts(&req, &body);
                    svc.push_job_events(ctx, req)
                        .await?
                        .encode::<
                            crate::generated::kiln::runner::v1::PushJobEventsResponse,
                        >(format)
                })
            }
            "CompleteJob" => {
                let svc = ::std::sync::Arc::clone(&self.inner);
                Box::pin(async move {
                    let body = ::connectrpc::dispatcher::codegen::request_proto_bytes::<
                        crate::generated::kiln::runner::v1::CompleteJobRequest,
                    >(request.encoded()?, format)?;
                    let req: crate::generated::kiln::runner::v1::__buffa::view::CompleteJobRequestView<
                        '_,
                    > = ::connectrpc::dispatcher::codegen::decode_borrowed_request_view(
                        &body,
                        ctx.decode_options(),
                    )?;
                    let req = ::connectrpc::ServiceRequest::<
                        crate::generated::kiln::runner::v1::CompleteJobRequest,
                    >::from_parts(&req, &body);
                    svc.complete_job(ctx, req)
                        .await?
                        .encode::<
                            crate::generated::kiln::runner::v1::CompleteJobResponse,
                        >(format)
                })
            }
            "LookupCache" => {
                let svc = ::std::sync::Arc::clone(&self.inner);
                Box::pin(async move {
                    let body = ::connectrpc::dispatcher::codegen::request_proto_bytes::<
                        crate::generated::kiln::runner::v1::LookupCacheRequest,
                    >(request.encoded()?, format)?;
                    let req: crate::generated::kiln::runner::v1::__buffa::view::LookupCacheRequestView<
                        '_,
                    > = ::connectrpc::dispatcher::codegen::decode_borrowed_request_view(
                        &body,
                        ctx.decode_options(),
                    )?;
                    let req = ::connectrpc::ServiceRequest::<
                        crate::generated::kiln::runner::v1::LookupCacheRequest,
                    >::from_parts(&req, &body);
                    svc.lookup_cache(ctx, req)
                        .await?
                        .encode::<
                            crate::generated::kiln::runner::v1::LookupCacheResponse,
                        >(format)
                })
            }
            "CommitCache" => {
                let svc = ::std::sync::Arc::clone(&self.inner);
                Box::pin(async move {
                    let body = ::connectrpc::dispatcher::codegen::request_proto_bytes::<
                        crate::generated::kiln::runner::v1::CommitCacheRequest,
                    >(request.encoded()?, format)?;
                    let req: crate::generated::kiln::runner::v1::__buffa::view::CommitCacheRequestView<
                        '_,
                    > = ::connectrpc::dispatcher::codegen::decode_borrowed_request_view(
                        &body,
                        ctx.decode_options(),
                    )?;
                    let req = ::connectrpc::ServiceRequest::<
                        crate::generated::kiln::runner::v1::CommitCacheRequest,
                    >::from_parts(&req, &body);
                    svc.commit_cache(ctx, req)
                        .await?
                        .encode::<
                            crate::generated::kiln::runner::v1::CommitCacheResponse,
                        >(format)
                })
            }
            "PrepareUpload" => {
                let svc = ::std::sync::Arc::clone(&self.inner);
                Box::pin(async move {
                    let body = ::connectrpc::dispatcher::codegen::request_proto_bytes::<
                        crate::generated::kiln::runner::v1::PrepareUploadRequest,
                    >(request.encoded()?, format)?;
                    let req: crate::generated::kiln::runner::v1::__buffa::view::PrepareUploadRequestView<
                        '_,
                    > = ::connectrpc::dispatcher::codegen::decode_borrowed_request_view(
                        &body,
                        ctx.decode_options(),
                    )?;
                    let req = ::connectrpc::ServiceRequest::<
                        crate::generated::kiln::runner::v1::PrepareUploadRequest,
                    >::from_parts(&req, &body);
                    svc.prepare_upload(ctx, req)
                        .await?
                        .encode::<
                            crate::generated::kiln::runner::v1::PrepareUploadResponse,
                        >(format)
                })
            }
            "MintIdentity" => {
                let svc = ::std::sync::Arc::clone(&self.inner);
                Box::pin(async move {
                    let body = ::connectrpc::dispatcher::codegen::request_proto_bytes::<
                        crate::generated::kiln::runner::v1::MintIdentityRequest,
                    >(request.encoded()?, format)?;
                    let req: crate::generated::kiln::runner::v1::__buffa::view::MintIdentityRequestView<
                        '_,
                    > = ::connectrpc::dispatcher::codegen::decode_borrowed_request_view(
                        &body,
                        ctx.decode_options(),
                    )?;
                    let req = ::connectrpc::ServiceRequest::<
                        crate::generated::kiln::runner::v1::MintIdentityRequest,
                    >::from_parts(&req, &body);
                    svc.mint_identity(ctx, req)
                        .await?
                        .encode::<
                            crate::generated::kiln::runner::v1::MintIdentityResponse,
                        >(format)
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
        let Some(method) = path.strip_prefix("kiln.runner.v1.RunnerService/") else {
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
        let Some(method) = path.strip_prefix("kiln.runner.v1.RunnerService/") else {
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
        let Some(method) = path.strip_prefix("kiln.runner.v1.RunnerService/") else {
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
/// let client = RunnerServiceClient::new(conn, config);
/// let response = client.register_runner(request).await?;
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
/// let client = RunnerServiceClient::new(http, config);
/// let response = client.register_runner(request).await?;
/// ```
///
/// # Working with the response
///
/// Unary calls return [`UnaryResponse<OwnedView<FooView>>`](::connectrpc::client::UnaryResponse).
/// [`view()`](::connectrpc::client::UnaryResponse::view) borrows the response
/// message, so field access is zero-copy:
///
/// ```rust,ignore
/// let resp = client.register_runner(request).await?;
/// let name: &str = resp.view().name;  // borrow into the response buffer
/// ```
///
/// If you need the owned struct (e.g. to store or pass by value), use
/// [`into_owned()`](::connectrpc::client::UnaryResponse::into_owned):
///
/// ```rust,ignore
/// let owned = client.register_runner(request).await?.into_owned();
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
pub struct RunnerServiceClient<T> {
    transport: T,
    config: ::connectrpc::client::ClientConfig,
}
#[cfg(feature = "client")]
impl<T> RunnerServiceClient<T>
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
    /// Call the RegisterRunner RPC. Sends a request to /kiln.runner.v1.RunnerService/RegisterRunner.
    pub async fn register_runner(
        &self,
        request: crate::generated::kiln::runner::v1::RegisterRunnerRequest,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::generated::kiln::runner::v1::__buffa::view::RegisterRunnerResponseView<
                    'static,
                >,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        self.register_runner_with_options(
                request,
                ::connectrpc::client::CallOptions::default(),
            )
            .await
    }
    /// Call the RegisterRunner RPC with explicit per-call options. Options override [`ClientConfig`](::connectrpc::client::ClientConfig) defaults.
    pub async fn register_runner_with_options(
        &self,
        request: crate::generated::kiln::runner::v1::RegisterRunnerRequest,
        options: ::connectrpc::client::CallOptions,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::generated::kiln::runner::v1::__buffa::view::RegisterRunnerResponseView<
                    'static,
                >,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        ::connectrpc::client::call_unary(
                &self.transport,
                &self.config,
                RUNNER_SERVICE_REGISTER_RUNNER_SPEC
                    .with_origin(::connectrpc::SpecOrigin::Client),
                request,
                options,
            )
            .await
    }
    /// Call the GetAccessToken RPC. Sends a request to /kiln.runner.v1.RunnerService/GetAccessToken.
    pub async fn get_access_token(
        &self,
        request: crate::generated::kiln::runner::v1::GetAccessTokenRequest,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::generated::kiln::runner::v1::__buffa::view::GetAccessTokenResponseView<
                    'static,
                >,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        self.get_access_token_with_options(
                request,
                ::connectrpc::client::CallOptions::default(),
            )
            .await
    }
    /// Call the GetAccessToken RPC with explicit per-call options. Options override [`ClientConfig`](::connectrpc::client::ClientConfig) defaults.
    pub async fn get_access_token_with_options(
        &self,
        request: crate::generated::kiln::runner::v1::GetAccessTokenRequest,
        options: ::connectrpc::client::CallOptions,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::generated::kiln::runner::v1::__buffa::view::GetAccessTokenResponseView<
                    'static,
                >,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        ::connectrpc::client::call_unary(
                &self.transport,
                &self.config,
                RUNNER_SERVICE_GET_ACCESS_TOKEN_SPEC
                    .with_origin(::connectrpc::SpecOrigin::Client),
                request,
                options,
            )
            .await
    }
    /// Call the Sync RPC. Sends a request to /kiln.runner.v1.RunnerService/Sync.
    pub async fn sync(
        &self,
        request: crate::generated::kiln::runner::v1::SyncRequest,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::generated::kiln::runner::v1::__buffa::view::SyncResponseView<
                    'static,
                >,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        self.sync_with_options(request, ::connectrpc::client::CallOptions::default())
            .await
    }
    /// Call the Sync RPC with explicit per-call options. Options override [`ClientConfig`](::connectrpc::client::ClientConfig) defaults.
    pub async fn sync_with_options(
        &self,
        request: crate::generated::kiln::runner::v1::SyncRequest,
        options: ::connectrpc::client::CallOptions,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::generated::kiln::runner::v1::__buffa::view::SyncResponseView<
                    'static,
                >,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        ::connectrpc::client::call_unary(
                &self.transport,
                &self.config,
                RUNNER_SERVICE_SYNC_SPEC.with_origin(::connectrpc::SpecOrigin::Client),
                request,
                options,
            )
            .await
    }
    /// Call the PushJobEvents RPC. Sends a request to /kiln.runner.v1.RunnerService/PushJobEvents.
    pub async fn push_job_events(
        &self,
        request: crate::generated::kiln::runner::v1::PushJobEventsRequest,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::generated::kiln::runner::v1::__buffa::view::PushJobEventsResponseView<
                    'static,
                >,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        self.push_job_events_with_options(
                request,
                ::connectrpc::client::CallOptions::default(),
            )
            .await
    }
    /// Call the PushJobEvents RPC with explicit per-call options. Options override [`ClientConfig`](::connectrpc::client::ClientConfig) defaults.
    pub async fn push_job_events_with_options(
        &self,
        request: crate::generated::kiln::runner::v1::PushJobEventsRequest,
        options: ::connectrpc::client::CallOptions,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::generated::kiln::runner::v1::__buffa::view::PushJobEventsResponseView<
                    'static,
                >,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        ::connectrpc::client::call_unary(
                &self.transport,
                &self.config,
                RUNNER_SERVICE_PUSH_JOB_EVENTS_SPEC
                    .with_origin(::connectrpc::SpecOrigin::Client),
                request,
                options,
            )
            .await
    }
    /// Call the CompleteJob RPC. Sends a request to /kiln.runner.v1.RunnerService/CompleteJob.
    pub async fn complete_job(
        &self,
        request: crate::generated::kiln::runner::v1::CompleteJobRequest,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::generated::kiln::runner::v1::__buffa::view::CompleteJobResponseView<
                    'static,
                >,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        self.complete_job_with_options(
                request,
                ::connectrpc::client::CallOptions::default(),
            )
            .await
    }
    /// Call the CompleteJob RPC with explicit per-call options. Options override [`ClientConfig`](::connectrpc::client::ClientConfig) defaults.
    pub async fn complete_job_with_options(
        &self,
        request: crate::generated::kiln::runner::v1::CompleteJobRequest,
        options: ::connectrpc::client::CallOptions,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::generated::kiln::runner::v1::__buffa::view::CompleteJobResponseView<
                    'static,
                >,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        ::connectrpc::client::call_unary(
                &self.transport,
                &self.config,
                RUNNER_SERVICE_COMPLETE_JOB_SPEC
                    .with_origin(::connectrpc::SpecOrigin::Client),
                request,
                options,
            )
            .await
    }
    /// Call the LookupCache RPC. Sends a request to /kiln.runner.v1.RunnerService/LookupCache.
    pub async fn lookup_cache(
        &self,
        request: crate::generated::kiln::runner::v1::LookupCacheRequest,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::generated::kiln::runner::v1::__buffa::view::LookupCacheResponseView<
                    'static,
                >,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        self.lookup_cache_with_options(
                request,
                ::connectrpc::client::CallOptions::default(),
            )
            .await
    }
    /// Call the LookupCache RPC with explicit per-call options. Options override [`ClientConfig`](::connectrpc::client::ClientConfig) defaults.
    pub async fn lookup_cache_with_options(
        &self,
        request: crate::generated::kiln::runner::v1::LookupCacheRequest,
        options: ::connectrpc::client::CallOptions,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::generated::kiln::runner::v1::__buffa::view::LookupCacheResponseView<
                    'static,
                >,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        ::connectrpc::client::call_unary(
                &self.transport,
                &self.config,
                RUNNER_SERVICE_LOOKUP_CACHE_SPEC
                    .with_origin(::connectrpc::SpecOrigin::Client),
                request,
                options,
            )
            .await
    }
    /// Call the CommitCache RPC. Sends a request to /kiln.runner.v1.RunnerService/CommitCache.
    pub async fn commit_cache(
        &self,
        request: crate::generated::kiln::runner::v1::CommitCacheRequest,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::generated::kiln::runner::v1::__buffa::view::CommitCacheResponseView<
                    'static,
                >,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        self.commit_cache_with_options(
                request,
                ::connectrpc::client::CallOptions::default(),
            )
            .await
    }
    /// Call the CommitCache RPC with explicit per-call options. Options override [`ClientConfig`](::connectrpc::client::ClientConfig) defaults.
    pub async fn commit_cache_with_options(
        &self,
        request: crate::generated::kiln::runner::v1::CommitCacheRequest,
        options: ::connectrpc::client::CallOptions,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::generated::kiln::runner::v1::__buffa::view::CommitCacheResponseView<
                    'static,
                >,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        ::connectrpc::client::call_unary(
                &self.transport,
                &self.config,
                RUNNER_SERVICE_COMMIT_CACHE_SPEC
                    .with_origin(::connectrpc::SpecOrigin::Client),
                request,
                options,
            )
            .await
    }
    /// Call the PrepareUpload RPC. Sends a request to /kiln.runner.v1.RunnerService/PrepareUpload.
    pub async fn prepare_upload(
        &self,
        request: crate::generated::kiln::runner::v1::PrepareUploadRequest,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::generated::kiln::runner::v1::__buffa::view::PrepareUploadResponseView<
                    'static,
                >,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        self.prepare_upload_with_options(
                request,
                ::connectrpc::client::CallOptions::default(),
            )
            .await
    }
    /// Call the PrepareUpload RPC with explicit per-call options. Options override [`ClientConfig`](::connectrpc::client::ClientConfig) defaults.
    pub async fn prepare_upload_with_options(
        &self,
        request: crate::generated::kiln::runner::v1::PrepareUploadRequest,
        options: ::connectrpc::client::CallOptions,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::generated::kiln::runner::v1::__buffa::view::PrepareUploadResponseView<
                    'static,
                >,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        ::connectrpc::client::call_unary(
                &self.transport,
                &self.config,
                RUNNER_SERVICE_PREPARE_UPLOAD_SPEC
                    .with_origin(::connectrpc::SpecOrigin::Client),
                request,
                options,
            )
            .await
    }
    /// Call the MintIdentity RPC. Sends a request to /kiln.runner.v1.RunnerService/MintIdentity.
    pub async fn mint_identity(
        &self,
        request: crate::generated::kiln::runner::v1::MintIdentityRequest,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::generated::kiln::runner::v1::__buffa::view::MintIdentityResponseView<
                    'static,
                >,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        self.mint_identity_with_options(
                request,
                ::connectrpc::client::CallOptions::default(),
            )
            .await
    }
    /// Call the MintIdentity RPC with explicit per-call options. Options override [`ClientConfig`](::connectrpc::client::ClientConfig) defaults.
    pub async fn mint_identity_with_options(
        &self,
        request: crate::generated::kiln::runner::v1::MintIdentityRequest,
        options: ::connectrpc::client::CallOptions,
    ) -> Result<
        ::connectrpc::client::UnaryResponse<
            ::buffa::view::OwnedView<
                crate::generated::kiln::runner::v1::__buffa::view::MintIdentityResponseView<
                    'static,
                >,
            >,
        >,
        ::connectrpc::ConnectError,
    > {
        ::connectrpc::client::call_unary(
                &self.transport,
                &self.config,
                RUNNER_SERVICE_MINT_IDENTITY_SPEC
                    .with_origin(::connectrpc::SpecOrigin::Client),
                request,
                options,
            )
            .await
    }
}
