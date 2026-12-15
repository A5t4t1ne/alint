//! The lint pipeline: read -> parse -> classify -> run rules -> filter.
//!
//! Files are processed in parallel with rayon. Each worker owns exactly
//! one file at a time — content and parse tree are dropped before the next
//! file starts — so peak memory is O(threads x largest file), never
//! O(repository size). Only the violations survive, and those are small.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use rayon::prelude::*;

use crate::ansible::{
    classify, classify_like_ansible_lint, plays, role_of, tasks, FileKind, LintFile, Play, Task,
    Workspace,
};
use crate::config::Config;
use crate::discovery::Candidate;
use crate::noqa;
use crate::rules::{Ctx, Rule};
use crate::upstream::Upstream;
use crate::violation::{Severity, Violation};
use crate::yaml::{parse_str, Node, Pos, Span};

/// Files larger than this are almost certainly not hand-written Ansible
/// content (vault blobs, generated data); refusing them keeps memory flat.
const MAX_FILE_SIZE: u64 = 5 * 1024 * 1024;

pub struct Summary {
    pub violations: Vec<Violation>,
    pub files_scanned: usize,
    pub duration: std::time::Duration,
    pub errors: usize,
    pub warnings: usize,
    /// The ansible-lint release the findings match.
    pub upstream: Upstream,
}

/// Lint all candidate files in parallel and return sorted violations.
pub fn lint_files(
    candidates: Vec<Candidate>,
    config: &Config,
    rules: &[&'static dyn Rule],
) -> Summary {
    let started = Instant::now();
    let files_scanned = candidates.len();

    let mut violations = role_dir_violations(&candidates, config, rules);
    violations.par_extend(
        candidates
            .into_par_iter()
            .flat_map_iter(|candidate| lint_candidate(&candidate, config, rules)),
    );

    violations.sort_by(|a, b| a.sort_key().cmp(&b.sort_key()));
    let errors = violations
        .iter()
        .filter(|v| v.severity == Severity::Error)
        .count();
    let warnings = violations.len() - errors;

    Summary {
        violations,
        files_scanned,
        duration: started.elapsed(),
        errors,
        warnings,
        upstream: config.upstream,
    }
}

/// `role-name` on the role directories of the files a directory walk
/// found — the one check that is about a directory rather than a file.
fn role_dir_violations(
    candidates: &[Candidate],
    config: &Config,
    rules: &[&'static dyn Rule],
) -> Vec<Violation> {
    use std::collections::{BTreeSet, HashMap};

    use crate::rules::role_name::{check_role_dir, role_dir_of};

    const ID: &str = "role-name";
    let role_name = rules
        .iter()
        .find(|rule| rule.id() == ID)
        .filter(|rule| !config.is_skipped(ID, ID, rule.tags()));
    let argument_spec = rules
        .iter()
        .find(|rule| rule.id() == "role-argument-spec")
        .filter(|_| config.upstream >= Upstream::Latest);
    if role_name.is_none() && argument_spec.is_none() {
        return Vec::new();
    }
    let mut is_dir_cache: HashMap<PathBuf, bool> = HashMap::new();
    let mut is_dir = |path: &std::path::Path| {
        *is_dir_cache
            .entry(path.to_path_buf())
            .or_insert_with(|| path.is_dir())
    };
    // Files in one directory share their role.
    let mut by_parent: HashMap<&std::path::Path, Option<PathBuf>> = HashMap::new();
    let mut role_dirs = BTreeSet::new();
    for candidate in candidates.iter().filter(|c| c.walked) {
        let parent = candidate.path.parent().unwrap_or(&candidate.path);
        let role_dir = by_parent
            .entry(parent)
            .or_insert_with(|| role_dir_of(&candidate.path, &mut is_dir));
        if let Some(dir) = role_dir {
            role_dirs.insert(dir.clone());
        }
    }
    let mut out = Vec::new();
    for dir in role_dirs {
        if let Some(rule) = role_name {
            if let Some(message) = check_role_dir(&dir) {
                let path = Arc::from(crate::discovery::display_path(&dir).as_str());
                out.extend(file_finding(ID, *rule, path, message, 1, config));
            }
        }
        if let Some(rule) = argument_spec {
            if let Some(path) = missing_argument_spec(&dir) {
                let path = Arc::from(crate::discovery::display_path(&path).as_str());
                out.extend(file_finding(
                    "role-argument-spec",
                    *rule,
                    path,
                    "Role is missing an argument spec — add meta/argument_specs.yml (or .yaml), or embed an argument_specs key in meta/main.yml.".to_string(),
                    1,
                    config,
                ));
            }
        }
    }
    out
}

/// Where to report a role without an argument spec (`role-argument-spec`,
/// 26.x): its `meta/main.yml`, or the role itself without one. `None`
/// when it has `meta/argument_specs.yml` or embeds `argument_specs` in
/// its meta.
fn missing_argument_spec(dir: &std::path::Path) -> Option<PathBuf> {
    let meta = dir.join("meta");
    if meta.join("argument_specs.yml").is_file() || meta.join("argument_specs.yaml").is_file() {
        return None;
    }
    let mut meta_file = None;
    for name in ["main.yml", "main.yaml"] {
        let path = meta.join(name);
        if !path.is_file() {
            continue;
        }
        let embedded = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| parse_str(&text).ok())
            .and_then(|parsed| parsed.docs.into_iter().next())
            .is_some_and(|doc| doc.has("argument_specs"));
        if embedded {
            return None;
        }
        meta_file = Some(path);
    }
    Some(meta_file.unwrap_or_else(|| dir.to_path_buf()))
}

fn lint_candidate(
    candidate: &Candidate,
    config: &Config,
    rules: &[&'static dyn Rule],
) -> Vec<Violation> {
    let path: Arc<str> = Arc::from(candidate.rel_path.as_str());

    match read_lintable(&candidate.path) {
        ReadOutcome::Content(content) => {
            // Rules that ask about sibling files (see [`Workspace`]) get a
            // real answer here; the buffer-only callers do not.
            let workspace = candidate
                .path
                .parent()
                .map_or_else(Workspace::default, Workspace::at);
            let mut violations = lint_source_as(
                &candidate.rel_path,
                &content,
                config,
                rules,
                workspace,
                candidate.kind_hint,
                candidate.static_import,
            );
            // lint_source built its own Arc per call; unify to one.
            for violation in &mut violations {
                violation.path = path.clone();
            }
            violations
        }
        ReadOutcome::Skip => Vec::new(),
        ReadOutcome::Failure(id, message) => vec![load_failure(id, path, message, Severity::Error)],
    }
}

enum ReadOutcome {
    Content(String),
    /// Legitimately not lintable (vault-encrypted, oversized).
    Skip,
    Failure(&'static str, String),
}

fn read_lintable(path: &PathBuf) -> ReadOutcome {
    match std::fs::metadata(path) {
        Ok(meta) if meta.len() > MAX_FILE_SIZE => {
            return ReadOutcome::Failure(
                "load-failure",
                format!(
                    "file skipped: {} bytes exceeds the {MAX_FILE_SIZE} byte limit",
                    meta.len()
                ),
            )
        }
        Ok(_) => {}
        Err(e) => return ReadOutcome::Failure("load-failure", format!("cannot stat file: {e}")),
    }
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) => return ReadOutcome::Failure("load-failure", format!("cannot read file: {e}")),
    };
    // Vault-encrypted files cannot be linted without the vault password.
    if bytes.starts_with(b"$ANSIBLE_VAULT") {
        return ReadOutcome::Skip;
    }
    match String::from_utf8(bytes) {
        Ok(content) => ReadOutcome::Content(content),
        Err(_) => ReadOutcome::Failure(
            "load-failure[unicodedecodeerror]",
            "file is not valid UTF-8".to_string(),
        ),
    }
}

/// A block mapping's lines, for `# noqa` scoping. The parser ends a
/// block mapping where the next token begins — the `-` of the following
/// task, at a column left of the mapping's keys — so that line belongs
/// to the next task, and a `# noqa` on it must not reach back into this
/// one.
fn own_lines(span: Span) -> Span {
    let mut span = span;
    if span.end.line > span.start.line && span.end.col <= span.start.col {
        span.end = Pos {
            line: span.end.line - 1,
            col: u32::MAX,
        };
    }
    span
}

/// `id` is upstream's: `load-failure[yaml]` for YAML that does not parse,
/// `load-failure[unicodedecodeerror]` for a file that is not UTF-8, plain
/// `load-failure` for what upstream has no name for (a file too large).
fn load_failure(
    id: &'static str,
    path: Arc<str>,
    message: String,
    severity: Severity,
) -> Violation {
    Violation {
        rule: id,
        severity,
        message,
        path,
        span: Span::point(Pos { line: 1, col: 0 }),
        fix: None,
    }
}

/// Whether a play or task carries `tags: [skip_ansible_lint]`, Ansible's
/// long-standing in-file opt-out from linting.
///
/// The string form (`tags: skip_ansible_lint`) counts too — Ansible
/// accepts a bare string wherever it accepts a tag list, and a file that
/// runs is a file that should lint the same way.
fn skips_ansible_lint(node: &Node) -> bool {
    const SKIP_TAG: &str = "skip_ansible_lint";
    let Some(tags) = node.get("tags") else {
        return false;
    };
    match tags.as_str() {
        Some(single) => single == SKIP_TAG,
        None => tags
            .as_seq()
            .is_some_and(|items| items.iter().any(|tag| tag.as_str() == Some(SKIP_TAG))),
    }
}

/// One YAML document's extracted structure, computed once and reused
/// across every rule (mirroring the whole-file `plays`/`tasks` reuse this
/// module has always done — a file with several `---`-separated
/// documents just repeats that per document instead of assuming one).
struct DocumentView<'a> {
    file: LintFile<'a>,
    plays: Vec<Play<'a>>,
    tasks: Vec<Task<'a>>,
}

/// Lint one file's content. Public so tests (and future embedders, e.g.
/// an LSP server) can lint buffers without touching the filesystem.
pub fn lint_source(
    rel_path: &str,
    content: &str,
    config: &Config,
    rules: &[&'static dyn Rule],
) -> Vec<Violation> {
    lint_source_in(rel_path, content, config, rules, Workspace::default())
}

/// [`lint_source`] with a filesystem context, for the few checks that are
/// statements about a directory rather than about a buffer. Callers that
/// know where the content lives on disk should use this; everything else
/// gets the same results minus those checks.
pub fn lint_source_in(
    rel_path: &str,
    content: &str,
    config: &Config,
    rules: &[&'static dyn Rule],
    workspace: Workspace<'_>,
) -> Vec<Violation> {
    lint_source_as(rel_path, content, config, rules, workspace, None, false)
}

/// [`lint_source_in`] for a file whose kind is already known from how it
/// was reached (see [`Candidate::kind_hint`]) rather than from its path —
/// a tasks file pulled in by an `include_tasks` from outside `tasks/`.
fn lint_source_as(
    rel_path: &str,
    content: &str,
    config: &Config,
    rules: &[&'static dyn Rule],
    workspace: Workspace<'_>,
    kind_hint: Option<FileKind>,
    statically_imported: bool,
) -> Vec<Violation> {
    // ansible-lint takes a `.j2` file or anything under `templates/` for
    // a template before it ever tries to parse it, and every rule —
    // including its own YAML syntax check — bails on a file whose kind
    // isn't YAML. Reporting a `load-failure` on one is not a finding, it
    // is alint failing to notice the file was never YAML to begin with.
    if crate::ansible::file::is_template(rel_path) {
        return Vec::new();
    }
    if rel_path.ends_with(".py") {
        return lint_plugin_examples(rel_path, content, config, rules);
    }
    if crate::discovery::is_sanity_ignore(std::path::Path::new(rel_path)) {
        return lint_sanity_ignore(rel_path, content, config, rules);
    }

    let path: Arc<str> = Arc::from(rel_path);
    let role = role_of(rel_path);
    let mut out: Vec<Violation> = Vec::new();

    let parsed = match parse_str(content) {
        Ok(result) => match crate::yaml::duplicate_anchor(content) {
            // Parsed, but not by PyYAML, which Ansible and upstream load
            // YAML with: the file is unreadable to both.
            Some((name, pos)) => {
                let mut failure = load_failure(
                    "load-failure[composererror]",
                    path.clone(),
                    format!("found duplicate anchor '{name}'"),
                    Severity::Error,
                );
                failure.span = Span::point(pos);
                out.push(failure);
                None
            }
            None => Some(result),
        },
        Err(e) => {
            // Anchor the failure where the parser actually gave up rather
            // than at the top of the file. The budget errors have no such
            // position and keep the line 1 fallback.
            // Before 25.x the failure was named after the exception that
            // carried it.
            let id = if config.upstream < Upstream::V25 {
                "load-failure[runtimeerror]"
            } else {
                "load-failure[yaml]"
            };
            let mut failure = load_failure(
                id,
                path.clone(),
                format!("failed to parse YAML: {e}"),
                Severity::Error,
            );
            if let Some(pos) = e.position() {
                failure.span = Span::point(pos);
            }
            out.push(failure);
            None
        }
    };
    let parse_failed = parsed.is_none();
    let (docs, warnings) = match parsed {
        Some(r) => (r.docs, r.warnings),
        None => (Vec::new(), Vec::new()),
    };

    let documents: Vec<DocumentView> = docs
        .iter()
        .map(|root| {
            // Which classifier decides whether a file that matches no
            // known path shape gets task rules at all (see
            // [`classify_like_ansible_lint`]).
            let kind = kind_hint.unwrap_or_else(|| {
                if config.extra_checks {
                    classify(rel_path, Some(root))
                } else {
                    classify_like_ansible_lint(rel_path, Some(root))
                }
            });
            let file = LintFile {
                rel_path,
                kind,
                content,
                root: Some(root),
                load_warnings: &warnings,
                yamllint: &config.yamllint,
                supported_ansible_also: &config.supported_ansible_also,
                options: &config.rule_options,
                role,
                workspace,
                extra_checks: config.extra_checks,
                documents: docs.len(),
                parse_failed,
                statically_imported,
                collections: config.collections.as_deref(),
                upstream: config.upstream,
            };
            // `tags: [skip_ansible_lint]` opts a play or task out of
            // every rule that looks at structure. Filtering here rather
            // than inside each rule is what makes that uniform — and it
            // deliberately leaves the text-level `yaml[*]` rules alone,
            // which is upstream's behaviour too (a tag inside the file
            // cannot un-write the line it is on).
            let plays = plays(&file)
                .into_iter()
                .filter(|play| !skips_ansible_lint(play.node))
                .collect();
            let tasks = tasks(&file)
                .into_iter()
                .filter(|task| !skips_ansible_lint(task.node))
                .collect();
            DocumentView { file, plays, tasks }
        })
        .collect();

    // Whole-file (text-level) rules see the first document as `root` for
    // API uniformity, but by convention only read `content`/`load_warnings`
    // (see `Rule::check_file`'s doc comment).
    let whole_file = LintFile {
        rel_path,
        kind: documents
            .first()
            .map(|d| d.file.kind)
            .unwrap_or_else(|| classify(rel_path, None)),
        content,
        root: docs.first(),
        load_warnings: &warnings,
        yamllint: &config.yamllint,
        supported_ansible_also: &config.supported_ansible_also,
        options: &config.rule_options,
        role,
        workspace,
        extra_checks: config.extra_checks,
        documents: docs.len(),
        parse_failed,
        statically_imported,
        collections: config.collections.as_deref(),
        upstream: config.upstream,
    };

    let noqa_map = noqa::parse_as(content, config.upstream);
    // A retired rule id in a `# noqa` still works, but upstream says so.
    for (line, old, new) in noqa::outdated_tags(content) {
        if config.is_skipped("warning[outdated-tag]", "warning", &[]) {
            break;
        }
        out.push(Violation {
            rule: "warning[outdated-tag]",
            severity: Severity::Warning,
            message: format!(
                "Replaced outdated tag '{old}' with '{new}', replace it to avoid future errors"
            ),
            path: path.clone(),
            span: Span::point(Pos { line, col: 0 }),
            fix: None,
        });
    }
    let mut ctx = Ctx::new(&whole_file);
    // A task reused through a YAML alias (`- *cleanup`) is the anchored
    // task again, at the anchor's position: whatever is wrong with it is
    // one finding there, as upstream reports it, not one per use.
    let mut seen = std::collections::HashSet::new();
    for rule in rules {
        rule.check_file(&whole_file, &mut ctx);
        for doc in &documents {
            rule.check_document(&doc.file, &mut ctx);
            // A play's own findings answer to a `# noqa` on their line
            // only: unlike a task, a play holds other tasks, and a
            // directive inside one of them is not about the play.
            for play in &doc.plays {
                ctx.enter_play(play.node.span.start.line);
                rule.check_play(play, &mut ctx);
            }
            for task in &doc.tasks {
                ctx.enter_scope(Some(own_lines(task.node.span)));
                rule.check_task(task, &mut ctx);
            }
        }
        ctx.enter_scope(None);
        let base_id = rule.id();
        let tags = rule.tags();
        for finding in ctx.take_findings() {
            if config.is_skipped(finding.id, base_id, tags) {
                continue;
            }
            let on_line = |line: u32| {
                noqa::is_suppressed(
                    &noqa_map,
                    Span::point(Pos { line, col: 0 }),
                    finding.id,
                    base_id,
                )
            };
            if noqa::is_suppressed(&noqa_map, finding.noqa_scope, finding.id, base_id)
                || finding.noqa_line.is_some_and(on_line)
            {
                continue;
            }
            if !seen.insert((
                finding.id,
                finding.span.start.line,
                finding.span.start.col,
                finding.message.clone(),
            )) {
                continue;
            }
            let severity = if config.is_warning(finding.id, base_id, tags) {
                Severity::Warning
            } else {
                Severity::Error
            };
            out.push(Violation {
                rule: finding.id,
                severity,
                message: finding.message,
                path: path.clone(),
                span: finding.span,
                fix: finding.fix,
            });
        }
    }
    out
}

/// A plugin's `EXAMPLES`, as ansible-lint lints them: the string with
/// `---` put before it, as plain YAML, so that only the `yaml[*]` checks
/// apply; reported at the lines of the Python file, without a fix (an
/// edit would land in the Python). A `# fmt: <type>` first line other
/// than `yaml` says they are not YAML.
fn lint_plugin_examples(
    rel_path: &str,
    content: &str,
    config: &Config,
    rules: &[&'static dyn Rule],
) -> Vec<Violation> {
    let path: Arc<str> = Arc::from(rel_path);
    let mut found = Vec::new();
    // `fqcn[deep]`: a plugin in a subdirectory of its type's folder,
    // which Ansible can only name with a dotted path. Test plugins are
    // left alone, as upstream leaves any path with `test` in it.
    if let Some(fqcn) = rules.iter().find(|rule| rule.id() == "fqcn") {
        let parts: Vec<&str> = rel_path.split('/').collect();
        if let Some(at) = parts.iter().position(|part| *part == "plugins") {
            let deep = parts.len().saturating_sub(at + 2) > 1;
            if deep && !rel_path.contains("test") {
                found.extend(file_finding(
                    "fqcn[deep]",
                    *fqcn,
                    path.clone(),
                    format!(
                        "Deep plugins directory is discouraged. Move '{rel_path}' directly under '{}' folder.",
                        parts[at..at + 2].join("/")
                    ),
                    1,
                    config,
                ));
            }
        }
    }
    let Some(examples) = crate::ansible::collections::python_string(content, "EXAMPLES", false)
    else {
        return found;
    };
    if examples.trim().is_empty() {
        return found;
    }
    if let Some(format) = examples.trim_start().strip_prefix("# fmt:") {
        if format.split_whitespace().next() != Some("yaml") {
            return found;
        }
    }
    // Lines are counted from the one that assigns `EXAMPLES`.
    let offset = content
        .lines()
        .position(|line| {
            line.strip_prefix("EXAMPLES")
                .is_some_and(|rest| rest.trim_start().starts_with('='))
        })
        .unwrap_or(0) as u32;
    let yaml: Vec<&'static dyn Rule> = rules.iter().copied().filter(|r| r.id() == "yaml").collect();
    let text = format!("---{examples}");
    let mut examples_found = lint_source_as(
        &format!("{rel_path}.examples.yml"),
        &text,
        config,
        &yaml,
        Workspace::default(),
        Some(FileKind::Unknown),
        false,
    );
    for violation in &mut examples_found {
        violation.span.start.line += offset;
        violation.span.end.line += offset;
        violation.path = path.clone();
        violation.fix = None;
    }
    found.extend(examples_found);
    found
}

/// A finding about a file as a whole (or one of its lines), from a rule
/// that does not read it as YAML: `skip_list` and `warn_list` apply as
/// they do to any other.
fn file_finding(
    id: &'static str,
    rule: &dyn Rule,
    path: Arc<str>,
    message: String,
    line: u32,
    config: &Config,
) -> Option<Violation> {
    if config.is_skipped(id, rule.id(), rule.tags()) {
        return None;
    }
    let severity = if config.is_warning(id, rule.id(), rule.tags()) {
        Severity::Warning
    } else {
        Severity::Error
    };
    Some(Violation {
        rule: id,
        severity,
        message,
        path,
        span: Span::point(Pos { line, col: 0 }),
        fix: None,
    })
}

/// `sanity` — a collection's `tests/sanity/ignore-*.txt` may only ignore
/// the few tests upstream allows, for its `plugins/` and `roles/`, and
/// each such entry is a path and a test. Files for ansible 2.9 to 2.12
/// are not checked.
fn lint_sanity_ignore(
    rel_path: &str,
    content: &str,
    config: &Config,
    rules: &[&'static dyn Rule],
) -> Vec<Violation> {
    const ALLOWED: &[&str] = &[
        "validate-modules:missing-gplv3-license",
        "action-plugin-docs",
        "import-2.6",
        "import-2.6!skip",
        "import-2.7",
        "import-2.7!skip",
        "import-3.5",
        "import-3.5!skip",
        "compile-2.6",
        "compile-2.6!skip",
        "compile-2.7",
        "compile-2.7!skip",
        "compile-3.5",
        "compile-3.5!skip",
        "shebang",
        "shellcheck",
        "pylint:used-before-assignment",
    ];
    let Some(rule) = rules.iter().find(|rule| rule.id() == "sanity") else {
        return Vec::new();
    };
    if ["ignore-2.9", "ignore-2.10", "ignore-2.11", "ignore-2.12"]
        .iter()
        .any(|old| rel_path.contains(old))
    {
        return Vec::new();
    }
    let path: Arc<str> = Arc::from(rel_path);
    let mut out = Vec::new();
    for (index, entry) in content.lines().enumerate() {
        let line = index as u32 + 1;
        let base = entry.split('/').next().unwrap_or("");
        if entry.is_empty() || !matches!(base, "plugins" | "roles") {
            continue;
        }
        let entry = entry.split('#').next().unwrap_or("");
        let words: Vec<&str> = entry.split_whitespace().collect();
        let finding = match words.as_slice() {
            [_, test] if ALLOWED.contains(test) => None,
            [_, test] => Some((
                "sanity[cannot-ignore]",
                format!(
                    "Ignore file contains {test} at line {line}, which is not a permitted ignore."
                ),
            )),
            _ => Some((
                "sanity[bad-ignore]",
                format!("Ignore file entry at {line} is formatted incorrectly. Please review."),
            )),
        };
        if let Some((id, message)) = finding {
            out.extend(file_finding(id, *rule, path.clone(), message, line, config));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::REGISTRY;

    #[test]
    fn sanity_ignores_are_limited_to_upstreams_list() {
        let config = Config::default();
        let src = "plugins/modules/a.py validate-modules:missing-gplv3-license\nplugins/modules/a.py pylint:blacklisted-name\nroles/x/tasks/main.yml\ntests/unit/x.py pylint:anything\n";
        let out = lint_source("tests/sanity/ignore-2.17.txt", src, &config, REGISTRY);
        let found: Vec<(&str, u32)> = out.iter().map(|v| (v.rule, v.span.start.line)).collect();
        assert_eq!(
            found,
            vec![("sanity[cannot-ignore]", 2), ("sanity[bad-ignore]", 3)]
        );
        assert!(lint_source("tests/sanity/ignore-2.10.txt", src, &config, REGISTRY).is_empty());
    }

    #[test]
    fn a_plugin_in_a_subfolder_is_fqcn_deep() {
        let config = Config::default();
        let src = "EXAMPLES = r\"\"\"\n\"\"\"\n";
        let deep = lint_source("plugins/modules/sub/a.py", src, &config, REGISTRY);
        assert!(deep.iter().any(|v| v.rule == "fqcn[deep]"), "{deep:?}");
        assert!(lint_source("plugins/modules/a.py", src, &config, REGISTRY).is_empty());
        assert!(lint_source("plugins/modules/test/a.py", src, &config, REGISTRY).is_empty());
    }

    /// A plugin's `EXAMPLES` get the `yaml[*]` checks, at the Python
    /// file's lines, and nothing else.
    #[test]
    fn plugin_examples_are_linted_as_yaml() {
        let config = Config::default();
        let src = "#!/usr/bin/python\nDOCUMENTATION = r\"\"\"\nmodule: w\n\"\"\"\n\nEXAMPLES = r\"\"\"\n- name: make a widget   #comment\n  acme.tools.widget:\n    name: x\n  when: x == True\n\"\"\"\n";
        let out = lint_source("plugins/modules/w.py", src, &config, REGISTRY);
        let found: Vec<(&str, u32)> = out.iter().map(|v| (v.rule, v.span.start.line)).collect();
        assert_eq!(found, vec![("yaml[comments]", 7)], "{found:?}");
        assert!(out.iter().all(|v| v.fix.is_none()));
        // A `# fmt:` saying they are something else.
        let rst = src.replace("EXAMPLES = r\"\"\"\n", "EXAMPLES = r\"\"\"\n# fmt: rst\n");
        assert!(lint_source("plugins/modules/w.py", &rst, &config, REGISTRY).is_empty());
    }

    /// A task reused through an alias is reported once, at its anchor.
    #[test]
    fn an_aliased_task_is_reported_once() {
        let config = Config::default();
        let src = "---\n- name: P\n  hosts: all\n  tasks:\n    - &copy\n      name: Copy\n      ansible.builtin.copy:\n        content: x\n        dest: /tmp/x\n    - *copy\n    - *copy\n";
        let out = lint_source("site.yml", src, &config, REGISTRY);
        let risky = out
            .iter()
            .filter(|v| v.rule == "risky-file-permissions")
            .count();
        assert_eq!(risky, 1, "{out:?}");
    }

    #[test]
    fn broken_yaml_yields_load_failure_not_panic() {
        let config = Config::default();
        let out = lint_source("x.yml", "foo: [unclosed\n  bar: {\n", &config, REGISTRY);
        assert!(out.iter().any(|v| v.rule.starts_with("load-failure")));
    }

    #[test]
    fn load_failure_is_anchored_where_parsing_failed() {
        let config = Config::default();
        let src = "---\na: 1\nb: 2\n  c: [unclosed\n";
        let out = lint_source("x.yml", src, &config, REGISTRY);
        let failure = out
            .iter()
            .find(|v| v.rule.starts_with("load-failure"))
            .unwrap();
        assert!(
            failure.span.start.line > 1,
            "expected the failure at the offending line, got line {}",
            failure.span.start.line
        );
    }

    #[test]
    fn budget_failures_fall_back_to_the_top_of_the_file() {
        // An alias bomb has no single offending position, so line 1 stays
        // the anchor for that class of failure.
        let config = Config::default();
        let src = "\
a: &a [x, x, x, x, x, x, x, x, x]
b: &b [*a, *a, *a, *a, *a, *a, *a, *a, *a]
c: &c [*b, *b, *b, *b, *b, *b, *b, *b, *b]
d: &d [*c, *c, *c, *c, *c, *c, *c, *c, *c]
e: &e [*d, *d, *d, *d, *d, *d, *d, *d, *d]
f: &f [*e, *e, *e, *e, *e, *e, *e, *e, *e]
g: &g [*f, *f, *f, *f, *f, *f, *f, *f, *f]
h: [*g, *g, *g, *g, *g, *g, *g, *g, *g]
";
        let out = lint_source("x.yml", src, &config, REGISTRY);
        let failure = out
            .iter()
            .find(|v| v.rule.starts_with("load-failure"))
            .unwrap();
        assert_eq!(failure.span.start.line, 1);
    }

    #[test]
    fn skip_list_filters_variants() {
        let config = Config {
            skip_list: vec!["name[missing]".into()],
            ..Config::default()
        };
        let src = "---\n- ansible.builtin.ping:\n";
        let out = lint_source("roles/r/tasks/main.yml", src, &config, REGISTRY);
        assert!(out.iter().all(|v| v.rule != "name[missing]"));
    }

    #[test]
    fn warn_list_downgrades_severity() {
        let config = Config {
            warn_list: vec!["fqcn".into()],
            ..Config::default()
        };
        let src = "---\n- name: T\n  ping:\n";
        let out = lint_source("roles/r/tasks/main.yml", src, &config, REGISTRY);
        let fqcn = out.iter().find(|v| v.rule.starts_with("fqcn")).unwrap();
        assert_eq!(fqcn.severity, Severity::Warning);
    }

    #[test]
    fn clean_playbook_is_clean() {
        let config = Config::default();
        let src = "\
---
- name: Provision web servers
  hosts: web
  become: true
  tasks:
    - name: Install nginx
      ansible.builtin.apt:
        name: nginx
        state: present

    - name: Deploy configuration
      ansible.builtin.template:
        src: nginx.conf.j2
        dest: /etc/nginx/nginx.conf
        mode: '0644'
      notify: Restart nginx

  handlers:
    - name: Restart nginx
      ansible.builtin.service:
        name: nginx
        state: restarted
";
        let out = lint_source("site.yml", src, &config, REGISTRY);
        assert!(
            out.is_empty(),
            "expected no violations, got: {:?}",
            out.iter().map(|v| v.rule).collect::<Vec<_>>()
        );
    }

    /// A retired id in a `# noqa` still means its rule, and upstream
    /// warns about it.
    #[test]
    fn outdated_noqa_tags_work_and_are_reported() {
        let config = Config::default().merge_cli(None, &[], &[], &[]);
        let src = "---\n- name: P\n  hosts: all\n  tasks:\n    - name: T\n      ansible.builtin.debug:\n        msg: x\n      when: \"{{ x }}\"  # noqa: 102\n";
        let out = lint_source("site.yml", src, &config, REGISTRY);
        assert!(!out.iter().any(|v| v.rule == "no-jinja-when"));
        let warning = out
            .iter()
            .find(|v| v.rule == "warning[outdated-tag]")
            .unwrap();
        assert_eq!(warning.span.start.line, 8);
        assert_eq!(warning.severity, Severity::Warning);
    }

    #[test]
    fn noqa_blanket_suppresses_all_findings_on_the_line() {
        let config = Config::default();
        let src = "---\n- name: task\n  command: echo hi  # noqa\n  changed_when: false\n";
        let out = lint_source("roles/r/tasks/main.yml", src, &config, REGISTRY);
        assert!(out.iter().all(|v| v.span.start.line != 3));
    }

    #[test]
    fn noqa_specific_rule_suppresses_only_that_rule() {
        let config = Config::default();
        let src = "---\n- name: task\n  command: echo hi  # noqa: fqcn\n  changed_when: false\n";
        let out = lint_source("roles/r/tasks/main.yml", src, &config, REGISTRY);
        assert!(out.iter().all(|v| !v.rule.starts_with("fqcn")));
        assert!(out.iter().any(|v| v.rule == "name[casing]"));
    }

    /// A `# noqa` on a task's `name:` line reaches a finding anchored
    /// several lines later in the same task — ansible-lint's own model
    /// (`_get_rule_skips_from_yaml` unions every noqa comment found
    /// anywhere in a task's YAML node and applies it to the whole task),
    /// not just the finding's own line. Caught via a real project (ovirt)
    /// where `# noqa yaml[line-length]` on an early line of a task was
    /// silently swallowing an unrelated `var-naming` finding on the
    /// task's `register:` line, several lines below.
    #[test]
    fn noqa_on_the_name_line_reaches_the_whole_task() {
        let config = Config::default();
        let src = "\
---
- name: T  # noqa: no-changed-when
  ansible.builtin.command: echo hi
";
        let out = lint_source("roles/r/tasks/main.yml", src, &config, REGISTRY);
        assert!(
            !out.iter().any(|v| v.rule == "no-changed-when"),
            "{:?}",
            out.iter().map(|v| v.rule).collect::<Vec<_>>()
        );
    }

    /// The reach is still bounded to the one task: a directive in an
    /// earlier task does not leak into the next one.
    /// The next task's first line is not the end of this one: a `# noqa`
    /// on it reaches only its own task.
    #[test]
    fn noqa_on_the_next_task_does_not_reach_back() {
        let config = Config::default();
        let src = "---\n- name: T1\n  command: echo hi\n- name: T2  # noqa: no-changed-when\n  command: echo hi\n";
        let out = lint_source("roles/r/tasks/main.yml", src, &config, REGISTRY);
        let lines: Vec<u32> = out
            .iter()
            .filter(|v| v.rule == "no-changed-when")
            .map(|v| v.span.start.line)
            .collect();
        assert_eq!(lines, [3]);
    }

    /// A play's finding answers to a `# noqa` on its own line or the
    /// play's first line, not to one inside the play's tasks.
    #[test]
    fn play_noqa_is_not_taken_from_inside_the_play() {
        let config = Config::default();
        let run = |src: &str| {
            lint_source("site.yml", src, &config, REGISTRY)
                .iter()
                .any(|v| v.rule == "run-once[play]")
        };
        assert!(run("---\n- name: P\n  hosts: all\n  # comment # noqa: run-once[play]\n  strategy: free\n  tasks: []\n"));
        assert!(!run(
            "---\n- name: P  # noqa: run-once[play]\n  hosts: all\n  strategy: free\n  tasks: []\n"
        ));
        assert!(!run(
            "---\n- name: P\n  hosts: all\n  strategy: free  # noqa: run-once[play]\n  tasks: []\n"
        ));
    }

    #[test]
    fn noqa_scope_does_not_leak_across_tasks() {
        let config = Config::default();
        let src = "\
---
- name: T1  # noqa: no-changed-when
  ansible.builtin.command: echo one

- name: T2
  ansible.builtin.command: echo two
";
        let out = lint_source("roles/r/tasks/main.yml", src, &config, REGISTRY);
        let flagged: Vec<u32> = out
            .iter()
            .filter(|v| v.rule == "no-changed-when")
            .map(|v| v.span.start.line)
            .collect();
        assert_eq!(flagged, vec![6], "{out:?}");
    }

    /// The colon is optional: `# noqa rule` and `# noqa: rule` mean the
    /// same thing upstream (`skip_utils.py` strips leading spaces *and*
    /// colons before splitting), so the no-colon form must name a rule
    /// list too, not fall back to "suppress everything" — a real project
    /// (ovirt) writes exactly `# noqa yaml[line-length]`.
    #[test]
    fn noqa_without_a_colon_still_names_a_rule_list() {
        let config = Config::default();
        let src = "\
---
- name: t  # noqa yaml[line-length]
  ansible.builtin.command: echo hi
  changed_when: false
";
        let out = lint_source("roles/r/tasks/main.yml", src, &config, REGISTRY);
        // `name[casing]` (a lowercase name) is a different rule and must
        // still fire — the no-colon directive named only line-length.
        assert!(
            out.iter().any(|v| v.rule == "name[casing]"),
            "{:?}",
            out.iter().map(|v| v.rule).collect::<Vec<_>>()
        );
    }

    /// `tags: [skip_ansible_lint]` is Ansible's in-file opt-out, and
    /// ansible-lint honours it on plays and tasks alike.
    #[test]
    fn skip_ansible_lint_tag_silences_a_task() {
        let config = Config::default();
        let src = "\
---
- name: kept
  ansible.builtin.command: echo hi
- name: skipped
  ansible.builtin.command: echo hi
  tags:
    - skip_ansible_lint
";
        let out = lint_source("roles/r/tasks/main.yml", src, &config, REGISTRY);
        // The first task is reported; the tagged one is not, at all.
        assert!(out.iter().any(|v| v.span.start.line == 3));
        assert!(
            out.iter().all(|v| v.span.start.line < 4),
            "{:?}",
            out.iter()
                .map(|v| (v.rule, v.span.start.line))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn skip_ansible_lint_tag_silences_a_whole_play() {
        let config = Config::default();
        let src = "\
---
- hosts: all
  tags: [skip_ansible_lint]
  tasks:
    - ansible.builtin.command: echo hi
";
        let out = lint_source("site.yml", src, &config, REGISTRY);
        // The play's own rules go quiet...
        assert!(
            !out.iter().any(|v| v.rule == "name[play]"),
            "{:?}",
            out.iter().map(|v| v.rule).collect::<Vec<_>>()
        );
        // ...but the tag does not reach down into the tasks it contains,
        // which is what ansible-lint does too (verified against it).
        assert!(out.iter().any(|v| v.rule == "name[missing]"));
    }

    /// A block carries keywords of its own, and every rule that reads a
    /// keyword applies to it — which it cannot do if only the block's
    /// A `.yml`-named file under `templates/` is not linted at all,
    /// matching ansible-lint's `DEFAULT_KINDS` entry for that directory
    /// (`{"text": "**/templates/**/*.*"}`). Such files can carry raw
    /// Jinja control structures outside any string — legal in a template
    /// that gets rendered before it is ever read as YAML, and not
    /// something a `load-failure` should be reported about.
    #[test]
    fn files_under_a_templates_directory_are_not_linted() {
        let config = Config::default();
        // This exact shape: a `{% if %}` block with no enclosing quotes,
        // which is not valid YAML on its own.
        let src = "receptor_mintls13: false\n{% if instance.node_type == \"execution\" %}\nreceptor_work_commands: 1\n{% endif %}\n";

        for path in [
            "awx/api/templates/instance_install_bundle/group_vars/all.yml",
            "roles/x/templates/one_level.yml",
            "templates/at_the_root.yml",
        ] {
            let out = lint_source(path, src, &config, REGISTRY);
            assert!(out.is_empty(), "{path}: {out:?}");
        }

        // A sibling that merely mentions "templates" without being one
        // is unaffected.
        let out = lint_source(
            "roles/x/templates_dir_but_not/tasks/main.yml",
            src,
            &config,
            REGISTRY,
        );
        assert!(out.iter().any(|v| v.rule.starts_with("load-failure")));
    }

    #[test]
    fn keywords_on_a_block_are_checked() {
        let config = Config::default();
        let src = "\
---
- name: Block that ignores errors
  ignore_errors: true
  block:
    - name: Inner
      ansible.builtin.ping:
";
        let out = lint_source("roles/r/tasks/main.yml", src, &config, REGISTRY);
        assert!(
            out.iter().any(|v| v.rule == "ignore-errors"),
            "{:?}",
            out.iter().map(|v| v.rule).collect::<Vec<_>>()
        );
    }

    #[test]
    fn multi_document_file_lints_every_document() {
        let config = Config::default();
        let src = "\
---
- hosts: a
  tasks:
    - ansible.builtin.ping:
---
- hosts: b
  tasks:
    - ansible.builtin.ping:
";
        let out = lint_source("site.yml", src, &config, REGISTRY);
        // Both plays are unnamed and both tasks are unnamed: 2 of each.
        let play_count = out.iter().filter(|v| v.rule == "name[play]").count();
        let task_count = out.iter().filter(|v| v.rule == "name[missing]").count();
        assert_eq!(play_count, 2);
        assert_eq!(task_count, 2);
    }
}
