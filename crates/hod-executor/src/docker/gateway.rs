//! A job's gateway guard (design/components.md, section 10).
//!
//! The job's namespace owner (the job container, or the dind sidecar with
//! `docker: true`) sits on an `--internal` network of the job's own, whose
//! bridge has no address on this machine. The guard is on that network and
//! on the outgoing one, with `NET_ADMIN` in its own namespace only, and is
//! the owner's default route and DNS. Nothing in the job can reach the
//! guard's rules, not even a privileged container started through dind:
//! that is why it isn't in the job's namespace.

use std::process::Stdio;
use std::time::{Duration, Instant};

use super::{Docker, job_labels, services};
use crate::{Error, GUARD, GuardSpec, JobSpec};

/// How long a guard may take to be ready.
const GUARD_START: Duration = Duration::from_secs(60);

/// A started gateway, removed with the job.
#[derive(Debug)]
pub(super) struct Gateway {
    /// The guard's container.
    pub guard: String,
    /// The job's internal network.
    pub internal: String,
    /// The outgoing network, when the job made it.
    pub outgoing: Option<String>,
    /// The guard's address on the internal network: the owner's route and
    /// DNS.
    pub ip: String,
    /// Its image and entrypoint, for the route helper.
    image: String,
    entrypoint: String,
    /// It stopped, and that was reported.
    pub reported: bool,
}

impl Docker {
    /// The names a job's gateway uses, for removing leftovers.
    pub(super) fn gateway_names(job: &str) -> [String; 3] {
        [
            format!("{job}-guard"),
            format!("{job}-int"),
            format!("{job}-out"),
        ]
    }

    /// Starts the job's gateway guard and waits until it's ready. On an
    /// error, what was made is in `slot` for the caller to remove.
    pub(super) fn start_gateway(
        &self,
        job: &JobSpec,
        g: &GuardSpec,
        slot: &mut Option<Gateway>,
        log: &mut dyn FnMut(&str),
    ) -> Result<(), Error> {
        let [guard, internal, out] = Docker::gateway_names(&job.name);
        let mut create = vec!["network".to_string(), "create".into(), "--internal".into()];
        // No address on this machine: the job can't reach it through its
        // own bridge.
        create.extend([
            "--opt".into(),
            "com.docker.network.bridge.inhibit_ipv4=true".into(),
        ]);
        create.extend(job_labels());
        create.push(internal.clone());
        self.output(&create)
            .map_err(|e| e.context("creating the job's internal network"))?;
        let gw = slot.insert(Gateway {
            guard: guard.clone(),
            internal: internal.clone(),
            outgoing: None,
            ip: String::new(),
            image: g.image.clone(),
            entrypoint: g.entrypoint.clone(),
            reported: false,
        });
        // The guard needs a network that goes somewhere: the runner's,
        // unless that is the host's, which a container can't share with
        // another network.
        let outgoing = match self.network.as_deref() {
            Some(n) if n != "host" => n.to_string(),
            _ => {
                let mut create = vec!["network".to_string(), "create".into()];
                create.extend(job_labels());
                create.push(out.clone());
                gw.outgoing = Some(out.clone());
                self.output(&create)
                    .map_err(|e| e.context("creating the guard's outgoing network"))?;
                out
            }
        };
        let subnet = self
            .output(&[
                "network",
                "inspect",
                "--format",
                "{{(index .IPAM.Config 0).Subnet}}",
                &internal,
            ])
            .map_err(|e| e.context("reading the job's internal network"))?;

        log(&format!("starting the job's gateway guard ({})", g.origin));
        let mut args: Vec<String> = vec!["create".into(), "--name".into(), guard.clone()];
        args.extend(job_labels());
        args.extend([
            "--label".into(),
            format!("{}={}", services::JOB_NAME_LABEL, job.name),
            "--network".into(),
            outgoing,
            "--cap-add".into(),
            "NET_ADMIN".into(),
            "--sysctl".into(),
            "net.ipv4.ip_forward=1".into(),
            "--volume".into(),
            format!("{}:{GUARD}", g.dir.display()),
            "--env".into(),
            format!("HOD_GUARD_INTERNAL={subnet}"),
        ]);
        for (k, v) in &g.env {
            args.extend(["--env".into(), format!("{k}={v}")]);
        }
        if !g.entrypoint.is_empty() {
            args.extend(["--entrypoint".into(), g.entrypoint.clone()]);
        }
        args.push(g.image.clone());
        self.output(&args)
            .map_err(|e| e.context(format!("creating the guard from {}", g.image)))?;
        self.output(&["network", "connect", &internal, &guard])
            .map_err(|e| e.context("connecting the guard to the job's network"))?;
        self.output(&["start", &guard])
            .map_err(|e| e.context("starting the guard"))?;
        gw.ip = self
            .output(&[
                "inspect",
                "--format",
                &format!("{{{{(index .NetworkSettings.Networks \"{internal}\").IPAddress}}}}"),
                &guard,
            ])
            .map_err(|e| e.context("reading the guard's address"))?;
        let deadline = Instant::now() + GUARD_START;
        let started = Instant::now();
        while !g.dir.join("ready").exists() {
            if !self.running(&guard) || Instant::now() >= deadline {
                return Err(Error::infra(format!(
                    "the guard {} didn't get ready, so the job can't start: {}",
                    g.origin,
                    self.last_lines(&guard, 20)
                )));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        log(&format!(
            "the guard is ready ({:.1}s); the job's only way out is {}",
            started.elapsed().as_secs_f64(),
            gw.ip
        ));
        Ok(())
    }

    /// Points `owner`'s default route at the guard: the guard's image, run
    /// once more in the owner's namespace with `NET_ADMIN`
    /// (`HOD_GUARD_PHASE=route`). The job's own image needs nothing.
    pub(super) fn route_through(&self, owner: &str, gw: &Gateway) -> Result<(), Error> {
        let mut args: Vec<String> = vec!["run".into(), "--rm".into()];
        args.extend(job_labels());
        args.extend([
            "--network".into(),
            format!("container:{owner}"),
            "--cap-add".into(),
            "NET_ADMIN".into(),
            "--env".into(),
            "HOD_GUARD_PHASE=route".into(),
            "--env".into(),
            format!("HOD_GUARD_GATEWAY={}", gw.ip),
        ]);
        if !gw.entrypoint.is_empty() {
            args.extend(["--entrypoint".into(), gw.entrypoint.clone()]);
        }
        args.push(gw.image.clone());
        self.output(&args)
            .map_err(|e| e.context("routing the job through its guard"))?;
        // Straight to the guard, not through Docker's own resolver, which
        // doesn't forward from an internal network. Containers that join
        // the namespace share this file.
        self.output(&[
            "exec",
            "--user",
            "0",
            owner,
            "sh",
            "-c",
            &format!("printf 'nameserver {}\\n' >/etc/resolv.conf", gw.ip),
        ])
        .map(|_| ())
        .map_err(|e| e.context("pointing the job's DNS at its guard"))
    }

    /// Removes the guard, then the networks.
    pub(super) fn remove_gateway(&self, gw: Gateway) {
        // Stopped first, so it can finish its report.
        let _ = self.output(&["stop", "--time", "5", &gw.guard]);
        let _ = self.output(&["rm", "--force", "--volumes", &gw.guard]);
        let _ = self.output(&["network", "rm", &gw.internal]);
        if let Some(out) = gw.outgoing {
            let _ = self.output(&["network", "rm", &out]);
        }
    }

    /// Why the guard stopped, once.
    pub(super) fn gateway_exited(&self, gw: &mut Gateway) -> Option<String> {
        if gw.reported || self.running(&gw.guard) {
            return None;
        }
        gw.reported = true;
        Some(format!(
            "the guard stopped during the job, so the job has no way out: {}",
            self.last_lines(&gw.guard, 20)
        ))
    }

    /// Whether `container` is running.
    pub(super) fn running(&self, container: &str) -> bool {
        self.output(&["inspect", "--format", "{{.State.Running}}", container])
            .is_ok_and(|r| r == "true")
    }

    /// A container's last `n` lines of output, on one line.
    pub(super) fn last_lines(&self, container: &str, n: usize) -> String {
        self.cli()
            .args(["logs", "--tail", &n.to_string(), container])
            .stdin(Stdio::null())
            .output()
            .map(|o| {
                let mut s = String::from_utf8_lossy(&o.stdout).into_owned();
                s.push_str(&String::from_utf8_lossy(&o.stderr));
                s.trim().replace('\n', "; ")
            })
            .unwrap_or_default()
    }
}
