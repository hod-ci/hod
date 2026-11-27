//! Service containers (`services:`): containers that run beside a job for
//! as long as it runs, such as a database for its tests.
//!
//! They share the job's network namespace, the way containers in a
//! Kubernetes pod do: the namespace's owner is the job's Docker daemon
//! sidecar with `docker: true`, else the job container, and services run
//! with `--network container:<owner>`. So steps reach a service at
//! `localhost:<port>`, and at `<name>:<port>` through an `/etc/hosts` entry
//! on the owner (`--add-host <name>:127.0.0.1`), which containers that join
//! a namespace share. Docker refuses `--add-host` on those.
//!
//! A service is ready when its `ready:` script exits 0, else when its
//! image's HEALTHCHECK says healthy, else when its ports are listening in
//! the namespace. The steps start once every service is ready.

use std::collections::HashSet;
use std::process::Stdio;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::{Docker, job_labels};
use crate::{Error, JobSpec, ServiceExit, ServiceSpec, Stop, nothing, stream};

/// The label naming the job a service belongs to, so the job's cleanup
/// finds its services by name ([`Docker::remove_services_of`]).
pub(super) const JOB_NAME_LABEL: &str = "dev.kiln.job-name";

/// How many of its last lines a service that isn't ready shows.
const TAIL: &str = "20";

/// Prints the ports listening in the container's network namespace, in
/// hex, one per line, from `/proc/net/tcp` and `tcp6` (state `0A`). Only
/// shell builtins: the job's image needn't have `ss` or `netstat`.
const LISTENING: &str = r#"for f in /proc/net/tcp /proc/net/tcp6; do [ -r "$f" ] || continue; while read -r _ local _ state _; do [ "$state" = 0A ] && echo "${local##*:}"; done < "$f"; done; true"#;

/// The container name of a job's service.
pub(super) fn container(job: &str, service: &str) -> String {
    format!("{job}-svc-{service}")
}

/// The `--add-host` options that give the namespace's owner a name for each
/// service.
pub(super) fn add_hosts(job: &JobSpec) -> Vec<String> {
    job.services
        .iter()
        .flat_map(|s| ["--add-host".to_string(), format!("{}:127.0.0.1", s.name)])
        .collect()
}

/// Whether the docker CLI reads the environment variable `name` itself, so
/// it can't carry a service's value through the CLI's environment.
fn affects_cli(name: &str) -> bool {
    const NAMES: &[&str] = &[
        "PATH",
        "HOME",
        "TMPDIR",
        "XDG_CONFIG_HOME",
        "XDG_RUNTIME_DIR",
        "LD_PRELOAD",
        "LD_LIBRARY_PATH",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "NO_PROXY",
        "ALL_PROXY",
    ];
    let upper = name.to_ascii_uppercase();
    upper.starts_with("DOCKER_") || NAMES.contains(&upper.as_str())
}

/// A job's started services.
#[derive(Debug, Default)]
pub(super) struct Services {
    /// Container names, in the order started.
    pub containers: Vec<(String, String)>,
    /// The threads following their logs; they end when the containers are
    /// removed.
    pub followers: Vec<JoinHandle<()>>,
    /// Services already reported as stopped.
    pub reported: HashSet<String>,
}

impl Services {
    /// Removes the services' containers, then waits for their log
    /// followers to read what was left.
    pub fn remove(&mut self, docker: &Docker) {
        if !self.containers.is_empty() {
            let mut args = vec!["rm", "--force", "--volumes"];
            args.extend(self.containers.iter().map(|(_, c)| c.as_str()));
            let _ = docker.output(&args);
            self.containers.clear();
        }
        for f in self.followers.drain(..) {
            let _ = f.join();
        }
    }
}

/// How a service is known to be ready.
enum Check<'a> {
    Script(&'a str),
    Health,
    Ports(Vec<u16>),
    Nothing,
}

impl Docker {
    /// Pulls the services' images. Returns their image IDs, in order.
    pub(super) fn pull_services(
        &self,
        job: &JobSpec,
        log: &mut dyn FnMut(&str),
    ) -> Result<Vec<String>, Error> {
        job.services
            .iter()
            .map(|s| {
                self.image_id(&s.image, log)
                    .map_err(|e| e.context(format!("service {}", s.name)))
            })
            .collect()
    }

    /// Starts the job's services in `owner`'s network namespace and
    /// follows their logs.
    pub(super) fn start_services(
        &self,
        job: &JobSpec,
        owner: &str,
        services: &mut Services,
        log: &mut dyn FnMut(&str),
    ) -> Result<(), Error> {
        for s in &job.services {
            let name = container(&job.name, &s.name);
            log(&format!("starting service {} ({})", s.name, s.image));
            let mut cmd = self.cli();
            cmd.args(["run", "--detach", "--name", &name]);
            cmd.args(job_labels());
            cmd.args(["--label", &format!("{JOB_NAME_LABEL}={}", job.name)]);
            cmd.args(["--network", &format!("container:{owner}")]);
            // `--env NAME` takes the value from the CLI's environment, so
            // values (secrets, later) stay off the command line. Not for
            // variables the CLI itself reads (PATH, DOCKER_HOST, proxies):
            // setting those would change where and how it runs.
            for (k, v) in &s.env {
                if affects_cli(k) {
                    cmd.arg("--env").arg(format!("{k}={v}"));
                } else {
                    cmd.arg("--env").arg(k).env(k, v);
                }
            }
            if let Some((first, _)) = s.entrypoint.split_first() {
                cmd.args(["--entrypoint", first]);
            }
            cmd.arg(&s.image);
            if let Some((_, rest)) = s.entrypoint.split_first() {
                cmd.args(rest);
            }
            cmd.args(&s.command);
            let out = cmd
                .stdin(Stdio::null())
                .output()
                .map_err(|e| Error::io("running docker", e))?;
            if !out.status.success() {
                return Err(Error::infra(format!(
                    "starting service {}: {}",
                    s.name,
                    String::from_utf8_lossy(&out.stderr).trim()
                )));
            }
            services.containers.push((s.name.clone(), name.clone()));
            services.followers.push(self.follow(&s.name, &name, job));
        }
        Ok(())
    }

    /// A thread sending a service's output to the job's service log until
    /// its container is removed.
    fn follow(&self, service: &str, container: &str, job: &JobSpec) -> JoinHandle<()> {
        let mut cmd = self.cli();
        cmd.args(["logs", "--follow", container]);
        let (sink, service) = (job.service_log.clone(), service.to_string());
        let masker = job.masker.clone();
        thread::spawn(move || {
            let _ = stream(
                cmd,
                &masker,
                &mut |line| sink.line(&service, line),
                &Stop::never(),
                &nothing,
            );
        })
    }

    /// Waits until every service is ready. `probe` is a container in the
    /// namespace with a shell (the job container), for the ports check.
    pub(super) fn wait_ready(
        &self,
        job: &JobSpec,
        probe: &str,
        log: &mut dyn FnMut(&str),
    ) -> Result<(), Error> {
        for s in &job.services {
            let name = container(&job.name, &s.name);
            let check = self.check_for(s, &name);
            let what = match &check {
                Check::Script(_) => "its ready script".to_string(),
                Check::Health => "its HEALTHCHECK".to_string(),
                Check::Ports(ports) => {
                    let ports: Vec<String> = ports.iter().map(u16::to_string).collect();
                    format!("port {}", ports.join(", "))
                }
                Check::Nothing => {
                    log(&format!(
                        "service {}: no ready script, HEALTHCHECK or ports: not waiting for it",
                        s.name
                    ));
                    continue;
                }
            };
            log(&format!("waiting for service {} ({what})", s.name));
            let start = Instant::now();
            loop {
                if let Some(code) = self.exited(&name) {
                    self.tail(s, &name, log);
                    return Err(Error::infra(format!(
                        "service {} exited with code {code} before it was ready",
                        s.name
                    )));
                }
                if self
                    .output(&["inspect", "--format", "{{.Id}}", &name])
                    .is_err()
                {
                    // Removed, such as by a cancel: it never gets ready.
                    return Err(Error::infra(format!(
                        "service {} was removed before it was ready",
                        s.name
                    )));
                }
                let ready = match &check {
                    Check::Script(script) => self.ready_script(
                        &name,
                        script,
                        s.ready_timeout.saturating_sub(start.elapsed()),
                    ),
                    Check::Health => {
                        let status = self
                            .output(&["inspect", "--format", "{{.State.Health.Status}}", &name])
                            .unwrap_or_default();
                        if status == "unhealthy" {
                            self.tail(s, &name, log);
                            return Err(Error::infra(format!(
                                "service {}: its HEALTHCHECK says it is unhealthy",
                                s.name
                            )));
                        }
                        status == "healthy"
                    }
                    Check::Ports(ports) => self
                        .listening(probe)
                        .is_some_and(|l| ports.iter().all(|p| l.contains(p))),
                    Check::Nothing => true,
                };
                if ready {
                    log(&format!(
                        "service {} is ready ({:.1}s)",
                        s.name,
                        start.elapsed().as_secs_f64()
                    ));
                    break;
                }
                if start.elapsed() >= s.ready_timeout {
                    self.tail(s, &name, log);
                    return Err(Error::infra(format!(
                        "service {} wasn't ready after {}s ({what})",
                        s.name,
                        s.ready_timeout.as_secs()
                    )));
                }
                thread::sleep(match check {
                    Check::Script(_) => Duration::from_secs(1),
                    _ => Duration::from_millis(250),
                });
            }
        }
        Ok(())
    }

    /// Runs a service's ready script once; false if it fails or is still
    /// running after `limit`, so a hanging script can't outlast the
    /// service's ready timeout.
    fn ready_script(&self, container: &str, script: &str, limit: Duration) -> bool {
        let child = self
            .cli()
            .args(["exec", container, "sh", "-c", script])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        let Ok(mut child) = child else { return false };
        let deadline = Instant::now() + limit;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return status.success(),
                Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(50)),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
            }
        }
    }

    fn check_for<'a>(&self, s: &'a ServiceSpec, name: &str) -> Check<'a> {
        if let Some(script) = &s.ready {
            return Check::Script(script);
        }
        let health = self
            .output(&[
                "inspect",
                "--format",
                "{{if .State.Health}}yes{{end}}",
                name,
            ])
            .unwrap_or_default();
        if health == "yes" {
            return Check::Health;
        }
        let mut ports = s.ports.clone();
        if ports.is_empty() {
            let exposed = self
                .output(&[
                    "image",
                    "inspect",
                    "--format",
                    "{{range $p, $_ := .Config.ExposedPorts}}{{$p}} {{end}}",
                    &s.image,
                ])
                .unwrap_or_default();
            ports = exposed
                .split_whitespace()
                .filter_map(|p| p.strip_suffix("/tcp"))
                .filter_map(|p| p.parse().ok())
                .collect();
        }
        if ports.is_empty() {
            Check::Nothing
        } else {
            Check::Ports(ports)
        }
    }

    /// The ports listening in `probe`'s network namespace, or `None` if it
    /// couldn't be read.
    fn listening(&self, probe: &str) -> Option<HashSet<u16>> {
        let out = self.output(&["exec", probe, "sh", "-c", LISTENING]).ok()?;
        Some(
            out.lines()
                .filter_map(|l| u16::from_str_radix(l.trim(), 16).ok())
                .collect(),
        )
    }

    /// The exit code of a service that has stopped.
    fn exited(&self, container: &str) -> Option<i32> {
        let state = self
            .output(&[
                "inspect",
                "--format",
                "{{.State.Running}} {{.State.ExitCode}}",
                container,
            ])
            .ok()?;
        match state.split_once(' ') {
            Some(("false", code)) => Some(code.parse().unwrap_or(-1)),
            _ => None,
        }
    }

    /// Logs a service's last lines, for an error about it.
    fn tail(&self, s: &ServiceSpec, container: &str, log: &mut dyn FnMut(&str)) {
        let out = self
            .cli()
            .args(["logs", "--tail", TAIL, container])
            .stdin(Stdio::null())
            .output();
        let Ok(out) = out else { return };
        let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
        text.push_str(&String::from_utf8_lossy(&out.stderr));
        if text.trim().is_empty() {
            log(&format!("service {} wrote nothing", s.name));
            return;
        }
        log(&format!("service {}, its last lines:", s.name));
        for line in text.lines() {
            log(&format!("  {}| {line}", s.name));
        }
    }

    /// Services of `services` that stopped and weren't reported yet.
    pub(super) fn service_exits(&self, services: &mut Services) -> Vec<ServiceExit> {
        let mut out = Vec::new();
        for (svc, name) in &services.containers {
            if services.reported.contains(svc) {
                continue;
            }
            if let Some(code) = self.exited(name) {
                services.reported.insert(svc.clone());
                out.push(ServiceExit {
                    name: svc.clone(),
                    code,
                });
            }
        }
        out
    }

    /// Removes the services of the job started as `job`, by their label.
    pub(super) fn remove_services_of(&self, job: &str) {
        let filter = format!("label={JOB_NAME_LABEL}={job}");
        if let Ok(ids) = self.output(&["ps", "--all", "--quiet", "--filter", &filter]) {
            let ids: Vec<&str> = ids.split_whitespace().collect();
            if !ids.is_empty() {
                let mut args = vec!["rm", "--force", "--volumes"];
                args.extend(ids);
                let _ = self.output(&args);
            }
        }
    }

    /// What the services run on, for step cache keys.
    pub(super) fn services_identity(job: &JobSpec, ids: &[String]) -> String {
        let mut out = String::new();
        for (s, id) in job.services.iter().zip(ids) {
            out.push_str(&format!(
                "service {} {id} env {:?} entrypoint {:?} command {:?}\n",
                s.name, s.env, s.entrypoint, s.command
            ));
        }
        out
    }
}
