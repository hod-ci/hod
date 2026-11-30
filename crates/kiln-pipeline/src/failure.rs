//! Failure handling (docs/design/pipeline-format.md, section 13): which
//! `retry:` rule runs a job again, and which failures `allow_failure:`
//! allows. `kiln local run` and the server decide with these, so they agree.

use crate::ir;

/// How a job or step that didn't succeed ended, as the rules see it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    /// The pipeline's fault (`failure`): with the exit code of the step
    /// that failed, if a step's script did.
    Failure(Option<i32>),
    /// It ran out of time (`timed_out`).
    TimedOut,
    /// Kiln's or the infrastructure's fault (`error`).
    Error,
}

impl Cause {
    fn exit_code(self) -> Option<i32> {
        match self {
            Cause::Failure(code) => code,
            _ => None,
        }
    }
}

/// Whether `rule` matches `cause`: its `when` (all three when empty), and
/// its exit codes, which only failed steps have.
pub fn matches(rule: &ir::RetryRule, cause: Cause) -> bool {
    use ir::RetryWhen as W;
    let when = |w: W| rule.when.contains(&buffa::EnumValue::Known(w));
    let kind = match cause {
        Cause::Failure(_) => W::RETRY_WHEN_FAILURE,
        Cause::TimedOut => W::RETRY_WHEN_TIMEOUT,
        Cause::Error => W::RETRY_WHEN_ERROR,
    };
    if !rule.exit_codes.is_empty() {
        return cause
            .exit_code()
            .is_some_and(|c| rule.exit_codes.contains(&c))
            && (rule.when.is_empty() || when(W::RETRY_WHEN_FAILURE));
    }
    rule.when.is_empty() || when(kind)
}

/// The rule that runs a job again after `cause`: the first that matches
/// and has attempts left. `used[i]` is how many attempts rule `i` has
/// already added in this run attempt (missing entries count as 0).
pub fn retry_rule(rules: &[ir::RetryRule], cause: Cause, used: &[u32]) -> Option<usize> {
    rules
        .iter()
        .enumerate()
        .position(|(i, r)| matches(r, cause) && used.get(i).copied().unwrap_or(0) < r.max)
}

/// Whether `allow` allows `cause`: `true` allows every failure, timeout and
/// error; exit codes only failures of a step with one of them.
pub fn allowed(allow: Option<&ir::AllowFailure>, cause: Cause) -> bool {
    let Some(a) = allow else { return false };
    a.any || cause.exit_code().is_some_and(|c| a.exit_codes.contains(&c))
}

/// `ms` for people: `1h30m`, `90s`, `2d`.
pub fn duration_text(ms: u64) -> String {
    let mut secs = ms / 1000;
    if secs == 0 {
        return format!("{ms}ms");
    }
    let mut out = String::new();
    for (unit, size) in [("d", 86_400), ("h", 3600), ("m", 60), ("s", 1)] {
        if secs >= size {
            out.push_str(&format!("{}{unit}", secs / size));
            secs %= size;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ir::RetryWhen as W;

    fn rule(when: &[W], exit_codes: &[i32], max: u32) -> ir::RetryRule {
        ir::RetryRule {
            when: when.iter().map(|w| (*w).into()).collect(),
            exit_codes: exit_codes.to_vec(),
            max,
            ..Default::default()
        }
    }

    #[test]
    fn the_first_matching_rule_with_attempts_left_wins() {
        let rules = [
            rule(&[], &[137], 1),
            rule(&[W::RETRY_WHEN_TIMEOUT], &[], 1),
            rule(&[], &[], 2),
        ];
        assert_eq!(retry_rule(&rules, Cause::Failure(Some(137)), &[]), Some(0));
        assert_eq!(retry_rule(&rules, Cause::Failure(Some(137)), &[1]), Some(2));
        assert_eq!(retry_rule(&rules, Cause::TimedOut, &[]), Some(1));
        assert_eq!(retry_rule(&rules, Cause::TimedOut, &[0, 1]), Some(2));
        assert_eq!(retry_rule(&rules, Cause::Error, &[0, 0, 2]), None);
        assert_eq!(retry_rule(&rules, Cause::Failure(Some(1)), &[]), Some(2));
    }

    #[test]
    fn when_and_exit_codes_narrow_a_rule() {
        let failures = rule(&[W::RETRY_WHEN_FAILURE], &[], 2);
        assert!(matches(&failures, Cause::Failure(None)));
        assert!(!matches(&failures, Cause::Error));
        let codes = rule(&[], &[2], 2);
        assert!(!matches(&codes, Cause::Failure(None)), "no step failed");
        assert!(!matches(&codes, Cause::TimedOut));
        let errors = rule(&[W::RETRY_WHEN_ERROR, W::RETRY_WHEN_TIMEOUT], &[], 2);
        assert!(matches(&errors, Cause::Error) && matches(&errors, Cause::TimedOut));
        assert!(!matches(&errors, Cause::Failure(Some(1))));
    }

    #[test]
    fn allow_failure_true_allows_everything_and_codes_only_those() {
        let any = ir::AllowFailure {
            any: true,
            ..Default::default()
        };
        assert!(allowed(Some(&any), Cause::TimedOut));
        assert!(allowed(Some(&any), Cause::Error));
        let codes = ir::AllowFailure {
            exit_codes: vec![1],
            ..Default::default()
        };
        assert!(allowed(Some(&codes), Cause::Failure(Some(1))));
        assert!(!allowed(Some(&codes), Cause::Failure(Some(2))));
        assert!(!allowed(Some(&codes), Cause::TimedOut));
        assert!(!allowed(None, Cause::Failure(Some(1))));
    }

    #[test]
    fn durations_read_like_they_are_written() {
        assert_eq!(duration_text(90_000), "1m30s");
        assert_eq!(duration_text(6 * 3_600_000), "6h");
        assert_eq!(duration_text(86_400_000 + 60_000), "1d1m");
        assert_eq!(crate::parse_duration("1h30m"), Some(5_400_000));
        assert_eq!(crate::parse_duration("90s"), Some(90_000));
        assert_eq!(crate::parse_duration("30m1h"), None, "largest first");
        assert_eq!(crate::parse_duration("30"), None, "a unit is needed");
        assert_eq!(crate::parse_duration("1h 30m"), None);
    }
}
