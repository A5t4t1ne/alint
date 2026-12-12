//! Which ansible-lint release alint's findings match.
//!
//! ansible-lint's rules change between releases: checks are added,
//! exemptions grow, what a rule looks at moves. A project linted in CI by
//! an older ansible-lint wants alint to check what that release checks,
//! not what the newest one would. So alint carries the differences
//! itself, as a few branches on [`Upstream`] in the rules they concern,
//! and picks the release in this order (see [`select`]):
//!
//! 1. `--ansible-lint-version` on the command line;
//! 2. the `ALINT_ANSIBLE_LINT_VERSION` environment variable;
//! 3. the ansible-lint installed where alint already looks for
//!    ansible-core, read from its package metadata, without running it;
//! 4. otherwise the latest.
//!
//! Four behaviours exist, each the last release of its line: 6.22.2,
//! 24.12.2, 25.12.2, and the latest (26.x). A version in between is
//! matched as the next one up — 6.13 as 6.22.2, 24.6 as 24.12.2, 26.4
//! as the latest — and the rules branch on the release that changed them
//! (`upstream < Upstream::V25`: before 25.x). `tests/corpus/versions.txt`
//! traces each difference to its upstream commit.
//!
//! What is reproduced is the rules — which run, and what each checks —
//! not where upstream gives up. ansible-lint 6.x lints nothing else once
//! one file in the project fails its syntax check; alint lints the rest
//! regardless, as it does for the latest.

use std::path::Path;

/// The ansible-lint behaviour alint reproduces, oldest first: they are
/// ordered, so that a rule can ask whether the release came before the
/// one that changed it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Upstream {
    /// ansible-lint 6.x, as of 6.22.2.
    V6,
    /// ansible-lint 24.x, as of 24.12.2.
    V24,
    /// ansible-lint 25.x, as of 25.12.2.
    V25,
    /// ansible-lint 26.x and later, as of 26.11.0.
    #[default]
    Latest,
}

/// Where the choice of [`Upstream`] came from, for the run's summary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// `--ansible-lint-version`.
    Flag,
    /// `ALINT_ANSIBLE_LINT_VERSION`.
    Environment,
    /// The installed ansible-lint, with its version.
    Installed(String),
    /// Nothing said otherwise.
    Default,
}

/// The environment variable that selects the release.
pub const ENV_VAR: &str = "ALINT_ANSIBLE_LINT_VERSION";

impl Upstream {
    /// The behaviour for an ansible-lint version as written: `6`,
    /// `6.22`, `v6.22.2`, `26.4.0`, or `latest`. A version without a
    /// behaviour of its own gets the next one up: the first whose release
    /// is not older (a missing part counts as 0, so `24` is 24.12.2's),
    /// and anything after 25.12.2 the latest.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if text.eq_ignore_ascii_case("latest") {
            return Some(Upstream::Latest);
        }
        let digits = text.strip_prefix(['v', 'V']).unwrap_or(text);
        let mut parts = [0u32; 3];
        for (index, part) in digits.split('.').enumerate() {
            if index == parts.len() || part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit())
            {
                return None;
            }
            parts[index] = part.parse().ok()?;
        }
        Some(
            Upstream::ALL
                .into_iter()
                .find(|upstream| upstream.release().is_some_and(|release| parts <= release))
                .unwrap_or(Upstream::Latest),
        )
    }

    /// The release this behaviour is the last of, which every version
    /// up to it is matched as; `None` for the latest, which has no end.
    fn release(self) -> Option<[u32; 3]> {
        match self {
            Upstream::V6 => Some([6, 22, 2]),
            Upstream::V24 => Some([24, 12, 2]),
            Upstream::V25 => Some([25, 12, 2]),
            Upstream::Latest => None,
        }
    }

    /// How a summary names the release: what is reproduced, not every
    /// release it stands for.
    pub fn label(self) -> &'static str {
        match self {
            Upstream::V6 => "6.22",
            Upstream::V24 => "24.12",
            Upstream::V25 => "25.12",
            Upstream::Latest => "latest",
        }
    }

    /// Every behaviour, oldest first.
    pub const ALL: [Upstream; 4] = [Upstream::V6, Upstream::V24, Upstream::V25, Upstream::Latest];

    /// The release whose findings alint's test corpus checks this
    /// behaviour against.
    pub fn tested_against(self) -> &'static str {
        match self {
            Upstream::V6 => "6.22.2",
            Upstream::V24 => "24.12.2",
            Upstream::V25 => "25.12.2",
            Upstream::Latest => "26.11.0",
        }
    }

    /// The releases matched this way.
    pub fn stands_for(self) -> &'static str {
        match self {
            Upstream::V6 => "up to 6.22.2 (6.x, 5.x)",
            Upstream::V24 => "after 6.22.2, up to 24.12.2",
            Upstream::V25 => "after 24.12.2, up to 25.12.2",
            Upstream::Latest => "after 25.12.2",
        }
    }
}

/// What `--ansible-lint-version list` prints: the releases alint can
/// match, and which one this machine selects and why.
pub fn describe(selected: &Result<(Upstream, Source), String>) -> String {
    let mut out = String::from("ansible-lint releases alint can match:\n\n");
    for upstream in Upstream::ALL {
        out.push_str(&format!(
            "  {:<8} tested against {:<9} matches {}\n",
            upstream.label(),
            upstream.tested_against(),
            upstream.stands_for()
        ));
    }
    out.push_str("\nA version in between is matched as the next one up.\n");
    let here = match selected {
        Ok((upstream, source)) => {
            let why = match source {
                Source::Flag => "from --ansible-lint-version".to_string(),
                Source::Environment => format!("from {ENV_VAR}"),
                Source::Installed(version) => format!("from the installed ansible-lint {version}"),
                Source::Default => "no ansible-lint found installed".to_string(),
            };
            format!("{} ({why})", upstream.label())
        }
        Err(e) => e.clone(),
    };
    out.push_str(&format!("\nSelected here: {here}\n"));
    out
}

/// Pick the release to match: the flag, the environment, the installed
/// ansible-lint, the latest — in that order. `installed` is asked only
/// when neither of the first two answers, so a run that names its
/// release never looks at the disk for one.
pub fn select(
    flag: Option<&str>,
    installed: impl FnOnce() -> Option<String>,
) -> Result<(Upstream, Source), String> {
    let invalid = |from: &str, value: &str| {
        format!("{from}: `{value}` is not an ansible-lint version (e.g. 6.22, 26.4 or latest)")
    };
    if let Some(value) = flag {
        let upstream =
            Upstream::parse(value).ok_or_else(|| invalid("--ansible-lint-version", value))?;
        return Ok((upstream, Source::Flag));
    }
    if let Some(value) = std::env::var(ENV_VAR).ok().filter(|v| !v.trim().is_empty()) {
        let upstream = Upstream::parse(&value).ok_or_else(|| invalid(ENV_VAR, &value))?;
        return Ok((upstream, Source::Environment));
    }
    if let Some(version) = installed() {
        if let Some(upstream) = Upstream::parse(&version) {
            return Ok((upstream, Source::Installed(version)));
        }
    }
    Ok((Upstream::Latest, Source::Default))
}

/// The version of the ansible-lint installed in a `site-packages`
/// directory, from the metadata pip (or a distribution's package) left
/// beside it: `ansible_lint-6.22.2.dist-info`, or the older
/// `ansible_lint-6.22.2-py3.11.egg-info`. Only a directory that also
/// holds the `ansiblelint` package counts, so stale metadata of an
/// uninstalled copy does not.
pub fn installed_in(site: &Path) -> Option<String> {
    if !site.join("ansiblelint").is_dir() {
        return None;
    }
    let mut versions = std::fs::read_dir(site).ok()?.filter_map(|entry| {
        let name = entry.ok()?.file_name();
        version_from_metadata_dir(name.to_str()?)
    });
    versions.next()
}

/// `6.22.2` from `ansible_lint-6.22.2.dist-info` (or `ansible-lint-…`,
/// or `….egg-info` with a `-py3.X` tag).
fn version_from_metadata_dir(name: &str) -> Option<String> {
    let rest = name
        .strip_prefix("ansible_lint-")
        .or_else(|| name.strip_prefix("ansible-lint-"))?;
    let rest = rest
        .strip_suffix(".dist-info")
        .or_else(|| rest.strip_suffix(".egg-info"))?;
    let version = rest.split('-').next()?;
    version
        .starts_with(|c: char| c.is_ascii_digit())
        .then(|| version.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_version_is_matched_as_the_next_release_up() {
        let cases = [
            (
                Upstream::V6,
                &["5.4.0", "6", "6.0.0", "6.13.1", "6.22", "6.22.2", "v6.22.2"][..],
            ),
            (
                Upstream::V24,
                &["6.22.3", "7", "24", "24.2.0", "24.12", "24.12.2"],
            ),
            (Upstream::V25, &["24.12.3", "25", "25.1.0", "25.12.2"]),
            (
                Upstream::Latest,
                &[
                    "25.12.3", "26", "26.4.0", "v26.11.0", "30.1", "latest", "LATEST",
                ],
            ),
        ];
        for (expected, texts) in cases {
            for text in texts {
                assert_eq!(Upstream::parse(text), Some(expected), "{text}");
            }
        }
        for text in ["", "six", "6.x", "6..2", "26.4.0rc1", "1.2.3.4"] {
            assert_eq!(Upstream::parse(text), None, "{text}");
        }
    }

    #[test]
    fn the_behaviours_are_ordered_by_release() {
        assert!(Upstream::V6 < Upstream::V24);
        assert!(Upstream::V24 < Upstream::V25);
        assert!(Upstream::V25 < Upstream::Latest);
    }

    #[test]
    fn metadata_directories_name_the_version() {
        assert_eq!(
            version_from_metadata_dir("ansible_lint-6.22.2.dist-info").as_deref(),
            Some("6.22.2")
        );
        assert_eq!(
            version_from_metadata_dir("ansible_lint-6.13.1-py3.11.egg-info").as_deref(),
            Some("6.13.1")
        );
        assert_eq!(
            version_from_metadata_dir("ansible-lint-26.11.0.dist-info").as_deref(),
            Some("26.11.0")
        );
        assert_eq!(
            version_from_metadata_dir("ansible_compat-25.1.0.dist-info"),
            None
        );
        assert_eq!(version_from_metadata_dir("ansible_lint-x.dist-info"), None);
    }

    #[test]
    fn the_list_names_each_behaviour_and_the_selection() {
        let text = describe(&Ok((Upstream::V6, Source::Installed("6.22.2".to_string()))));
        assert!(text.contains("tested against 6.22.2"), "{text}");
        assert!(text.contains("tested against 24.12.2"), "{text}");
        assert!(text.contains("tested against 25.12.2"), "{text}");
        assert!(text.contains("tested against 26.11.0"), "{text}");
        assert!(
            text.contains("Selected here: 6.22 (from the installed ansible-lint 6.22.2)"),
            "{text}"
        );
    }

    #[test]
    fn the_flag_wins_and_the_installed_copy_is_asked_last() {
        let asked = std::cell::Cell::new(false);
        let installed = || {
            asked.set(true);
            Some("6.22.2".to_string())
        };
        assert_eq!(
            select(Some("26.4"), installed),
            Ok((Upstream::Latest, Source::Flag))
        );
        assert!(!asked.get());
        assert!(select(Some("six"), || None).is_err());
    }
}
