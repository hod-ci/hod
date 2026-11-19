//! `kiln.v1.ServerService`.

use std::sync::Arc;

use connectrpc::{RequestContext, Response, ServiceRequest, ServiceResult};
use kiln_proto::connect::kiln::v1::ServerService;
use kiln_proto::kiln::v1::{GetServerInfoRequest, GetServerInfoResponse};

use crate::{App, VERSION};

pub(crate) struct Server(pub(crate) Arc<App>);

impl ServerService for Server {
    // Returning the concrete type, as connect-rust's own examples do.
    #[allow(refining_impl_trait)]
    async fn get_server_info(
        &self,
        ctx: RequestContext,
        _request: ServiceRequest<'_, GetServerInfoRequest>,
    ) -> ServiceResult<GetServerInfoResponse> {
        self.0.admin.check(ctx.headers())?;
        Response::ok(GetServerInfoResponse {
            version: VERSION.to_string(),
            org: self.0.org_name.clone(),
            ..Default::default()
        })
    }
}
