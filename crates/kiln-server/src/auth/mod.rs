//! Who is calling, and what they may do (docs/design/auth.md, ADR-0020).
//!
//! [`admin`] checks the admin token and the web UI's session cookies;
//! [`caller`] turns a request into a [`kiln_auth::Principal`] and hands
//! handlers proof values ([`OrgAccess`], [`ProjectAccess`]) only once
//! `kiln_auth::authorize` allows the action. Handlers get an org's or a
//! project's ID from a proof and nowhere else.

mod admin;
mod caller;

pub use admin::*;
pub(crate) use caller::{Caller, ProjectAccess, org_of_signed_request};
