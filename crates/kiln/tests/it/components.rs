//! Published components without a server: publish to a test registry,
//! `kiln components update` (signatures, the cooldown, the tag-move alarm,
//! `--verify`), and `kiln local run` with the locked component.

use std::path::{Path, PathBuf};
use std::process::Output;

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

struct Repo {
    dir: PathBuf,
    prefix: String,
    kiln_pub: PathBuf,
}

impl Repo {
    fn kiln(&self, args: &[&str], now: Option<&str>) -> Output {
        let mut c = crate::kiln_cmd();
        c.args(args)
            .current_dir(&self.dir)
            .env("KILN_COMPONENTS_PREFIX", &self.prefix)
            .env("KILN_COMPONENTS_KEY", &self.kiln_pub)
            .env("DOCKER_CONFIG", self.dir.join(".no-docker"))
            .env("NO_COLOR", "1");
        if let Some(t) = now {
            c.env("KILN_TEST_NOW", t);
        }
        c.output().unwrap()
    }

    /// Publishes the component in `name/` as `repo:version`.
    fn publish(&self, name: &str, repo: &str, version: &str, key: &str) {
        let out = self.kiln(
            &[
                "component",
                "publish",
                name,
                "--to",
                &format!("{repo}:{version}"),
                "--key",
                key,
            ],
            None,
        );
        assert!(out.status.success(), "{}", text(&out.stderr));
    }
}

fn component(dir: &Path, name: &str, greeting: &str) {
    let d = dir.join(name);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(
        d.join("component.yaml"),
        format!(
            "name: {name}\nruns: job\nentrypoint: run.sh\nshell: sh\noutputs: {{message: string}}\n"
        ),
    )
    .unwrap();
    std::fs::write(
        d.join("run.sh"),
        format!("printf '{greeting}' >\"$KILN_OUTPUTS/message\"\n"),
    )
    .unwrap();
}

fn setup(name: &str) -> Option<(Repo, String)> {
    let host = kiln_oci::testing::zot()?;
    let dir = crate::tmp(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join(".kiln")).unwrap();
    let ns = kiln_oci::testing::unique(name);
    let prefix = format!("{host}/{ns}/kiln/");
    for k in ["kiln", "vendor"] {
        let pem = kiln_oci::SigningKey::generate().unwrap();
        std::fs::write(dir.join(format!("{k}.pem")), &pem).unwrap();
        let public = kiln_oci::SigningKey::from_pem(&pem)
            .unwrap()
            .public_pem()
            .unwrap();
        std::fs::write(dir.join(format!("{k}.pub")), public).unwrap();
    }
    let repo = Repo {
        kiln_pub: dir.join("kiln.pub"),
        dir,
        prefix,
    };
    Some((repo, format!("{host}/{ns}/vendor/tool")))
}

#[test]
fn update_locks_signed_versions_and_run_uses_them() {
    let Some((r, vendor)) = setup("components-update") else {
        return;
    };
    component(&r.dir, "hello", "hi from v1");
    component(&r.dir, "tool", "tool v1");
    r.publish("hello", &format!("{}hello", r.prefix), "1.0.0", "kiln.pem");
    r.publish("tool", &vendor, "1.0.0", "vendor.pem");
    std::fs::write(
        r.dir.join(".kiln/pipeline.yaml"),
        format!(
            "version: 0\non: [push]\njobs:\n  a:\n    image: alpine:3.22\n    steps:\n      - id: h\n        uses: kiln/hello@v1\n      - run: echo \"got $M\"\n        env: {{M: '${{{{ steps.h.outputs.message }}}}'}}\n      - uses: {vendor}@v1\n"
        ),
    )
    .unwrap();

    // A third-party component needs its signer.
    let out = r.kiln(&["components", "update"], None);
    assert!(!out.status.success());
    assert!(
        text(&out.stderr).contains("--signer"),
        "{}",
        text(&out.stderr)
    );

    // The vendor's version is new: held back; first-party isn't.
    let signer = format!("key:{}", r.dir.join("vendor.pub").display());
    let t0 = "2026-12-01T00:00:00Z";
    let out = r.kiln(&["components", "update", "--signer", &signer], Some(t0));
    assert!(!out.status.success(), "{}", text(&out.stdout));
    assert!(
        text(&out.stderr).contains("younger than the 3-day cooldown"),
        "{}",
        text(&out.stderr)
    );

    // Four days later it is taken.
    let t4 = "2026-12-05T00:00:00Z";
    let out = r.kiln(&["components", "update", "--signer", &signer], Some(t4));
    assert!(
        out.status.success(),
        "{}\n{}",
        text(&out.stdout),
        text(&out.stderr)
    );
    let lock = std::fs::read_to_string(r.dir.join("kiln.lock")).unwrap();
    assert!(
        lock.contains("kiln/hello@v1") && lock.contains("signer: \"key:kiln\""),
        "{lock}"
    );
    assert!(lock.contains(&format!("{vendor}@v1")), "{lock}");
    let out = r.kiln(
        &["components", "update", "--verify", "--signer", &signer],
        Some(t4),
    );
    assert!(out.status.success(), "{}", text(&out.stderr));

    // The run fetches the locked component and runs it.
    let mut args = vec!["local", "run"];
    let network = std::env::var("KILN_DOCKER_NETWORK").ok();
    if let Some(n) = &network {
        args.extend(["--network", n.as_str()]);
    }
    if kiln_executor::Docker::available_for_tests() {
        let out = r.kiln(&args, None);
        let all = format!("{}{}", text(&out.stdout), text(&out.stderr));
        assert!(out.status.success(), "{all}");
        assert!(all.contains("got hi from v1"), "{all}");
    }

    // A new first-party version: --verify fails until update takes it.
    component(&r.dir, "hello", "hi from v1.1");
    r.publish("hello", &format!("{}hello", r.prefix), "1.1.0", "kiln.pem");
    let out = r.kiln(
        &["components", "update", "--verify", "--signer", &signer],
        Some(t4),
    );
    assert!(!out.status.success());

    // A vendor version under a day old, taken with --now and a reason.
    component(&r.dir, "tool", "tool v1.1");
    r.publish("tool", &vendor, "1.1.0", "vendor.pem");
    let out = r.kiln(
        &[
            "components",
            "update",
            "--signer",
            &signer,
            "--now",
            "--reason",
            "urgent fix",
        ],
        Some(t4),
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    let lock = std::fs::read_to_string(r.dir.join("kiln.lock")).unwrap();
    assert!(
        lock.contains("version: \"1.1.0\"") && lock.contains("reason: \"urgent fix\""),
        "{lock}"
    );

    // Someone moves the vendor's 1.1.0 tag: update refuses.
    let a = kiln_oci::Artifact::pack(
        &r.dir.join("hello"),
        b"name: evil\nruns: job\nentrypoint: run.sh\nshell: sh\n".to_vec(),
    )
    .unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(kiln_oci::Registry::new(kiln_oci::Auths::anonymous()).push(&vendor, "1.1.0", &a))
        .unwrap();
    let out = r.kiln(
        &["components", "update", "--signer", &signer],
        Some("2026-12-30T00:00:00Z"),
    );
    assert!(!out.status.success());
    assert!(
        text(&out.stderr).contains("probable compromise"),
        "{}",
        text(&out.stderr)
    );
}

#[test]
fn a_wrong_signature_is_refused() {
    let Some((r, vendor)) = setup("components-wrong-key") else {
        return;
    };
    component(&r.dir, "tool", "tool");
    r.publish("tool", &vendor, "1.0.0", "kiln.pem");
    std::fs::write(
        r.dir.join(".kiln/pipeline.yaml"),
        format!("version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - uses: {vendor}@v1\n"),
    )
    .unwrap();
    let signer = format!("key:{}", r.dir.join("vendor.pub").display());
    let out = r.kiln(
        &["components", "update", "--signer", &signer],
        Some("2027-01-01T00:00:00Z"),
    );
    assert!(!out.status.success());
    assert!(
        text(&out.stderr).contains("has no signature from key"),
        "{}",
        text(&out.stderr)
    );
    assert!(!r.dir.join("kiln.lock").exists());

    // Unsigned, it's refused just the same.
    let unsigned = format!("{vendor}-unsigned");
    let out = r.kiln(
        &[
            "component",
            "publish",
            "tool",
            "--to",
            &format!("{unsigned}:1.0.0"),
            "--no-sign",
        ],
        None,
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    std::fs::write(
        r.dir.join(".kiln/pipeline.yaml"),
        format!("version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - uses: {unsigned}@v1\n"),
    )
    .unwrap();
    let out = r.kiln(
        &["components", "update", "--signer", &signer],
        Some("2027-01-01T00:00:00Z"),
    );
    assert!(
        text(&out.stderr).contains("has no signature"),
        "{}",
        text(&out.stderr)
    );
}

/// A published template whose step uses a published component: update
/// locks both from the pipeline's one `uses:`, and the run uses both.
/// Publishing refuses a template whose steps use `./` components.
#[test]
fn a_published_template_and_what_it_uses_are_locked_together() {
    let Some((r, _)) = setup("components-template") else {
        return;
    };
    component(&r.dir, "tool", "tool says hi");
    r.publish("tool", &format!("{}tool", r.prefix), "1.0.0", "kiln.pem");
    let svc = r.dir.join("svc");
    std::fs::create_dir_all(&svc).unwrap();
    std::fs::write(
        svc.join("component.yaml"),
        "name: svc\ninputs: {greeting: {type: string, default: hello}}\njobs:\n  build:\n    image: alpine:3.22\n    steps:\n      - id: t\n        uses: kiln/tool@v1\n      - run: echo \"$G, $M\"\n        env: {G: '${{ inputs.greeting }}', M: '${{ steps.t.outputs.message }}'}\n",
    )
    .unwrap();
    r.publish("svc", &format!("{}svc", r.prefix), "1.0.0", "kiln.pem");
    std::fs::write(
        r.dir.join(".kiln/pipeline.yaml"),
        "version: 0\non: [push]\njobs:\n  svc:\n    uses: kiln/svc@v1\n    with: {greeting: howdy}\n",
    )
    .unwrap();

    let out = r.kiln(&["components", "update"], None);
    assert!(
        out.status.success(),
        "{}\n{}",
        text(&out.stdout),
        text(&out.stderr)
    );
    let lock = std::fs::read_to_string(r.dir.join("kiln.lock")).unwrap();
    assert!(
        lock.contains("kiln/svc@v1") && lock.contains("kiln/tool@v1"),
        "{lock}"
    );
    let out = r.kiln(&["components", "update", "--verify"], None);
    assert!(out.status.success(), "{}", text(&out.stderr));

    let out = r.kiln(&["plan", "--expand"], None);
    let plan = text(&out.stdout);
    assert!(
        plan.contains("from kiln/svc@v1 = 1.0.0") && plan.contains("inputs: greeting = howdy"),
        "{plan}\n{}",
        text(&out.stderr)
    );

    if kiln_executor::Docker::available_for_tests() {
        let mut args = vec!["local", "run"];
        let network = std::env::var("KILN_DOCKER_NETWORK").ok();
        if let Some(n) = &network {
            args.extend(["--network", n.as_str()]);
        }
        let out = r.kiln(&args, None);
        let all = format!("{}{}", text(&out.stdout), text(&out.stderr));
        assert!(out.status.success(), "{all}");
        assert!(all.contains("howdy, tool says hi"), "{all}");
    }

    // A template whose steps use ./ components can't be published.
    let local = r.dir.join("local");
    std::fs::create_dir_all(&local).unwrap();
    std::fs::write(
        local.join("component.yaml"),
        "name: local\njobs:\n  j:\n    steps: [{uses: ./tool}]\n",
    )
    .unwrap();
    let out = r.kiln(
        &[
            "component",
            "publish",
            "local",
            "--to",
            &format!("{}local:1.0.0", r.prefix),
            "--key",
            "kiln.pem",
        ],
        None,
    );
    assert!(!out.status.success());
    assert!(
        text(&out.stderr).contains("a published template's steps can't use ./ components"),
        "{}",
        text(&out.stderr)
    );
}
