//! Talking to a remote: the handshake, listing refs and fetching objects by
//! id, on gix-protocol directly. gix's own fetch can't ask for a filter
//! (`blob:none`), and the server fetches pipeline files without blobs.

use std::num::NonZeroU32;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gix::ObjectId;
use gix::bstr::ByteSlice;
use gix::protocol::fetch::{Arguments, Negotiate, Shallow, Tags, negotiate};
use gix::protocol::handshake::Ref;
use gix::protocol::transport::client::blocking_io::Transport;
use gix::protocol::transport::client::blocking_io::http::Options as HttpOptions;
use gix::protocol::transport::client::blocking_io::http::options::FollowRedirects;
use gix::protocol::transport::client::blocking_io::http::reqwest::Options as ReqwestOptions;
use gix::protocol::transport::{Protocol, Service};

use crate::{Error, Interrupt, describe};

/// How to reach a remote over HTTP(S).
#[derive(Clone)]
pub struct Http {
    /// An HTTP header line (`Authorization: …`) for this remote's requests
    /// only. gix refuses redirects when it is set, so it never goes to
    /// another URL.
    pub header: Option<String>,
    /// TLS: the roots to trust.
    pub tls: Arc<rustls::ClientConfig>,
    /// For a URL an org member supplied: connect only to the addresses
    /// the guard allows, and follow no redirects (design/public-exposure.md,
    /// section 7). The caller checks an IP-literal host with
    /// [`hod_egress::Guard::check_url`] first: the resolver never sees it.
    pub guard: Option<hod_egress::Guard>,
}

impl Http {
    /// No header, no guard.
    pub fn new(tls: Arc<rustls::ClientConfig>) -> Http {
        Http {
            header: None,
            tls,
            guard: None,
        }
    }

    fn options(&self, timeout: Duration) -> HttpOptions {
        let tls = self.tls.clone();
        let guard = self.guard.clone();
        let configure: Box<
            gix::protocol::transport::client::blocking_io::http::reqwest::ConfigureClientFn,
        > = Box::new(move |b: reqwest::blocking::ClientBuilder| {
            let b = b.tls_backend_preconfigured((*tls).clone()).timeout(timeout);
            Ok(match &guard {
                Some(g) => b.dns_resolver(Arc::new(g.clone())),
                None => b,
            })
        });
        HttpOptions {
            extra_headers: self.header.iter().cloned().collect(),
            // gix puts its own redirect policy back after `configure_client`,
            // so a guarded client's is set here: a redirect is a new URL,
            // and one to an IP literal would skip the resolver.
            follow_redirects: if self.guard.is_some() {
                FollowRedirects::None
            } else {
                FollowRedirects::Initial
            },
            user_agent: Some(format!("hod/{}", env!("CARGO_PKG_VERSION"))),
            connect_timeout: Some(Duration::from_secs(20).min(timeout)),
            backend: Some(Arc::new(Mutex::new(ReqwestOptions {
                configure_client: Some(configure),
                configure_request: None,
            }))),
            ..Default::default()
        }
    }
}

/// A ref on the remote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteRef {
    /// The full name: `HEAD`, `refs/heads/main`.
    pub name: String,
    /// The object it points to; for a symbolic ref, its target's.
    pub id: ObjectId,
    /// The ref a symbolic ref points to.
    pub target: Option<String>,
    /// An annotated tag's commit.
    pub peeled: Option<ObjectId>,
}

/// What to fetch.
#[derive(Debug, Clone, Copy, Default)]
pub struct Fetch {
    /// Only this many commits of history; `None` for all of it.
    pub depth: Option<NonZeroU32>,
    /// Leave out every blob (`filter blob:none`), if the remote can.
    pub no_blobs: bool,
}

/// A connection to a remote's upload-pack, after the handshake.
pub struct Session {
    transport: Box<dyn Transport + Send>,
    handshake: gix::protocol::Handshake,
}

fn agent() -> gix::protocol::command::Feature {
    ("agent", Some(format!("hod/{}", env!("CARGO_PKG_VERSION"))))
}

impl Session {
    /// Connects to `url` and shakes hands. The caller has checked the URL's
    /// scheme; `file://` and `ssh://` run `git-upload-pack` and `ssh`.
    pub fn connect(url: &str, http: &Http, interrupt: &Interrupt) -> Result<Session, Error> {
        let mut transport = gix::protocol::transport::client::blocking_io::connect::connect(
            url,
            gix::protocol::transport::client::blocking_io::connect::Options {
                version: Protocol::V2,
                ..Default::default()
            },
        )
        .map_err(|e| Error::git(&e))?;
        if url.starts_with("http://") || url.starts_with("https://") {
            transport
                .configure(&http.options(interrupt.left()))
                .map_err(|e| Error::Git(format!("configuring HTTP: {e}")))?;
        }
        let handshake = gix::protocol::handshake(
            &mut transport,
            Service::UploadPack,
            |_| Ok(None),
            Vec::new(),
            &mut gix::progress::Discard,
        )
        .map_err(|e| Error::git(&e))?;
        Ok(Session {
            transport,
            handshake,
        })
    }

    /// The remote's refs whose names start with one of `prefixes`, and
    /// `HEAD` if asked for.
    pub fn ls_refs(&mut self, prefixes: &[&str]) -> Result<Vec<RemoteRef>, Error> {
        let refs = match self.handshake.refs.take() {
            Some(refs) => refs,
            None => {
                let mut p = gix::protocol::ls_refs::RefPrefixes::new();
                p.extend(prefixes.iter().map(|s| (*s).into()));
                gix::protocol::LsRefsCommand::new(Some(p), &self.handshake.capabilities, agent())
                    .invoke_blocking(&mut self.transport, &mut gix::progress::Discard, false)
                    .map_err(|e| Error::git(&e))?
            }
        };
        Ok(refs
            .into_iter()
            .filter_map(|r| {
                let r = match r {
                    Ref::Direct {
                        full_ref_name,
                        object,
                    } => RemoteRef {
                        name: full_ref_name.to_str_lossy().into_owned(),
                        id: object,
                        target: None,
                        peeled: None,
                    },
                    Ref::Peeled {
                        full_ref_name,
                        tag,
                        object,
                    } => RemoteRef {
                        name: full_ref_name.to_str_lossy().into_owned(),
                        id: tag,
                        target: None,
                        peeled: Some(object),
                    },
                    Ref::Symbolic {
                        full_ref_name,
                        target,
                        tag,
                        object,
                    } => RemoteRef {
                        name: full_ref_name.to_str_lossy().into_owned(),
                        id: tag.unwrap_or(object),
                        target: Some(target.to_str_lossy().into_owned()),
                        peeled: tag.map(|_| object),
                    },
                    Ref::Unborn { .. } => return None,
                };
                prefixes.iter().any(|p| r.name.starts_with(p)).then_some(r)
            })
            .collect())
    }

    /// Fetches `wants` and what they reach (as `how` says) into `repo`'s
    /// object database, as one new pack. Ends the session.
    pub fn fetch(
        mut self,
        repo: &gix::Repository,
        wants: &[ObjectId],
        how: Fetch,
        interrupt: &Interrupt,
    ) -> Result<(), Error> {
        let shallow = match how.depth {
            Some(d) => Shallow::DepthAtRemote(d),
            None => Shallow::NoChange,
        };
        let shallow_file = repo.shallow_file().map_err(|e| Error::git(&e))?;
        let mut negotiate = Wants {
            wants,
            no_blobs: how.no_blobs,
        };
        let pack_dir = repo.objects.store_ref().path().join("pack");
        let objects = repo.objects.clone();
        let hash = repo.object_hash();
        let res = gix::protocol::fetch(
            &mut negotiate,
            |reader, progress, should_interrupt| {
                gix::odb::pack::Bundle::write_to_directory(
                    reader,
                    Some(&pack_dir),
                    progress,
                    should_interrupt,
                    Some(Box::new(objects)),
                    hash,
                    gix::odb::pack::bundle::write::Options {
                        thread_limit: Some(1),
                        iteration_mode: gix::odb::pack::data::input::Mode::Verify,
                        ..Default::default()
                    },
                )
                .map(|_| true)
            },
            gix::progress::Discard,
            interrupt.flag(),
            gix::protocol::fetch::Context {
                handshake: &mut self.handshake,
                transport: &mut self.transport,
                user_agent: agent(),
                trace_packetlines: false,
            },
            gix::protocol::fetch::Options {
                shallow_file,
                shared_repository_permissions: Default::default(),
                shallow: &shallow,
                tags: Tags::None,
                reject_shallow_remote: false,
            },
        );
        // A fetch that finished just after the deadline still counts.
        if res.is_err() && interrupt.timed_out() {
            return Err(Error::TimedOut);
        }
        res.map_err(|e| Error::Git(remote_says(describe(&e))))?;
        if self.handshake.server_protocol_version == Protocol::V2 {
            let _ = gix::protocol::indicate_end_of_interaction(&mut self.transport, false);
        }
        Ok(())
    }
}

/// The remote's own message when it refused (`upload-pack: not our ref
/// …`), which gix reports inside an error about decoding its reply: as an
/// unknown `"ERR …"` header over HTTP, as a failed read over `file://`.
fn remote_says(e: String) -> String {
    match e.find("upload-pack: ") {
        Some(i) => {
            let msg = &e[i..];
            let msg = msg.split_once('"').map_or(msg, |(m, _)| m);
            format!("the remote says: {msg}")
        }
        None => e,
    }
}

/// Negotiation for a repository with nothing in common with the remote: ask
/// for the objects, have nothing, done in one round.
struct Wants<'a> {
    wants: &'a [ObjectId],
    no_blobs: bool,
}

impl Negotiate for Wants<'_> {
    fn mark_complete_and_common_ref(&mut self) -> gix::Result<negotiate::Action> {
        Ok(negotiate::Action::MustNegotiate {
            remote_ref_target_known: Vec::new(),
        })
    }

    fn add_wants(&mut self, arguments: &mut Arguments, _known: &[bool]) -> bool {
        for id in self.wants {
            arguments.want(id);
        }
        // As git does when the remote can't filter: everything instead.
        if self.no_blobs && arguments.can_use_filter() {
            arguments.filter("blob:none");
        }
        !self.wants.is_empty()
    }

    fn one_round(
        &mut self,
        _state: &mut negotiate::one_round::State,
        _arguments: &mut Arguments,
        _previous: Option<&gix::protocol::fetch::Response>,
    ) -> gix::Result<(negotiate::Round, bool)> {
        Ok((
            negotiate::Round {
                haves_sent: 0,
                in_vain: 0,
                haves_to_send: 0,
                previous_response_had_at_least_one_in_common: false,
            },
            true,
        ))
    }
}
