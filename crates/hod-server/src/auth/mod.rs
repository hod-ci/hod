//! Who is calling, and what they may do (design/auth.md, ADR-0020).
//!
//! [`admin`] checks the admin token and the web UI's session cookies;
//! [`caller`] turns a request into a [`hod_auth::Principal`] and hands
//! handlers proof values ([`OrgAccess`], [`ProjectAccess`]) only once
//! `hod_auth::authorize` allows the action. Handlers get an org's or a
//! project's ID from a proof and nowhere else.

mod admin;
mod caller;
pub mod default_rule;
mod login;
mod oidc;
pub(crate) mod rule;

pub use admin::*;
pub(crate) use caller::{Caller, OrgAccess, ProjectAccess, org_of_signed_request};
pub use login::{Provider, SignIn, router};
