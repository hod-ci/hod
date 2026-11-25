//! `services:`: containers that run beside a job.

use buffa::MessageField;
use kiln_proto::kiln::v1 as ir;

use super::names::is_ident;
use super::{Compiler, Scope, loc};
use crate::yaml::{Kind, Node};

/// A service name: a DNS label, so it can be the service's hostname.
pub fn is_service_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 63
        && !name.starts_with('-')
        && !name.ends_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

impl Compiler<'_> {
    /// A job's `services:`: a mapping from names to a service, or to an
    /// image (`redis: redis:7`).
    pub(super) fn services(&mut self, n: &Node, job: &str, scope: Scope<'_>) -> Vec<ir::Service> {
        const KEYS: &[&str] = &["image", "env", "command", "entrypoint", "ports", "ready"];
        let what = format!("{job}: services");
        let mut out = Vec::new();
        for e in self.mapping(n, &what) {
            let swhat = format!("{what}.{}", e.key);
            if !is_service_name(&e.key) {
                self.diags.add(
                    e.key_pos,
                    format!(
                        "{what}: {:?} is not a valid service name: use lowercase letters, digits and \"-\", up to 63 characters",
                        e.key
                    ),
                );
                continue;
            }
            if e.key == "localhost" {
                self.diags.add(
                    e.key_pos,
                    format!("{what}: a service can't be named localhost"),
                );
                continue;
            }
            let mut s = ir::Service {
                name: e.key.clone(),
                location: loc(e.key_pos),
                ..Default::default()
            };
            if let Kind::Scalar(_) = &e.value.kind {
                if let Some(t) = self.template(&e.value, format!("{swhat}: image"), scope) {
                    s.image = MessageField::some(t);
                    out.push(s);
                }
                continue;
            }
            let entries = self.mapping(&e.value, &swhat);
            self.check_keys(&entries, KEYS, &[], &swhat);
            let mut have_image = false;
            for f in &entries {
                let fwhat = format!("{swhat}: {}", f.key);
                match f.key.as_str() {
                    "image" => {
                        have_image = true;
                        if let Some(t) = self.template(&f.value, fwhat, scope) {
                            s.image = MessageField::some(t);
                        }
                    }
                    "env" => {
                        for v in self.mapping(&f.value, &fwhat) {
                            if !is_ident(&v.key) {
                                self.diags.add(
                                    v.key_pos,
                                    format!("{fwhat}: {:?} is not a valid variable name", v.key),
                                );
                            } else if let Some(t) =
                                self.template(&v.value, format!("{fwhat}.{}", v.key), scope)
                            {
                                s.env.insert(v.key, t);
                            }
                        }
                    }
                    "command" | "entrypoint" => {
                        let Kind::Seq(items) = &f.value.kind else {
                            self.diags.add(
                                f.value.pos,
                                format!(
                                    "{fwhat} must be a list of arguments, such as [-c, fsync=off]"
                                ),
                            );
                            continue;
                        };
                        let args: Vec<ir::Template> = items
                            .iter()
                            .enumerate()
                            .filter_map(|(i, a)| {
                                self.template(a, format!("{fwhat} item {}", i + 1), scope)
                            })
                            .collect();
                        if f.key == "command" {
                            s.command = args;
                        } else {
                            s.entrypoint = args;
                        }
                    }
                    "ports" => {
                        let items: Vec<&Node> = match &f.value.kind {
                            Kind::Seq(items) => items.iter().collect(),
                            _ => vec![&f.value],
                        };
                        for p in items {
                            let text = self.scalar(p, &fwhat);
                            match text.as_deref().map(str::parse::<u16>) {
                                Some(Ok(port)) if port > 0 => s.ports.push(port.into()),
                                Some(_) => self.diags.add(
                                    p.pos,
                                    format!(
                                        "{fwhat}: {:?} is not a port number from 1 to 65535",
                                        text.unwrap_or_default()
                                    ),
                                ),
                                None => {}
                            }
                        }
                    }
                    "ready" => match &f.value.kind {
                        Kind::Map(_) => {
                            let r = self.mapping(&f.value, &fwhat);
                            self.check_keys(&r, &["run", "timeout"], &[], &fwhat);
                            let mut have_run = false;
                            for g in &r {
                                match g.key.as_str() {
                                    "run" => {
                                        have_run = true;
                                        if let Some(run) =
                                            self.scalar(&g.value, &format!("{fwhat}: run"))
                                        {
                                            s.ready = MessageField::some(ir::ReadyCheck {
                                                run,
                                                ..Default::default()
                                            });
                                        }
                                    }
                                    "timeout" => {
                                        s.ready_timeout_ms = self
                                            .duration(&g.value, &format!("{fwhat}: timeout"))
                                            .unwrap_or_default()
                                    }
                                    _ => {}
                                }
                            }
                            if !have_run && s.ready_timeout_ms == 0 {
                                self.diags
                                    .add(f.key_pos, format!("{fwhat}: needs run or timeout"));
                            }
                        }
                        _ => {
                            if let Some(run) = self.scalar(&f.value, &fwhat) {
                                s.ready = MessageField::some(ir::ReadyCheck {
                                    run,
                                    ..Default::default()
                                });
                            }
                        }
                    },
                    _ => {}
                }
            }
            if !have_image {
                self.diags.add(
                    e.key_pos,
                    format!("{swhat}: missing required key \"image\""),
                );
                continue;
            }
            out.push(s);
        }
        out
    }
}
