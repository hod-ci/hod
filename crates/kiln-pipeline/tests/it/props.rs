//! Property tests of the compiler and tag versions (docs/design/testing.md,
//! section 3). The compiler runs CEL's checker, so case counts are lower.

use kiln_cel::Checker;
use kiln_pipeline::{compile, event::semver};
use proptest::prelude::*;

/// `default` cases, or `PROPTEST_CASES` (the nightly run raises it).
fn cases(default: u32) -> ProptestConfig {
    let n = std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(default);
    ProptestConfig::with_cases(n)
}

fn checker() -> Checker {
    Checker::new(kiln_proto::DESCRIPTOR_SET).expect("checker")
}

proptest! {
    /// Any `<prefix>v<x.y.z[-pre][+build]>` tag reads back as what made it.
    #[test]
    fn semver_tags_round_trip(
        prefix in "([a-z]{1,8}[/@])?",
        v in any::<bool>(),
        (major, minor, patch) in (0u32..1000, 0u32..1000, 0u32..1000),
        pre in "(-(alpha|beta|rc)\\.[1-9][0-9]{0,2})?",
        build in "(\\+[a-z0-9]{1,8})?",
    ) {
        let tag = format!("{prefix}{}{major}.{minor}.{patch}{pre}{build}", if v { "v" } else { "" });
        let s = semver(&tag).unwrap_or_else(|| panic!("{tag:?} isn't read as semver"));
        prop_assert_eq!(&s.prefix, &prefix);
        prop_assert_eq!((s.major, s.minor, s.patch), (i64::from(major), i64::from(minor), i64::from(patch)));
        prop_assert_eq!(s.prerelease, pre.trim_start_matches('-'));
        prop_assert_eq!(s.build, build.trim_start_matches('+'));
    }

    /// Anything else never panics.
    #[test]
    fn semver_never_panics(tag in ".{0,40}") {
        let _ = semver(&tag);
    }
}

proptest! {
    #![proptest_config(cases(48))]

    /// Whatever the text, compiling it gives a pipeline or diagnostics,
    /// never a panic.
    #[test]
    fn compiling_never_panics(src in "(version: 0\non: \\[push\\]\njobs:\n)?[ -~\n]{0,200}") {
        let _ = compile("p.yaml", &src, &mut checker());
    }

    /// Nor does YAML shaped like a pipeline with odd values in it.
    #[test]
    fn odd_values_in_a_pipeline_never_panic(
        key in "(image|needs|if|env|timeout|steps|matrix|cache|services|secrets|docker|runs-on)",
        value in "(\\[\\]|\\{\\}|null|-1|0|1e999|\"\\$\\{\\{ [a-z.]{0,12} \\}\\}\"|\\[\\{\\}\\]|true|'x')",
    ) {
        let src = format!("version: 0\non: [push]\njobs:\n  a:\n    {key}: {value}\n    steps: [{{run: x}}]\n");
        let _ = compile("p.yaml", &src, &mut checker());
    }

    /// A pipeline of jobs that need earlier ones compiles, and compiling it
    /// again gives the same IR, whatever order the jobs were written in.
    #[test]
    fn valid_pipelines_compile_the_same_way_in_any_order(
        n in 1usize..8,
        edges in prop::collection::vec((0usize..8, 0usize..8), 0..12),
        seed in any::<u64>(),
    ) {
        let mut needs: Vec<Vec<usize>> = vec![Vec::new(); n];
        for (a, b) in edges {
            let (a, b) = (a % n, b % n);
            if b < a && !needs[a].contains(&b) {
                needs[a].push(b);
            }
        }
        let job = |i: usize| {
            let needs: Vec<String> = needs[i].iter().map(|j| format!("j{j}")).collect();
            format!(
                "  j{i}:\n    needs: [{}]\n    image: alpine:3.22\n    steps: [{{run: echo {i}}}]\n",
                needs.join(", ")
            )
        };
        let mut order: Vec<usize> = (0..n).collect();
        // A shuffle from the seed: the same case shrinks the same way.
        let mut x = seed | 1;
        for i in (1..n).rev() {
            x ^= x << 13; x ^= x >> 7; x ^= x << 17;
            order.swap(i, usize::try_from(x % (i as u64 + 1)).unwrap());
        }
        let src = |order: &[usize]| {
            let jobs: String = order.iter().map(|&i| job(i)).collect();
            format!("version: 0\non: [push]\njobs:\n{jobs}")
        };
        let written = compile("p.yaml", &src(&order), &mut checker())
            .unwrap_or_else(|d| panic!("{d}"));
        let sorted: Vec<usize> = (0..n).collect();
        let in_order = compile("p.yaml", &src(&sorted), &mut checker())
            .unwrap_or_else(|d| panic!("{d}"));
        let names = |p: &kiln_pipeline::Pipeline| -> Vec<(String, Vec<String>)> {
            p.ir.jobs.iter().map(|j| (j.name.clone(), j.needs.clone())).collect()
        };
        prop_assert_eq!(names(&written), names(&in_order));
        prop_assert_eq!(written.ir.jobs.len(), n);
    }
}

proptest! {
    /// A cache path is checked, never panicked on, whatever its text.
    #[test]
    fn checking_a_cache_path_never_panics(p in "\\PC{0,24}") {
        let _ = kiln_pipeline::presets::check_path(&p);
        let _ = kiln_pipeline::presets::check_path(&format!("é{p}"));
        let _ = kiln_pipeline::presets::check_key_file(&format!("é{p}"));
    }
}
