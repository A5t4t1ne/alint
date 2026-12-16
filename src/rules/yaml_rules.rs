//! `yaml[*]` — text-level YAML hygiene, a focused subset of what
//! ansible-lint delegates to yamllint: key duplicates, non-canonical
//! truthy spellings, implicit/explicit octal values and unresolved
//! aliases (all caught during parsing — see [`crate::yaml::loader`]),
//! trailing spaces, missing document start, missing final newline,
//! overlong lines and runs of blank lines. Each of these (besides
//! key-duplicates/truthy, which are always on) is individually
//! configurable via a project's `.yamllint` — see
//! [`crate::config::YamllintConfig`].

use crate::ansible::LintFile;
use crate::config::{Comments, EmptyLines};
use crate::fix::Fix;
use crate::rules::{Ctx, Rule};
use crate::yaml::{Pos, Span};

pub struct YamlRule;

impl Rule for YamlRule {
    fn id(&self) -> &'static str {
        "yaml"
    }

    fn description(&self) -> &'static str {
        "Violations reported by the YAML checker"
    }

    fn tags(&self) -> &'static [&'static str] {
        &["formatting", "yaml"]
    }

    fn check_file(&self, file: &LintFile, ctx: &mut Ctx) {
        // yamllint skips a file whose first line is exactly this, and any
        // file its config's `ignore:` names.
        if file.content.lines().next().is_some_and(is_disable_file)
            || file.yamllint.ignores(file.rel_path)
        {
            return;
        }
        // Only a file that mentions yamllint can hold a directive; every
        // other file skips the per-line bookkeeping entirely.
        let mut directives = file.content.contains("yamllint").then(Directives::default);

        let yamllint = file.yamllint;
        // GitHub Actions workflows key their triggers on `on:`, which YAML
        // reads as a boolean; ansible-lint drops `truthy` for any file
        // directly inside `.github/workflows/` for that reason.
        let in_workflows = file.rel_path.rsplit_once('/').is_some_and(|(dir, _)| {
            dir == ".github/workflows" || dir.ends_with("/.github/workflows")
        });
        // The loader's own finding: an alias with no anchor. The rest of
        // what it notices (duplicate keys, truthy and octal spellings) is
        // reported from the tokens below, as yamllint does.
        for warning in file.load_warnings {
            if warning.rule == "yaml[alias-unresolved]" {
                ctx.report(warning.rule, warning.span, warning.message.clone());
            }
        }

        let mut line_no: u32 = 0;
        let mut last_line_width: u32 = 0;
        // A run of blank lines is only judged once it ends, because
        // whether the limit is `max`, `max_start` or `max_end` depends on
        // where the run stops.
        let mut blank_run: Option<BlankRun> = None;
        let mut width_before_run: u32 = 0;
        let mut scan_state = ScanState::default();
        for line in file.content.lines() {
            line_no += 1;
            // Always scan, even when the rule is off: the state it
            // carries (open quotes, block scalar bodies) is what the
            // next line is read against.
            let comment = scan_comment(line, &mut scan_state);
            if let Some(directives) = &mut directives {
                directives.observe(line, comment.as_ref());
            }
            // Only meaningful on a file that is YAML: on one the parser
            // rejected, "is this a comment" has no answer worth giving,
            // and a Jinja template saved as `.yaml` is full of `{# … #}`
            // that is not YAML comment syntax at all.
            if let (false, Some(options), Some(found)) =
                (file.parse_failed, yamllint.comments, &comment)
            {
                check_comment(found, line, line_no, options, ctx);
            }
            let previous_width = last_line_width;
            last_line_width = line.chars().count() as u32;
            if let Some(limits) = yamllint.empty_lines {
                if line.is_empty() {
                    match &mut blank_run {
                        Some(run) => run.end = line_no,
                        None => {
                            width_before_run = previous_width;
                            blank_run = Some(BlankRun {
                                start: line_no,
                                end: line_no,
                            });
                        }
                    }
                } else if let Some(run) = blank_run.take() {
                    report_blank_run(&run, limits, width_before_run, false, ctx);
                }
            }
            if yamllint.trailing_spaces {
                let trimmed_end = line.trim_end();
                if trimmed_end.len() < line.len() {
                    let start = trimmed_end.chars().count() as u32;
                    ctx.report_fix(
                        "yaml[trailing-spaces]",
                        line_span(line_no, start),
                        "Trailing spaces",
                        Some(Fix::replace(
                            "Remove trailing spaces",
                            Pos {
                                line: line_no,
                                col: start,
                            },
                            Pos {
                                line: line_no,
                                col: last_line_width,
                            },
                            &line[trimmed_end.len()..],
                            "",
                        )),
                    );
                }
            }
            if let Some(max_line_length) = yamllint.line_length {
                let width = line.chars().count();
                let words = yamllint.line_length_allows_long_words
                    || yamllint.line_length_allows_inline_mappings;
                if width > max_line_length
                    && !(words && is_one_word(line))
                    && !(yamllint.line_length_allows_inline_mappings && is_inline_mapping(line))
                {
                    ctx.report(
                        "yaml[line-length]",
                        line_span(line_no, max_line_length as u32),
                        format!("Line too long ({width} > {max_line_length} characters)"),
                    );
                }
            }
        }

        // Token-level: needs the file to scan as YAML at all.
        if let (false, Some(options)) = (file.parse_failed, yamllint.indentation) {
            for (line, col, message) in super::yaml_indentation::check(file.content, options) {
                ctx.report("yaml[indentation]", line_span(line, col), message);
            }
        }

        // yamllint's token rules: needs the file to scan as YAML too.
        if let Some(stream) = (!file.parse_failed)
            .then(|| crate::yaml::tokens::scan(file.content))
            .flatten()
        {
            for problem in super::yaml_tokens::check(&stream, yamllint, file.upstream) {
                if problem.rule == "truthy" && in_workflows {
                    continue;
                }
                let at = Pos {
                    line: problem.line as u32,
                    col: problem.column.saturating_sub(1) as u32,
                };
                let fix = match problem.rule {
                    "truthy" => truthy_fix(file, at),
                    // Only for the first document: one after `...` needs
                    // its `---` there, not at the top.
                    "document-start" if problem.first_document => Some(Fix::insert(
                        "Add document start",
                        Pos { line: 1, col: 0 },
                        "---\n",
                    )),
                    _ => None,
                };
                ctx.report_fix(
                    yaml_id(problem.rule),
                    line_span(at.line, at.col),
                    problem.message,
                    fix,
                );
            }
        }
        if let Some(problem) = yamllint
            .new_lines
            .and_then(|kind| super::yaml_tokens::check_new_lines(file.content, kind))
        {
            ctx.report(
                "yaml[new-lines]",
                line_span(problem.line as u32, problem.column as u32 - 1),
                problem.message,
            );
        }

        // A run still open at this point reaches the end of the file.
        if let (Some(limits), Some(run)) = (yamllint.empty_lines, blank_run) {
            report_blank_run(
                &run,
                limits,
                width_before_run,
                file.content.ends_with('\n'),
                ctx,
            );
        }

        if yamllint.new_line_at_end_of_file
            && !file.content.is_empty()
            && !file.content.ends_with('\n')
        {
            ctx.report_fix(
                "yaml[new-line-at-end-of-file]",
                line_span(line_no.max(1), 0),
                "No new line character at the end of file",
                // Appended past the last character rather than at the
                // reported column, which points at the start of the line
                // for readability.
                Some(Fix::insert(
                    "Add a final newline",
                    Pos {
                        line: line_no.max(1),
                        col: last_line_width,
                    },
                    "\n",
                )),
            );
        }

        // A rule's own `ignore:` in `.yamllint`.
        if !yamllint.rule_ignores.is_empty() {
            ctx.retain_findings(|finding| {
                let rule = finding
                    .id
                    .strip_prefix("yaml[")
                    .and_then(|rest| rest.strip_suffix(']'))
                    .unwrap_or_default();
                !yamllint.rule_ignores(rule, file.rel_path)
            });
        }
        if let Some(directives) = directives.filter(|d| d.seen_any) {
            ctx.retain_findings(|finding| {
                !directives.suppresses(finding.id, finding.span.start.line)
            });
        }
    }
}

/// yamllint's rule ids. A `yaml[<id>]` finding is that yamllint rule's
/// problem, so these are also the names `# yamllint disable rule:<id>`
/// takes. Order is irrelevant; each id's index is its bit in a mask.
const YAMLLINT_RULES: &[&str] = &[
    "anchors",
    "braces",
    "brackets",
    "colons",
    "commas",
    "comments",
    "comments-indentation",
    "document-end",
    "document-start",
    "empty-lines",
    "empty-values",
    "float-values",
    "hyphens",
    "indentation",
    "key-duplicates",
    "key-ordering",
    "line-length",
    "new-line-at-end-of-file",
    "new-lines",
    "octal-values",
    "quoted-strings",
    "trailing-spaces",
    "truthy",
];

/// The finding id of a yamllint rule's problems.
fn yaml_id(rule: &str) -> &'static str {
    match rule {
        "anchors" => "yaml[anchors]",
        "braces" => "yaml[braces]",
        "brackets" => "yaml[brackets]",
        "colons" => "yaml[colons]",
        "commas" => "yaml[commas]",
        "comments" => "yaml[comments]",
        "comments-indentation" => "yaml[comments-indentation]",
        "document-end" => "yaml[document-end]",
        "document-start" => "yaml[document-start]",
        "empty-lines" => "yaml[empty-lines]",
        "empty-values" => "yaml[empty-values]",
        "float-values" => "yaml[float-values]",
        "hyphens" => "yaml[hyphens]",
        "indentation" => "yaml[indentation]",
        "key-duplicates" => "yaml[key-duplicates]",
        "key-ordering" => "yaml[key-ordering]",
        "line-length" => "yaml[line-length]",
        "new-line-at-end-of-file" => "yaml[new-line-at-end-of-file]",
        "new-lines" => "yaml[new-lines]",
        "octal-values" => "yaml[octal-values]",
        "quoted-strings" => "yaml[quoted-strings]",
        "trailing-spaces" => "yaml[trailing-spaces]",
        _ => "yaml[truthy]",
    }
}

const ALL_YAMLLINT_RULES: u32 = (1 << YAMLLINT_RULES.len()) - 1;

fn yamllint_rule_bit(id: &str) -> u32 {
    YAMLLINT_RULES
        .iter()
        .position(|rule| *rule == id)
        .map_or(0, |index| 1 << index)
}

/// yamllint's own `# yamllint disable-file`, honored only on line 1:
/// `^#\s*yamllint disable-file\s*$`.
fn is_disable_file(first_line: &str) -> bool {
    first_line
        .strip_prefix('#')
        .map(str::trim_start)
        .and_then(|rest| rest.strip_prefix("yamllint disable-file"))
        .is_some_and(|rest| rest.trim().is_empty())
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum DirectiveKind {
    Disable,
    DisableLine,
    Enable,
}

/// Parse one comment (from its `#` to the end of the line) as a yamllint
/// directive, returning the rules it names as a mask — every rule when it
/// names none.
///
/// yamllint's patterns are exact — `^# yamllint (disable|enable|
/// disable-line)( rule:\S+)*\s*$` — so a missing space, a trailing word
/// or `#yamllint` is an ordinary comment, not a directive. A rule id
/// yamllint does not know is ignored, like upstream's `if id in
/// self.all_rules`.
fn parse_yamllint_directive(comment: &str) -> Option<(DirectiveKind, u32)> {
    let rest = comment.strip_prefix("# yamllint ")?;
    let (kind, mut rest) = if let Some(rest) = rest.strip_prefix("disable-line") {
        (DirectiveKind::DisableLine, rest)
    } else if let Some(rest) = rest.strip_prefix("disable") {
        (DirectiveKind::Disable, rest)
    } else {
        (DirectiveKind::Enable, rest.strip_prefix("enable")?)
    };
    let mut named = false;
    let mut mask = 0;
    while let Some(after) = rest.strip_prefix(" rule:") {
        let end = after.find(char::is_whitespace).unwrap_or(after.len());
        if end == 0 {
            break;
        }
        named = true;
        mask |= yamllint_rule_bit(&after[..end]);
        rest = &after[end..];
    }
    if !rest.trim().is_empty() {
        return None;
    }
    Some((kind, if named { mask } else { ALL_YAMLLINT_RULES }))
}

/// yamllint's inline suppression, replayed line by line.
///
/// yamllint collects a line's problems and flushes them at the end of
/// the line, filtered against the directive state *as of then*: a
/// `disable`/`enable` takes effect on its own line and stays in force
/// until changed, while `disable-line` covers its own line when it
/// trails content and the *next* line when it stands alone. ansible-lint
/// runs yamllint itself, so all of this reaches its `yaml[*]` findings —
/// which is why kolla-ansible's `# yamllint disable rule:comments` on the
/// first line of `globals.yml` silenced 325 of alint's.
#[derive(Default)]
struct Directives {
    /// Per line (index = line - 1): the rules disabled for problems on it.
    per_line: Vec<u32>,
    /// State set by `disable`/`enable`.
    block: u32,
    /// A standalone `disable-line`'s rules, waiting for the next line.
    next_line: u32,
    seen_any: bool,
}

impl Directives {
    fn observe(&mut self, line: &str, comment: Option<&CommentScan>) {
        let mut this_line = std::mem::take(&mut self.next_line);
        if let Some((kind, mask)) =
            comment.and_then(|found| parse_yamllint_directive(&line[found.offset..]))
        {
            self.seen_any = true;
            match kind {
                DirectiveKind::Disable => self.block |= mask,
                DirectiveKind::Enable => self.block &= !mask,
                DirectiveKind::DisableLine => {
                    // yamllint's `Comment.is_inline()`: content before it.
                    if comment.is_some_and(|found| found.spaces_from_content.is_some()) {
                        this_line |= mask;
                    } else {
                        self.next_line |= mask;
                    }
                }
            }
        }
        self.per_line.push(self.block | this_line);
    }

    fn suppresses(&self, finding_id: &str, line: u32) -> bool {
        let Some(rule) = finding_id
            .strip_prefix("yaml[")
            .and_then(|rest| rest.strip_suffix(']'))
        else {
            return false;
        };
        let disabled = (line as usize)
            .checked_sub(1)
            .and_then(|index| self.per_line.get(index))
            .copied()
            .unwrap_or(self.block);
        disabled & yamllint_rule_bit(rule) != 0
    }
}

/// Where a real comment begins on one line.
struct CommentScan {
    /// Byte offset of the `#` within the line.
    offset: usize,
    /// Column of the `#`, counted in characters.
    column: u32,
    /// Whitespace characters between the preceding content and the `#`,
    /// or `None` when nothing but whitespace precedes it — a standalone
    /// comment, which the spacing check does not apply to.
    spaces_from_content: Option<usize>,
}

/// How a line ended, so the next one can be read in the right context.
///
/// A `#` only starts a comment when it is outside a scalar, and a line
/// on its own cannot tell: a quoted scalar can span lines, and a block
/// scalar's body is arbitrary text. Carrying this between lines is what
/// keeps `msg: "see #4"` and a `|` block full of shell comments from
/// being read as comments.
#[derive(Clone, Copy, Default)]
struct ScanState {
    /// The quote character a multi-line scalar is still inside.
    open_quote: Option<char>,
    /// Indentation of the line that opened a block scalar; its body is
    /// every following line indented further than this.
    block_parent_indent: Option<usize>,
}

/// Find the comment on `line`, updating `state` for the next one.
///
/// Errs toward silence: anything it cannot confidently read as a comment
/// is treated as content. A missed comment costs a finding; a scalar
/// mistaken for one would invent a finding about text the author never
/// wrote as a comment, which is worse.
fn scan_comment(line: &str, state: &mut ScanState) -> Option<CommentScan> {
    let indent = line.len() - line.trim_start().len();

    // Inside a block scalar's body, nothing on the line is YAML.
    if let Some(parent) = state.block_parent_indent {
        if line.trim().is_empty() || indent > parent {
            return None;
        }
        state.block_parent_indent = None;
    }

    let mut comment: Option<CommentScan> = None;
    let mut last_content_end: Option<usize> = None;
    let mut column: u32 = 0;
    let mut previous: Option<char> = None;
    let mut chars = line.char_indices();

    while let Some((offset, ch)) = chars.next() {
        match state.open_quote {
            Some('\'') => {
                if ch == '\'' {
                    // `''` is an escaped quote, not the end of the scalar.
                    if line[offset + 1..].starts_with('\'') {
                        chars.next();
                        column += 1;
                    } else {
                        state.open_quote = None;
                    }
                }
            }
            Some('"') => match ch {
                '\\' => {
                    if chars.next().is_some() {
                        column += 1;
                    }
                }
                '"' => state.open_quote = None,
                _ => {}
            },
            Some(_) => {}
            None => match ch {
                // A quote only *opens* a scalar where a scalar can
                // begin. Mid-word it is ordinary text — `Don't` is a
                // plain scalar with an apostrophe in it, and reading it
                // as an opening quote desynchronizes every line after.
                '\'' | '"' if opens_a_scalar(previous) => state.open_quote = Some(ch),
                // YAML only starts a comment at the beginning of a line
                // or after whitespace: `4#x` is the scalar `4#x`.
                '#' if last_content_end.map_or(true, |end| end < offset) => {
                    comment = Some(CommentScan {
                        offset,
                        column,
                        spaces_from_content: last_content_end
                            .map(|end| line[end..offset].chars().count()),
                    });
                    break;
                }
                _ => {}
            },
        }
        column += 1;
        previous = Some(ch);
        if !ch.is_whitespace() {
            last_content_end = Some(offset + ch.len_utf8());
        }
    }

    // A block scalar header (`|`, `>-`, `|2`) makes the rest of the
    // value opaque. Only meaningful once the line is out of any quote.
    if state.open_quote.is_none() {
        let content = match &comment {
            Some(found) => &line[..found.offset],
            None => line,
        };
        if opens_block_scalar(content) {
            state.block_parent_indent = Some(indent);
            // yamllint finds comments between tokens, and one after a
            // block scalar's header is inside the scalar's token: it is
            // neither checked nor read as a directive.
            return None;
        }
    }
    comment
}

/// Report what yamllint's `comments` rule has to say about one comment.
fn check_comment(found: &CommentScan, line: &str, line_no: u32, options: Comments, ctx: &mut Ctx) {
    if let (Some(minimum), Some(actual)) =
        (options.min_spaces_from_content, found.spaces_from_content)
    {
        if actual < minimum {
            // Spaces outside any scalar: what the file means is untouched.
            let missing = " ".repeat(minimum - actual);
            ctx.report_fix(
                "yaml[comments]",
                line_span(line_no, found.column),
                format!("Too few spaces before comment: expected {minimum}"),
                Some(Fix::insert(
                    "Add spaces before the comment",
                    Pos {
                        line: line_no,
                        col: found.column,
                    },
                    missing,
                )),
            );
        }
    }

    if !options.require_starting_space {
        return;
    }
    // `###` is one comment marker repeated, so the text starts after the
    // whole run — `### heading` is fine, `###heading` is not.
    let after_hashes = line[found.offset..].trim_start_matches('#');
    let Some(first) = after_hashes.chars().next() else {
        return;
    };
    // A shebang is not a comment anybody meant to write prose in.
    if options.ignore_shebangs && line_no == 1 && found.column == 0 && first == '!' {
        return;
    }
    if !first.is_whitespace() {
        let hashes = (line.len() - found.offset - after_hashes.len()) as u32;
        let at = Pos {
            line: line_no,
            col: found.column + hashes,
        };
        ctx.report_fix(
            "yaml[comments]",
            line_span(line_no, at.col),
            "Missing starting space in comment",
            (!space_would_activate(after_hashes))
                .then(|| Fix::insert("Add a space after `#`", at, " ")),
        );
    }
}

/// Whether a space after the `#` would turn the comment into a directive
/// that is not one now: `# yamllint disable` is read by yamllint where
/// `#yamllint disable` is not, and a vim modeline (`# vim: set ts=2`)
/// needs blank space before `vim:` unless it starts the line. The space
/// would then change what gets checked or how the file is edited, so
/// those comments are reported without a fix. (`#noqa` is a directive
/// already, with or without the space.)
fn space_would_activate(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.starts_with("yamllint")
        || ["vi:", "vim:", "vim<", "vim=", "vim>", "ex:"]
            .iter()
            .any(|marker| lower.starts_with(marker))
}

/// The repair for a truthy spelling starting at `at`: `true` or `false`
/// written the canonical way.
///
/// `True`/`FALSE` are booleans to every YAML parser, so lowercasing them
/// changes nothing anywhere. `yes`/`no`/`on`/`off` are booleans only
/// under YAML 1.1, which Ansible loads with; a YAML 1.2 reader takes
/// `yes` for a string, and would see `true` as a different value. So
/// those are rewritten only in files Ansible reads, not in the other
/// YAML a project carries (a Kubernetes manifest, a CI config).
fn truthy_fix(file: &LintFile, at: Pos) -> Option<Fix> {
    const SPELLINGS: &[(&str, &str, bool)] = &[
        ("True", "true", true),
        ("TRUE", "true", true),
        ("False", "false", true),
        ("FALSE", "false", true),
        ("yes", "true", false),
        ("Yes", "true", false),
        ("YES", "true", false),
        ("on", "true", false),
        ("On", "true", false),
        ("ON", "true", false),
        ("no", "false", false),
        ("No", "false", false),
        ("NO", "false", false),
        ("off", "false", false),
        ("Off", "false", false),
        ("OFF", "false", false),
    ];
    let line = file.content.lines().nth(at.line.checked_sub(1)? as usize)?;
    let rest: String = line.chars().skip(at.col as usize).collect();
    let (found, canonical, everywhere) = SPELLINGS.iter().find(|(spelling, _, _)| {
        rest.strip_prefix(spelling)
            .is_some_and(|after| !after.starts_with(|c: char| c.is_alphanumeric() || c == '_'))
    })?;
    if !everywhere && file.kind == crate::ansible::FileKind::Unknown {
        return None;
    }
    // A project that allows only `yes`/`no` gets no `true` from alint.
    let allowed = &file.yamllint.truthy.as_ref()?.allowed_values;
    if !allowed.iter().any(|value| value == canonical) {
        return None;
    }
    Some(Fix::replace_token(
        format!("Use `{canonical}`"),
        at,
        found,
        *canonical,
    ))
}

/// yamllint's `allow-non-breakable-words`: after the indentation — and
/// every leading `#` and the character after them, or a `-` and the
/// character after it — there is no space left to break the line at.
fn is_one_word(line: &str) -> bool {
    let rest = line.trim_start_matches(' ');
    if rest.is_empty() {
        return false;
    }
    let rest: &str = if rest.starts_with('#') {
        let after = rest.trim_start_matches('#');
        after
            .get(after.chars().next().map_or(0, char::len_utf8)..)
            .unwrap_or("")
    } else if rest.starts_with('-') {
        rest.char_indices().nth(2).map_or("", |(i, _)| &rest[i..])
    } else {
        rest
    };
    !rest.contains(' ')
}

/// yamllint's `check_inline_mapping`: the line, read as YAML on its own,
/// is a mapping in which some value is a plain scalar with no space from
/// there to the end of the line (`url: https://…`).
fn is_inline_mapping(line: &str) -> bool {
    use yaml_rust2::scanner::TokenType;
    let mut tokens = yaml_rust2::scanner::Scanner::new(line.chars());
    if !tokens
        .by_ref()
        .any(|token| matches!(token.1, TokenType::BlockMappingStart))
    {
        return false;
    }
    while let Some(token) = tokens.next() {
        if matches!(token.1, TokenType::Value) {
            // The token after a value is taken, scalar or not.
            match tokens.next() {
                Some(value) if matches!(value.1, TokenType::Scalar(..)) => {
                    return !line.chars().skip(value.0.col()).any(|c| c == ' ');
                }
                Some(_) => {}
                None => return false,
            }
        }
    }
    false
}

/// Whether a quote at this position would start a quoted scalar rather
/// than sit inside a plain one. True at the start of a line, after
/// whitespace, or directly after an indicator that introduces a value.
fn opens_a_scalar(previous: Option<char>) -> bool {
    match previous {
        None => true,
        Some(ch) => ch.is_whitespace() || matches!(ch, '-' | ':' | ',' | '[' | '{' | '?'),
    }
}

/// Whether `content` ends with a block scalar header.
fn opens_block_scalar(content: &str) -> bool {
    let token = content.split_whitespace().next_back().unwrap_or("");
    let mut rest = token.chars();
    match rest.next() {
        // An indentation indicator and a chomping indicator may follow,
        // in either order (`|2-`, `>-2`).
        Some('|') | Some('>') => rest.all(|c| c.is_ascii_digit() || c == '+' || c == '-'),
        _ => false,
    }
}

/// A maximal run of consecutive blank lines, both bounds inclusive and
/// 1-based.
struct BlankRun {
    start: u32,
    end: u32,
}

/// Judge one finished run of blank lines against the configured limits.
///
/// Mirrors yamllint's `empty-lines`: the run is reported at its *last*
/// line, and a run touching the top or the bottom of the file is measured
/// against `max_start`/`max_end` instead of `max` — with the bottom
/// winning when a file is nothing but blank lines. `at_end_of_file` says
/// the run reaches the final line *and* that line is newline-terminated,
/// which is what makes those blank lines trailing rather than the file's
/// last (unterminated) line.
fn report_blank_run(
    run: &BlankRun,
    limits: EmptyLines,
    width_before_run: u32,
    at_end_of_file: bool,
    ctx: &mut Ctx,
) {
    let count = (run.end - run.start + 1) as usize;
    let mut max = limits.max;
    if run.start == 1 {
        // A file that is a single newline is not "a blank line at the
        // top"; yamllint exempts it and so do we.
        if at_end_of_file && run.end == 1 {
            return;
        }
        max = limits.max_start;
    }
    if at_end_of_file {
        max = limits.max_end;
    }
    if count <= max {
        return;
    }

    ctx.report_fix(
        "yaml[empty-lines]",
        line_span(run.end, 0),
        format!("Too many blank lines ({count} > {max})"),
        blank_run_fix(run, count - max, width_before_run),
    );
}

/// Delete `surplus` of the run's blank lines.
///
/// The edit is expressed as the newlines between the end of the last line
/// *before* the run and the start of a line still inside it, so the range
/// always names lines that exist — deleting "from the start of the run"
/// would need the line after a trailing run, which by definition is not
/// there. A run starting at line 1 has no preceding line and falls back
/// to deleting from the top.
fn blank_run_fix(run: &BlankRun, surplus: usize, width_before_run: u32) -> Option<Fix> {
    let surplus = u32::try_from(surplus).ok()?;
    let (start, end) = if run.start >= 2 {
        (
            Pos {
                line: run.start - 1,
                col: width_before_run,
            },
            Pos {
                line: run.start - 1 + surplus,
                col: 0,
            },
        )
    } else {
        // Deleting from the very top needs a line to stop at, which only
        // exists while at least one blank line survives.
        if surplus > run.end - run.start {
            return None;
        }
        (
            Pos { line: 1, col: 0 },
            Pos {
                line: 1 + surplus,
                col: 0,
            },
        )
    };
    Some(Fix::replace(
        "Remove the extra blank lines",
        start,
        end,
        "\n".repeat(surplus as usize),
        "",
    ))
}

fn line_span(line: u32, col: u32) -> Span {
    Span::point(Pos { line, col })
}

#[cfg(test)]
mod tests {
    use crate::config::Config;
    use crate::rules::testutil::{has_rule, lint, lint_with_config};

    /// yamllint's `allow-non-breakable-words`, on unless `.yamllint`
    /// turns it off: a line that is one word after its indentation (and a
    /// leading `- ` or `# `) may run as long as it is.
    #[test]
    fn a_long_line_that_is_one_word_is_allowed() {
        let url = format!("https://example.com/{}", "x".repeat(170));
        let long = |line: &str| {
            has_rule(
                &lint("vars/main.yml", &format!("---\n{line}\n")),
                "yaml[line-length]",
            )
        };
        assert!(!long(&format!("      {url}")));
        assert!(!long(&format!("- {url}")));
        assert!(!long(&format!("# {url}")));
        assert!(!long(&format!("## {url}")));
        assert!(long(&format!("link: {url}")));
        assert!(long(&format!("# see {url}")));
        let mut config = Config::default();
        config.yamllint.line_length_allows_long_words = false;
        let off = lint_with_config("vars/main.yml", &format!("---\n- {url}\n"), &config);
        assert!(has_rule(&off, "yaml[line-length]"));
    }

    /// Lines that carry a `yaml[comments]` finding, for the scanner tests.
    fn comment_lines(src: &str) -> Vec<u32> {
        lint("roles/r/tasks/main.yml", src)
            .into_iter()
            .filter(|(id, _)| id == "yaml[comments]")
            .map(|(_, line)| line)
            .collect()
    }

    #[test]
    fn comment_spacing_and_starting_space() {
        // The default is ansible-lint's overlay: one space is enough.
        assert!(comment_lines("a: 1 # ok\n").is_empty());
        assert_eq!(
            comment_lines("a: 1# not a comment at all\n"),
            Vec::<u32>::new()
        );
        assert_eq!(comment_lines("a: 1 #squashed\n"), vec![1]);
        assert_eq!(comment_lines("#squashed standalone\n"), vec![1]);
        // A run of hashes is one marker: `### x` is fine, `###x` is not.
        assert!(comment_lines("a: 1 ### spaced\n").is_empty());
        assert_eq!(comment_lines("a: 1 ###squashed\n"), vec![1]);
        // A shebang is not prose.
        assert!(comment_lines("#!/usr/bin/env ansible-playbook\n").is_empty());
        assert_eq!(comment_lines("a: 1\n#!not-line-one\n"), vec![2]);
    }

    #[test]
    fn a_hash_inside_a_scalar_is_not_a_comment() {
        // Quoted, on one line...
        assert!(comment_lines("a: \"see #4 for why\"\n").is_empty());
        assert!(comment_lines("a: 'see #4 for why'\n").is_empty());
        // ...and spanning several, which is what makes the scanner carry
        // state between lines at all.
        assert!(comment_lines("a: 'opens here\n  and closes #4 here'\n").is_empty());
        // An apostrophe in a plain scalar is text, not an opening quote;
        // reading it as one desynchronizes every line that follows.
        assert!(comment_lines("a: Don't panic\nb: 2  # fine\n").is_empty());
        assert_eq!(comment_lines("a: Don't panic\nb: 2 #squashed\n"), vec![2]);
    }

    #[test]
    fn a_block_scalar_body_is_not_scanned() {
        let src = "\
a: |
  # this is shell, not YAML
  echo hi #still shell
b: 2
";
        assert!(comment_lines(src).is_empty());
        // The body ends where the indentation returns.
        assert_eq!(comment_lines("a: |\n  echo hi\nb: 2 #squashed\n"), vec![3]);
        // Headers with indentation and chomping indicators count too.
        assert!(comment_lines("a: >-\n  text #not a comment\n").is_empty());
        assert!(comment_lines("a: |2\n   text #not a comment\n").is_empty());
        // yamllint does not see a comment on the header line either.
        assert!(comment_lines("a: > #note\n  text\n").is_empty());
    }

    #[test]
    fn comment_options_come_from_yamllint_config() {
        let mut config = Config::default();
        config.yamllint.comments = Some(crate::config::Comments {
            min_spaces_from_content: Some(2),
            ..Default::default()
        });
        let two_spaces = |src: &str| {
            lint_with_config("roles/r/tasks/main.yml", src, &config)
                .into_iter()
                .any(|(id, _)| id == "yaml[comments]")
        };
        assert!(two_spaces("a: 1 # one space\n"));
        assert!(!two_spaces("a: 1  # two spaces\n"));

        // ...and the rule can be turned off entirely.
        let mut off = Config::default();
        off.yamllint.comments = None;
        assert!(
            !lint_with_config("roles/r/tasks/main.yml", "a: 1 #x\n", &off)
                .into_iter()
                .any(|(id, _)| id == "yaml[comments]")
        );
    }

    /// The loader always emits the warning; whether `yaml_rules` reports
    /// it is what `.yamllint`'s `truthy` key controls, end to end.
    #[test]
    fn truthy_is_silenced_by_config() {
        let src = "a: 1\nb: yes\n";
        let on = lint("roles/r/tasks/main.yml", src);
        assert!(has_rule(&on, "yaml[truthy]"));

        let mut config = Config::default();
        config.yamllint.truthy = None;
        let off = lint_with_config("roles/r/tasks/main.yml", src, &config);
        assert!(!off.iter().any(|(id, _)| id == "yaml[truthy]"));
    }

    #[test]
    fn text_level_findings() {
        let src = "- name: T   \n  ansible.builtin.ping:";
        let results = lint("roles/r/tasks/main.yml", src);
        assert!(has_rule(&results, "yaml[trailing-spaces]"));
        assert!(has_rule(&results, "yaml[new-line-at-end-of-file]"));
        // document-start is off by default, matching ansible-lint's own
        // yamllint overlay (`document-start: disable`).
        assert!(!has_rule(&results, "yaml[document-start]"));
    }

    #[test]
    fn document_start_flagged_when_enabled_via_yamllint_config() {
        let mut config = Config::default();
        config.yamllint.document_start = Some(true);
        let src = "- name: T\n  ansible.builtin.ping:\n";
        let results = lint_with_config("roles/r/tasks/main.yml", src, &config);
        assert!(has_rule(&results, "yaml[document-start]"));

        let src_with_marker = "---\n- name: T\n  ansible.builtin.ping:\n";
        let clean = lint_with_config("roles/r/tasks/main.yml", src_with_marker, &config);
        assert!(!has_rule(&clean, "yaml[document-start]"));
    }

    #[test]
    fn blank_lines_are_measured_where_the_run_ends() {
        // yamllint reports a run of blank lines once, at its last line,
        // and against the limit for where the run sits: none at either
        // end of the file, two in the body.
        let trailing = lint("roles/r/tasks/main.yml", "---\na: 1\n\n\n");
        assert_eq!(
            trailing
                .iter()
                .filter(|(id, _)| id == "yaml[empty-lines]")
                .map(|(_, line)| *line)
                .collect::<Vec<_>>(),
            vec![4],
        );

        let leading = lint("roles/r/tasks/main.yml", "\n\n---\na: 1\n");
        assert!(has_rule(&leading, "yaml[empty-lines]"));

        // Two blank lines in the body are allowed; three are not.
        let two = lint("roles/r/tasks/main.yml", "---\na: 1\n\n\nb: 2\n");
        assert!(!has_rule(&two, "yaml[empty-lines]"));
        let three = lint("roles/r/tasks/main.yml", "---\na: 1\n\n\n\nb: 2\n");
        assert!(has_rule(&three, "yaml[empty-lines]"));
    }

    #[test]
    fn a_file_that_is_one_newline_is_not_a_blank_line() {
        // yamllint exempts it explicitly: the newline is the terminator
        // of an empty file, not a blank line in one.
        assert!(!has_rule(
            &lint("roles/r/tasks/main.yml", "\n"),
            "yaml[empty-lines]"
        ));
        assert!(!has_rule(
            &lint("roles/r/tasks/main.yml", ""),
            "yaml[empty-lines]"
        ));
    }

    #[test]
    fn blank_lines_can_be_reconfigured_and_disabled() {
        let mut config = Config::default();
        config.yamllint.empty_lines = None;
        let src = "---\na: 1\n\n\n\n\nb: 2\n";
        assert!(!has_rule(
            &lint_with_config("roles/r/tasks/main.yml", src, &config),
            "yaml[empty-lines]"
        ));

        config.yamllint.empty_lines = Some(crate::config::EmptyLines {
            max: 4,
            max_start: 0,
            max_end: 0,
        });
        assert!(!has_rule(
            &lint_with_config("roles/r/tasks/main.yml", src, &config),
            "yaml[empty-lines]"
        ));
    }

    #[test]
    fn clean_file_reports_nothing() {
        let src = "---\n- name: T\n  ansible.builtin.ping:\n";
        let results = lint("roles/r/tasks/main.yml", src);
        assert!(results.iter().all(|(id, _)| !id.starts_with("yaml[")));
    }

    #[test]
    fn duplicate_keys_surface_from_loader() {
        let src = "---\n- name: T\n  ansible.builtin.ping:\n  when: a\n  when: b\n";
        let results = lint("roles/r/tasks/main.yml", src);
        assert!(has_rule(&results, "yaml[key-duplicates]"));
    }

    #[test]
    fn truthy_values_surface_from_loader() {
        let src = "---\n- name: T\n  ansible.builtin.service:\n    name: x\n    enabled: yes\n";
        let results = lint("roles/r/tasks/main.yml", src);
        assert!(has_rule(&results, "yaml[truthy]"));
    }

    #[test]
    fn implicit_and_explicit_octal_values_surface_from_loader() {
        let src = "---\n- name: T\n  ansible.builtin.file:\n    path: /b\n    mode: 0755\n";
        let results = lint("roles/r/tasks/main.yml", src);
        assert!(has_rule(&results, "yaml[octal-values]"));

        let src_explicit =
            "---\n- name: T\n  ansible.builtin.file:\n    path: /b\n    mode: 0o755\n";
        let results_explicit = lint("roles/r/tasks/main.yml", src_explicit);
        assert!(has_rule(&results_explicit, "yaml[octal-values]"));

        // Quoting sidesteps the check entirely, same as risky-octal.
        let quoted = "---\n- name: T\n  ansible.builtin.file:\n    path: /b\n    mode: '0755'\n";
        let quoted_results = lint("roles/r/tasks/main.yml", quoted);
        assert!(!has_rule(&quoted_results, "yaml[octal-values]"));
    }

    #[test]
    fn octal_values_sub_checks_are_independently_configurable() {
        let mut config = Config::default();
        config.yamllint.forbid_explicit_octal = false;
        let src = "---\n- name: T\n  ansible.builtin.file:\n    path: /b\n    mode: 0o755\n";
        let results = lint_with_config("roles/r/tasks/main.yml", src, &config);
        assert!(!has_rule(&results, "yaml[octal-values]"));

        config.yamllint.forbid_implicit_octal = false;
        config.yamllint.forbid_explicit_octal = true;
        let src_implicit =
            "---\n- name: T\n  ansible.builtin.file:\n    path: /b\n    mode: 0755\n";
        let results_implicit = lint_with_config("roles/r/tasks/main.yml", src_implicit, &config);
        assert!(!has_rule(&results_implicit, "yaml[octal-values]"));
    }

    /// Replays yamllint's directive semantics; the expected lines are
    /// what yamllint itself reports for this exact file.
    #[test]
    fn yamllint_directives_are_honored() {
        let src = "---\n\
                   # yamllint disable rule:comments\n\
                   a: 1 #x\n\
                   # yamllint enable rule:comments\n\
                   b: 2 #y\n\
                   # yamllint disable-line rule:comments\n\
                   d: 4 #w\n\
                   e: 5 #v\n\
                   # yamllint disable\n\
                   f: 6 #u\n\
                   # yamllint enable rule:comments\n\
                   g: 7 #t\n\
                   h: 8     \n\
                   # yamllint enable\n\
                   i: 9 #s  # yamllint disable-line rule:comments\n\
                   j: 10 # yamllint disable-line rule:trailing-spaces   \n\
                   k: 11 #r\n\
                   # yamllint disable rule:comments extra\n\
                   l: 12 #q\n\
                   #yamllint disable\n\
                   m: 13 #p\n";
        // 3: disabled; 7: standalone disable-line reaches the next line
        // only; 10: blanket disable; 13: trailing spaces still under the
        // blanket disable after `enable rule:comments`; 15: the directive
        // is not the line's comment (`#s` is); 16: inline disable-line;
        // 19/21: not directives at all (trailing word, missing space).
        assert_eq!(comment_lines(src), vec![5, 8, 12, 15, 17, 19, 20, 21]);
        let results = lint("roles/r/tasks/main.yml", src);
        assert!(!has_rule(&results, "yaml[trailing-spaces]"));
    }

    #[test]
    fn truthy_is_not_reported_in_github_workflows() {
        let src = "---\non:\n  push:\n";
        assert!(!has_rule(
            &lint(".github/workflows/ci.yml", src),
            "yaml[truthy]"
        ));
        assert!(!has_rule(
            &lint("sub/.github/workflows/ci.yml", src),
            "yaml[truthy]"
        ));
        // Only directly inside it, as upstream checks the parent dir.
        assert!(has_rule(
            &lint(".github/workflows/x/ci.yml", src),
            "yaml[truthy]"
        ));
        assert!(has_rule(&lint("ci.yml", src), "yaml[truthy]"));
    }

    #[test]
    fn yamllint_disable_file_only_counts_on_the_first_line() {
        let off = lint(
            "roles/r/tasks/main.yml",
            "# yamllint disable-file\na: 1 #x\n",
        );
        // Only yamllint's own checks are off.
        assert!(off.iter().all(|(id, _)| !id.starts_with("yaml")), "{off:?}");
        let on = lint(
            "roles/r/tasks/main.yml",
            "---\n# yamllint disable-file\na: 1 #x\n",
        );
        assert!(has_rule(&on, "yaml[comments]"));
    }

    #[test]
    fn a_directive_disables_only_the_rules_it_names() {
        let src = "---\n# yamllint disable rule:line-length\na: 1 #x\n";
        assert_eq!(comment_lines(src), vec![3]);
    }
}
#[cfg(test)]
mod inline_mapping_tests {
    #[test]
    fn inline_mappings_as_yamllint_reads_them() {
        assert!(super::is_inline_mapping("  url: https://example.com/x"));
        assert!(super::is_inline_mapping(
            "    data: {'top_level_key': {'nested_key': 'do_not_convert'}}"
        ));
        assert!(!super::is_inline_mapping("  key: two words"));
        assert!(!super::is_inline_mapping("  - just a list item"));
    }
}
