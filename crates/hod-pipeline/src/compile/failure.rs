//! Concurrency groups, timeouts, `retry:` and `allow_failure` (pipeline-format.md,
//! sections 12 and 13).

use buffa::MessageField;
use hod_proto::hod::v1 as ir;
use yaml_rust2::scanner::TScalarStyle;

use super::names::{did_you_mean, one_of};
use super::{CONCURRENCY_KEYS, Compiler, MAX_RETRIES, MatrixKeys, RETRY_KEYS, Scope};
use crate::yaml::{Kind, Node};

/// A duration such as `1h30m` in milliseconds: numbers with units `d`,
/// `h`, `m` and `s`, each at most once, largest first. `None` if it isn't
/// one.
pub fn parse_duration(s: &str) -> Option<u64> {
    let units = [
        ('d', 86_400_000u64),
        ('h', 3_600_000),
        ('m', 60_000),
        ('s', 1000),
    ];
    let mut rest = s.trim();
    let mut next = 0;
    let mut total = 0u64;
    if rest.is_empty() {
        return None;
    }
    while !rest.is_empty() {
        let digits = rest
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rest.len());
        if digits == 0 {
            return None;
        }
        let n: u64 = rest[..digits].parse().ok()?;
        let unit = rest[digits..].chars().next()?;
        let i = units[next..].iter().position(|(u, _)| *u == unit)? + next;
        total = total.checked_add(n.checked_mul(units[i].1)?)?;
        next = i + 1;
        rest = &rest[digits + 1..];
    }
    Some(total)
}

impl Compiler<'_> {
    /// A `concurrency:` mapping: `group` (a template) and `policy`. The
    /// pipeline's group can't read `matrix.*`, and only the pipeline can
    /// use `policy: allow`, which needs no group.
    pub(super) fn concurrency(
        &mut self,
        n: &Node,
        what: &str,
        keys: Option<&MatrixKeys>,
        top: bool,
    ) -> Option<ir::Concurrency> {
        use ir::ConcurrencyPolicy as P;
        if !matches!(n.kind, Kind::Map(_)) {
            self.diags.add(
                n.pos,
                format!("{what} must be a mapping with group and policy"),
            );
            return None;
        }
        let entries = self.mapping(n, what);
        self.check_keys(&entries, CONCURRENCY_KEYS, &[], what);
        let mut c = ir::Concurrency::default();
        let mut policy = P::CONCURRENCY_POLICY_BUFFER_ALL;
        let mut ok = true;
        if let Some(e) = entries.iter().find(|e| e.key == "policy") {
            let w = format!("{what}: policy");
            match self.scalar(&e.value, &w).as_deref() {
                Some("buffer_all") => policy = P::CONCURRENCY_POLICY_BUFFER_ALL,
                Some("buffer_one") => policy = P::CONCURRENCY_POLICY_BUFFER_ONE,
                Some("skip") => policy = P::CONCURRENCY_POLICY_SKIP,
                Some("cancel_other") => policy = P::CONCURRENCY_POLICY_CANCEL_OTHER,
                Some("allow") if top => policy = P::CONCURRENCY_POLICY_ALLOW,
                Some("allow") => {
                    self.diags.add(
                        e.value.pos,
                        format!("{w}: allow only applies to the pipeline's concurrency; leave concurrency out to run the job in parallel"),
                    );
                    ok = false;
                }
                Some(other) => {
                    let hint = did_you_mean(other, super::keys::CONCURRENCY_POLICIES);
                    self.diags.add(
                        e.value.pos,
                        format!(
                            "{w}: unknown policy {other:?}{hint}; use {}",
                            one_of(super::keys::CONCURRENCY_POLICIES)
                        ),
                    );
                    ok = false;
                }
                None => ok = false,
            }
        }
        let allow = policy == P::CONCURRENCY_POLICY_ALLOW;
        match entries.iter().find(|e| e.key == "group") {
            Some(e) if allow => {
                self.diags
                    .add(e.key_pos, format!("{what}: policy allow takes no group"));
                ok = false;
            }
            Some(e) => {
                let w = format!("{what}: group");
                match self.template(&e.value, w.clone(), Scope::Group(keys)) {
                    Some(t) if t.parts.is_empty() => {
                        self.diags
                            .add(e.value.pos, format!("{w} must not be empty"));
                        ok = false;
                    }
                    Some(t) => c.group = MessageField::some(t),
                    None => ok = false,
                }
            }
            None if allow => {}
            None => {
                self.diags
                    .add(n.pos, format!("{what}: missing required key \"group\""));
                ok = false;
            }
        }
        c.policy = policy.into();
        ok.then_some(c)
    }

    /// A duration such as `90s`, `30m` or `1h30m` (units `d`, `h`, `m`
    /// and `s`, largest first), of at least a second, in milliseconds.
    pub(super) fn duration(&mut self, n: &Node, what: &str) -> Option<u64> {
        let text = self.scalar(n, what)?;
        match parse_duration(&text) {
            Some(ms) if ms >= 1000 => Some(ms),
            Some(_) => {
                self.diags.add(n.pos, format!("{what} must be at least 1s"));
                None
            }
            None => {
                self.diags.add(
                    n.pos,
                    format!("{what}: {text:?} is not a duration; write it like 90s, 30m or 1h30m"),
                );
                None
            }
        }
    }

    /// A list of exit codes, from 1 to 255: one, or a list.
    pub(super) fn exit_codes(&mut self, n: &Node, what: &str) -> Vec<i32> {
        let items = match &n.kind {
            Kind::Seq(items) if !items.is_empty() => items.clone(),
            Kind::Seq(_) => {
                self.diags
                    .add(n.pos, format!("{what} needs at least one exit code"));
                return Vec::new();
            }
            _ => vec![n.clone()],
        };
        let mut out = Vec::new();
        for item in &items {
            let code = match &item.kind {
                Kind::Scalar(s) if s.style == TScalarStyle::Plain => s.value.parse::<i32>().ok(),
                _ => None,
            };
            match code {
                Some(c @ 1..=255) => out.push(c),
                _ => self.diags.add(
                    item.pos,
                    format!("{what}: exit codes are whole numbers from 1 to 255"),
                ),
            }
        }
        out
    }

    /// `allow_failure:`: `true` (every failure), `false`, or
    /// `{exit_codes: [...]}` (failures with those exit codes).
    pub(super) fn allow_failure(&mut self, n: &Node, what: &str) -> Option<ir::AllowFailure> {
        if let Kind::Map(_) = &n.kind {
            let entries = self.mapping(n, what);
            self.check_keys(&entries, super::keys::ALLOW_FAILURE_KEYS, &[], what);
            let Some(e) = entries.iter().find(|e| e.key == "exit_codes") else {
                self.diags.add(
                    n.pos,
                    format!(
                        "{what}: missing required key \"exit_codes\" (or write allow_failure: true)"
                    ),
                );
                return None;
            };
            let codes = self.exit_codes(&e.value, &format!("{what}: exit_codes"));
            return (!codes.is_empty()).then(|| ir::AllowFailure {
                exit_codes: codes,
                ..Default::default()
            });
        }
        let any = self.boolean(n, &format!("{what} (or {{exit_codes: [...]}})"))?;
        any.then(|| ir::AllowFailure {
            any: true,
            ..Default::default()
        })
    }

    /// `retry:`: a number of attempts (`retry: 2`, one rule matching every
    /// failure), or a list of rules `{when, exit_codes, max}`.
    pub(super) fn retry(&mut self, n: &Node, what: &str) -> Vec<ir::RetryRule> {
        let max = |c: &mut Self, n: &Node, what: &str| -> Option<u32> {
            let v = c.count(n, what)?;
            if v > MAX_RETRIES {
                c.diags
                    .add(n.pos, format!("{what} is at most {MAX_RETRIES}"));
                return None;
            }
            Some(v)
        };
        let items = match &n.kind {
            Kind::Seq(items) if !items.is_empty() => items.clone(),
            Kind::Scalar(_) => {
                return max(self, n, what)
                    .map(|m| {
                        vec![ir::RetryRule {
                            max: m,
                            ..Default::default()
                        }]
                    })
                    .unwrap_or_default();
            }
            _ => {
                self.diags.add(
                    n.pos,
                    format!("{what} must be a number of attempts, or a list of rules {{when, exit_codes, max}}"),
                );
                return Vec::new();
            }
        };
        let mut rules = Vec::new();
        for (i, item) in items.iter().enumerate() {
            let rwhat = format!("{what}: rule {}", i + 1);
            if !matches!(item.kind, Kind::Map(_)) {
                self.diags.add(
                    item.pos,
                    format!("{rwhat} must be a mapping with when, exit_codes and max"),
                );
                continue;
            }
            let entries = self.mapping(item, &rwhat);
            self.check_keys(&entries, RETRY_KEYS, &[], &rwhat);
            let mut rule = ir::RetryRule {
                max: 2,
                ..Default::default()
            };
            for e in &entries {
                match e.key.as_str() {
                    "max" => rule.max = max(self, &e.value, &format!("{rwhat}: max")).unwrap_or(2),
                    "exit_codes" => {
                        rule.exit_codes = self.exit_codes(&e.value, &format!("{rwhat}: exit_codes"))
                    }
                    "when" => {
                        use ir::RetryWhen as W;
                        for w in self.string_list(&e.value, &format!("{rwhat}: when")) {
                            let when = match w.as_str() {
                                "failure" => W::RETRY_WHEN_FAILURE,
                                "timeout" => W::RETRY_WHEN_TIMEOUT,
                                "error" => W::RETRY_WHEN_ERROR,
                                "oom" => W::RETRY_WHEN_OOM,
                                other => {
                                    self.diags.add(
                                        e.value.pos,
                                        format!(
                                            "{rwhat}: when: unknown {other:?}; use {}",
                                            one_of(super::keys::RETRY_WHEN)
                                        ),
                                    );
                                    continue;
                                }
                            };
                            rule.when.push(when.into());
                        }
                    }
                    _ => {}
                }
            }
            // Exit codes come from failed steps, so a rule with them can
            // only match failures, out of memory or not.
            let failures = [
                ir::RetryWhen::RETRY_WHEN_FAILURE,
                ir::RetryWhen::RETRY_WHEN_OOM,
            ];
            if !rule.exit_codes.is_empty()
                && !rule.when.is_empty()
                && !failures.iter().any(|w| rule.when.contains(&(*w).into()))
            {
                self.diags.add(
                    item.pos,
                    format!(
                        "{rwhat}: exit_codes only match failures, so when must include failure or oom"
                    ),
                );
            }
            rules.push(rule);
        }
        rules
    }

    /// A whole number of at least 1.
    pub(super) fn count(&mut self, n: &Node, what: &str) -> Option<u32> {
        if let Kind::Scalar(s) = &n.kind
            && s.style == TScalarStyle::Plain
            && let Ok(v) = s.value.parse::<u32>()
            && v >= 1
        {
            return Some(v);
        }
        if !matches!(n.kind, Kind::Alias) && !n.is_null() {
            self.diags.add(
                n.pos,
                format!("{what} must be a whole number of at least 1"),
            );
            return None;
        }
        self.scalar(n, what);
        None
    }
}
