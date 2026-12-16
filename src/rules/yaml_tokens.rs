//! yamllint's token and comment rules, ported line for line.
//!
//! Each rule here is yamllint's `check(conf, token, prev, next, nextnext,
//! context)` (or `check(conf, comment)`), run over the same tokens with
//! the same marks — [`crate::yaml::tokens`] puts them where PyYAML does —
//! so a rule reads like its Python and reports what it reports. Problems
//! carry yamllint's 1-based line and column.
//!
//! `indentation` has its own module ([`super::yaml_indentation`]), and the
//! rules yamllint runs on lines (`line-length`, `trailing-spaces`,
//! `empty-lines`, `comments`, …) are in [`super::yaml_rules`].

use std::sync::OnceLock;

use yaml_rust2::scanner::{Scanner, TScalarStyle, TokenType};

use super::schema::regex::Regex;
use crate::config::{FlowSpacing, Forbid, NewLines, QuotedStrings, Required, YamllintConfig};
use crate::upstream::Upstream;
use crate::yaml::tokens::{Stream, Token};

/// One problem, as yamllint reports it: 1-based line and column.
#[derive(Debug, PartialEq, Eq)]
pub struct Problem {
    pub line: usize,
    pub column: usize,
    pub rule: &'static str,
    pub message: String,
    /// A missing `---` before the file's first document.
    pub first_document: bool,
}

fn problem(line: usize, column: usize, rule: &'static str, message: impl Into<String>) -> Problem {
    Problem {
        line,
        column,
        rule,
        message: message.into(),
        first_document: false,
    }
}

/// The token rules' problems in `stream`.
pub fn check(stream: &Stream, config: &YamllintConfig, upstream: Upstream) -> Vec<Problem> {
    let mut rules = Rules {
        stream,
        config,
        upstream,
        problems: Vec::new(),
        anchors: Vec::new(),
        key_stack: Vec::new(),
        order_stack: Vec::new(),
        yaml_1_2: false,
        flow_nesting: 0,
        consistent_quote: None,
    };
    let tokens = &stream.tokens;
    for i in 0..tokens.len() {
        let token = &tokens[i];
        let prev = i.checked_sub(1).map(|p| &tokens[p]);
        let next = tokens.get(i + 1);
        rules.token(token, prev, next);
        if config.comments_indentation {
            rules.comments_between(token, next);
        }
    }
    rules.problems
}

/// `new-lines`: only the first line break is looked at.
pub fn check_new_lines(content: &str, kind: NewLines) -> Option<Problem> {
    let expected = match kind {
        NewLines::Unix => "\n",
        NewLines::Dos => "\r\n",
        NewLines::Platform if cfg!(windows) => "\r\n",
        NewLines::Platform => "\n",
    };
    let first = content.find('\n')?;
    let end = if first > 0 && content.as_bytes()[first - 1] == b'\r' {
        first - 1
    } else {
        first
    };
    if content[end..].starts_with(expected) {
        return None;
    }
    let shown = if expected == "\n" { "\\n" } else { "\\r\\n" };
    Some(problem(
        1,
        content[..end].chars().count() + 1,
        "new-lines",
        format!("Wrong new line character: expected {shown}"),
    ))
}

struct Rules<'a> {
    stream: &'a Stream,
    config: &'a YamllintConfig,
    upstream: Upstream,
    problems: Vec<Problem>,
    /// `anchors`: name, line, column, used — in the order declared.
    anchors: Vec<(String, usize, usize, bool)>,
    /// `key-duplicates`: open collections, with a mapping's keys so far.
    key_stack: Vec<Option<Vec<String>>>,
    /// `key-ordering`: the same, kept separately as yamllint does.
    order_stack: Vec<Option<Vec<String>>>,
    /// `truthy`: a `%YAML 1.2` directive is in force.
    yaml_1_2: bool,
    /// `quoted-strings`: how deep in flow collections.
    flow_nesting: i64,
    /// `quoted-strings` with `quote-type: consistent`: the first style.
    consistent_quote: Option<TScalarStyle>,
}

fn is(token: Option<&Token>, f: fn(&TokenType) -> bool) -> bool {
    token.is_some_and(|t| f(&t.ty))
}

impl Rules<'_> {
    fn push(&mut self, line: usize, column: usize, rule: &'static str, message: impl Into<String>) {
        self.problems.push(problem(line, column, rule, message));
    }

    fn token(&mut self, token: &Token, prev: Option<&Token>, next: Option<&Token>) {
        let config = self.config;
        if let Some(anchors) = config.anchors {
            self.anchors(token, next, anchors);
        }
        if let Some(spacing) = config.braces {
            self.flow(token, prev, next, spacing, true);
        }
        if let Some(spacing) = config.brackets {
            self.flow(token, prev, next, spacing, false);
        }
        if let Some(colons) = config.colons {
            self.colons(
                token,
                prev,
                next,
                colons.max_spaces_before,
                colons.max_spaces_after,
            );
        }
        if let Some(commas) = config.commas {
            self.commas(token, prev, next, commas);
        }
        if let Some(present) = config.document_end {
            self.document_end(token, prev, present);
        }
        if let Some(true) = config.document_start {
            let starts = is(prev, |t| {
                matches!(
                    t,
                    TokenType::StreamStart(_)
                        | TokenType::DocumentEnd
                        | TokenType::VersionDirective(..)
                        | TokenType::TagDirective(..)
                )
            });
            if starts
                && !matches!(
                    token.ty,
                    TokenType::DocumentStart
                        | TokenType::VersionDirective(..)
                        | TokenType::TagDirective(..)
                        | TokenType::StreamEnd
                )
            {
                let mut missing = problem(
                    token.start.line + 1,
                    1,
                    "document-start",
                    "Missing document start \"---\"",
                );
                missing.first_document = is(prev, |t| matches!(t, TokenType::StreamStart(_)));
                self.problems.push(missing);
            }
        }
        if let Some(false) = config.document_start {
            if matches!(token.ty, TokenType::DocumentStart) {
                self.push(
                    token.start.line + 1,
                    token.start.column + 1,
                    "document-start",
                    "Found forbidden document start \"---\"",
                );
            }
        }
        if let Some(empty) = config.empty_values {
            self.empty_values(token, next, empty);
        }
        if config.float_values.is_some() {
            self.float_values(token, prev);
        }
        if let Some(max) = config.hyphens {
            if matches!(token.ty, TokenType::BlockEntry) {
                if let Some(p) =
                    spaces_after(token, next, -1, max, "", "Too many spaces after hyphen")
                {
                    self.push(p.0, p.1, "hyphens", p.2);
                }
            }
        }
        if let Some(merge_keys) = config.key_duplicates {
            self.key_duplicates(token, next, merge_keys);
        }
        if let Some(ignored) = &config.key_ordering {
            self.key_ordering(token, next, ignored);
        }
        if config.forbid_implicit_octal || config.forbid_explicit_octal {
            self.octal_values(token, prev);
        }
        if let Some(quoted) = &config.quoted_strings {
            self.quoted_strings(token, prev, quoted);
        }
        if config.truthy.is_some() {
            self.truthy(token, prev);
        }
    }

    fn anchors(&mut self, token: &Token, next: Option<&Token>, conf: crate::config::Anchors) {
        let any = conf.forbid_undeclared_aliases
            || conf.forbid_duplicated_anchors
            || conf.forbid_unused_anchors;
        if any
            && matches!(
                token.ty,
                TokenType::StreamStart(_) | TokenType::DocumentStart | TokenType::DocumentEnd
            )
        {
            self.anchors.clear();
        }
        if let TokenType::Alias(name) = &token.ty {
            if conf.forbid_undeclared_aliases && !self.anchors.iter().any(|a| &a.0 == name) {
                self.push(
                    token.start.line + 1,
                    token.start.column + 1,
                    "anchors",
                    format!("Found undeclared alias \"{name}\""),
                );
            }
        }
        if let TokenType::Anchor(name) = &token.ty {
            if conf.forbid_duplicated_anchors && self.anchors.iter().any(|a| &a.0 == name) {
                self.push(
                    token.start.line + 1,
                    token.start.column + 1,
                    "anchors",
                    format!("Found duplicated anchor \"{name}\""),
                );
            }
        }
        if conf.forbid_unused_anchors {
            if is(next, |t| {
                matches!(
                    t,
                    TokenType::StreamEnd | TokenType::DocumentStart | TokenType::DocumentEnd
                )
            }) {
                let unused: Vec<Problem> = self
                    .anchors
                    .iter()
                    .filter(|a| !a.3)
                    .map(|a| {
                        problem(
                            a.1 + 1,
                            a.2 + 1,
                            "anchors",
                            format!("Found unused anchor \"{}\"", a.0),
                        )
                    })
                    .collect();
                self.problems.extend(unused);
            } else if let TokenType::Alias(name) = &token.ty {
                if let Some(anchor) = self.anchors.iter_mut().find(|a| &a.0 == name) {
                    anchor.3 = true;
                }
            }
        }
        if any {
            if let TokenType::Anchor(name) = &token.ty {
                let entry = (name.clone(), token.start.line, token.start.column, false);
                // A Python dict keeps a re-declared key where it was.
                match self.anchors.iter_mut().find(|a| &a.0 == name) {
                    Some(existing) => *existing = entry,
                    None => self.anchors.push(entry),
                }
            }
        }
    }

    /// `braces` (`mapping`) or `brackets`.
    fn flow(
        &mut self,
        token: &Token,
        prev: Option<&Token>,
        next: Option<&Token>,
        conf: FlowSpacing,
        mapping: bool,
    ) {
        let (rule, what, noun) = if mapping {
            ("braces", "flow mapping", "braces")
        } else {
            ("brackets", "flow sequence", "brackets")
        };
        let (opens, closes) = match token.ty {
            TokenType::FlowMappingStart if mapping => (true, false),
            TokenType::FlowMappingEnd if mapping => (false, true),
            TokenType::FlowSequenceStart if !mapping => (true, false),
            TokenType::FlowSequenceEnd if !mapping => (false, true),
            _ => (false, false),
        };
        let next_closes = next.is_some_and(|n| {
            if mapping {
                matches!(n.ty, TokenType::FlowMappingEnd)
            } else {
                matches!(n.ty, TokenType::FlowSequenceEnd)
            }
        });
        let prev_opens = prev.is_some_and(|p| {
            if mapping {
                matches!(p.ty, TokenType::FlowMappingStart)
            } else {
                matches!(p.ty, TokenType::FlowSequenceStart)
            }
        });
        if opens && conf.forbid == Forbid::Yes
            || opens && conf.forbid == Forbid::NonEmpty && !next_closes
        {
            self.push(
                token.start.line + 1,
                token.end.column + 1,
                rule,
                format!("Forbidden {what}"),
            );
        } else if opens && next_closes {
            let min = if conf.min_spaces_inside_empty != -1 {
                conf.min_spaces_inside_empty
            } else {
                conf.min_spaces_inside
            };
            let max = if conf.max_spaces_inside_empty != -1 {
                conf.max_spaces_inside_empty
            } else {
                conf.max_spaces_inside
            };
            if let Some(p) = spaces_after(
                token,
                next,
                min,
                max,
                &format!("Too few spaces inside empty {noun}"),
                &format!("Too many spaces inside empty {noun}"),
            ) {
                self.push(p.0, p.1, rule, p.2);
            }
        } else if opens {
            if let Some(p) = spaces_after(
                token,
                next,
                conf.min_spaces_inside,
                conf.max_spaces_inside,
                &format!("Too few spaces inside {noun}"),
                &format!("Too many spaces inside {noun}"),
            ) {
                self.push(p.0, p.1, rule, p.2);
            }
        } else if closes && !prev_opens {
            if let Some(p) = spaces_before(
                self.stream,
                token,
                prev,
                conf.min_spaces_inside,
                conf.max_spaces_inside,
                &format!("Too few spaces inside {noun}"),
                &format!("Too many spaces inside {noun}"),
            ) {
                self.push(p.0, p.1, rule, p.2);
            }
        }
    }

    fn colons(
        &mut self,
        token: &Token,
        prev: Option<&Token>,
        next: Option<&Token>,
        max_before: i64,
        max_after: i64,
    ) {
        let after_alias = prev.is_some_and(|p| {
            matches!(p.ty, TokenType::Alias(_)) && token.start.pointer == p.end.pointer + 1
        });
        if matches!(token.ty, TokenType::Value) && !after_alias {
            if let Some(p) = spaces_before(
                self.stream,
                token,
                prev,
                -1,
                max_before,
                "",
                "Too many spaces before colon",
            ) {
                self.push(p.0, p.1, "colons", p.2);
            }
            if let Some(p) = spaces_after(
                token,
                next,
                -1,
                max_after,
                "",
                "Too many spaces after colon",
            ) {
                self.push(p.0, p.1, "colons", p.2);
            }
        }
        if matches!(token.ty, TokenType::Key) && token.start.pointer < token.end.pointer {
            if let Some(p) = spaces_after(
                token,
                next,
                -1,
                max_after,
                "",
                "Too many spaces after question mark",
            ) {
                self.push(p.0, p.1, "colons", p.2);
            }
        }
    }

    fn commas(
        &mut self,
        token: &Token,
        prev: Option<&Token>,
        next: Option<&Token>,
        conf: crate::config::Commas,
    ) {
        if !matches!(token.ty, TokenType::FlowEntry) {
            return;
        }
        match prev {
            Some(prev) if conf.max_spaces_before != -1 && prev.end.line < token.start.line => {
                self.push(
                    token.start.line + 1,
                    token.start.column.max(1),
                    "commas",
                    "Too many spaces before comma",
                );
            }
            _ => {
                if let Some(p) = spaces_before(
                    self.stream,
                    token,
                    prev,
                    -1,
                    conf.max_spaces_before,
                    "",
                    "Too many spaces before comma",
                ) {
                    self.push(p.0, p.1, "commas", p.2);
                }
            }
        }
        if let Some(p) = spaces_after(
            token,
            next,
            conf.min_spaces_after,
            conf.max_spaces_after,
            "Too few spaces after comma",
            "Too many spaces after comma",
        ) {
            self.push(p.0, p.1, "commas", p.2);
        }
    }

    fn document_end(&mut self, token: &Token, prev: Option<&Token>, present: bool) {
        if present {
            let prev_ends = is(prev, |t| {
                matches!(t, TokenType::DocumentEnd | TokenType::StreamStart(_))
            });
            let prev_directive = is(prev, |t| {
                matches!(
                    t,
                    TokenType::VersionDirective(..) | TokenType::TagDirective(..)
                )
            });
            if matches!(token.ty, TokenType::StreamEnd) && !prev_ends {
                self.push(
                    token.start.line.max(1),
                    1,
                    "document-end",
                    "Missing document end \"...\"",
                );
            } else if matches!(token.ty, TokenType::DocumentStart) && !(prev_ends || prev_directive)
            {
                self.push(
                    token.start.line + 1,
                    1,
                    "document-end",
                    "Missing document end \"...\"",
                );
            }
        } else if matches!(token.ty, TokenType::DocumentEnd) {
            self.push(
                token.start.line + 1,
                token.start.column + 1,
                "document-end",
                "Found forbidden document end \"...\"",
            );
        }
    }

    fn empty_values(
        &mut self,
        token: &Token,
        next: Option<&Token>,
        conf: crate::config::EmptyValues,
    ) {
        let at = (token.start.line + 1, token.end.column + 1);
        if conf.forbid_in_block_mappings
            && matches!(token.ty, TokenType::Value)
            && is(next, |t| matches!(t, TokenType::Key | TokenType::BlockEnd))
        {
            self.push(at.0, at.1, "empty-values", "Empty value in block mapping");
        }
        if conf.forbid_in_flow_mappings
            && matches!(token.ty, TokenType::Value)
            && is(next, |t| {
                matches!(t, TokenType::FlowEntry | TokenType::FlowMappingEnd)
            })
        {
            self.push(at.0, at.1, "empty-values", "Empty value in flow mapping");
        }
        if conf.forbid_in_block_sequences
            && matches!(token.ty, TokenType::BlockEntry)
            && is(next, |t| {
                matches!(
                    t,
                    TokenType::Key | TokenType::BlockEnd | TokenType::BlockEntry
                )
            })
        {
            self.push(at.0, at.1, "empty-values", "Empty value in block sequence");
        }
    }

    fn float_values(&mut self, token: &Token, prev: Option<&Token>) {
        let Some(conf) = self.config.float_values else {
            return;
        };
        if prev.is_some_and(Token::is_tag) {
            return;
        }
        let Some(value) = token.plain() else { return };
        let patterns = float_patterns();
        let at = (token.start.line + 1, token.start.column + 1);
        if conf.forbid_nan && patterns.nan.matches_start(value) {
            self.push(
                at.0,
                at.1,
                "float-values",
                format!("Forbidden not a number value \"{value}\""),
            );
        }
        if conf.forbid_inf && patterns.inf.matches_start(value) {
            self.push(
                at.0,
                at.1,
                "float-values",
                format!("Forbidden infinite value \"{value}\""),
            );
        }
        if conf.forbid_scientific_notation && patterns.scientific.matches_start(value) {
            self.push(
                at.0,
                at.1,
                "float-values",
                format!("Forbidden scientific notation \"{value}\""),
            );
        }
        if conf.require_numeral_before_decimal && patterns.no_numeral.matches_start(value) {
            self.push(
                at.0,
                at.1,
                "float-values",
                format!("Forbidden decimal missing 0 prefix \"{value}\""),
            );
        }
    }

    fn key_duplicates(&mut self, token: &Token, next: Option<&Token>, merge_keys: bool) {
        if let Some((key, at)) = track_keys(&mut self.key_stack, token, next) {
            let Some(Some(keys)) = self.key_stack.last_mut() else {
                return;
            };
            if keys.contains(&key) && (key != "<<" || merge_keys) {
                self.push(
                    at.0,
                    at.1,
                    "key-duplicates",
                    format!("Duplication of key \"{key}\" in mapping"),
                );
            } else {
                keys.push(key);
            }
        }
    }

    fn key_ordering(&mut self, token: &Token, next: Option<&Token>, ignored: &[String]) {
        if let Some((key, at)) = track_keys(&mut self.order_stack, token, next) {
            if ignored
                .iter()
                .any(|pattern| Regex::new(pattern).is_ok_and(|regex| regex.search(&key)))
            {
                return;
            }
            let Some(Some(keys)) = self.order_stack.last_mut() else {
                return;
            };
            // Python's `strcoll` in the C locale compares code points.
            if keys.iter().any(|earlier| key.as_str() < earlier.as_str()) {
                self.push(
                    at.0,
                    at.1,
                    "key-ordering",
                    format!("Wrong ordering of key \"{key}\" in mapping"),
                );
            } else {
                keys.push(key);
            }
        }
    }

    fn octal_values(&mut self, token: &Token, prev: Option<&Token>) {
        if prev.is_some_and(Token::is_tag) {
            return;
        }
        let Some(value) = token.plain() else { return };
        let octal =
            |digits: &str| !digits.is_empty() && digits.bytes().all(|b| (b'0'..=b'7').contains(&b));
        // yamllint reports at the end of the number; alint at its start,
        // where an editor puts the squiggle.
        let at = (token.start.line + 1, token.start.column + 1);
        if self.config.forbid_implicit_octal
            && value.len() > 1
            && value.bytes().all(|b| b.is_ascii_digit())
            && value.starts_with('0')
            && octal(&value[1..])
        {
            self.push(
                at.0,
                at.1,
                "octal-values",
                format!("Forbidden implicit octal value \"{value}\""),
            );
        }
        if self.config.forbid_explicit_octal
            && value.len() > 2
            && value.starts_with("0o")
            && octal(&value[2..])
        {
            self.push(
                at.0,
                at.1,
                "octal-values",
                format!("Forbidden explicit octal value \"{value}\""),
            );
        }
    }

    fn truthy(&mut self, token: &Token, prev: Option<&Token>) {
        let Some(conf) = &self.config.truthy else {
            return;
        };
        // `%YAML 1.2` narrowing the check came with yamllint 1.34.
        if self.upstream > Upstream::V6 {
            match token.ty {
                TokenType::VersionDirective(major, minor) => {
                    self.yaml_1_2 = (major, minor) == (1, 2);
                }
                TokenType::DocumentEnd => self.yaml_1_2 = false,
                _ => {}
            }
        }
        if prev.is_some_and(Token::is_tag) {
            return;
        }
        if !conf.check_keys && is(prev, |t| matches!(t, TokenType::Key)) && token.is_scalar() {
            return;
        }
        let Some(value) = token.plain() else { return };
        let candidates: &[&str] = if self.yaml_1_2 {
            &["TRUE", "True", "true", "FALSE", "False", "false"]
        } else {
            &[
                "YES", "Yes", "yes", "NO", "No", "no", "TRUE", "True", "true", "FALSE", "False",
                "false", "ON", "On", "on", "OFF", "Off", "off",
            ]
        };
        if candidates.contains(&value) && !conf.allowed_values.iter().any(|v| v == value) {
            let mut allowed = conf.allowed_values.clone();
            allowed.sort();
            allowed.dedup();
            self.push(
                token.start.line + 1,
                token.start.column + 1,
                "truthy",
                format!(
                    "Truthy value should be one of [{}] (found `{value}`)",
                    allowed.join(", ")
                ),
            );
        }
    }

    fn quoted_strings(&mut self, token: &Token, prev: Option<&Token>, conf: &QuotedStrings) {
        match token.ty {
            TokenType::FlowMappingStart | TokenType::FlowSequenceStart => self.flow_nesting += 1,
            TokenType::FlowMappingEnd | TokenType::FlowSequenceEnd => self.flow_nesting -= 1,
            _ => {}
        }
        let TokenType::Scalar(style, value) = &token.ty else {
            return;
        };
        let Some(prev) = prev else { return };
        if !matches!(
            prev.ty,
            TokenType::BlockEntry
                | TokenType::FlowEntry
                | TokenType::FlowSequenceStart
                | TokenType::Tag(..)
                | TokenType::Value
                | TokenType::Key
        ) {
            return;
        }
        let key = matches!(prev.ty, TokenType::Key);
        if key && !conf.check_keys {
            return;
        }
        // Explicit types, `!!str x` or `!!int 42`, are left alone.
        if let TokenType::Tag(handle, _) = &prev.ty {
            if handle == "!!" {
                return;
            }
        }
        let is_str = resolves_to_str(value);
        let plain = *style == TScalarStyle::Plain;
        if plain && !is_str {
            return;
        }
        if matches!(style, TScalarStyle::Literal | TScalarStyle::Folded) {
            return;
        }
        let node = if key { "key" } else { "value" };
        let quote_type = conf.quote_type.as_str();
        let matches_type = |this: &mut Self| this.quote_match(quote_type, *style);
        let quoted_quotes = conf.allow_quoted_quotes
            && match style {
                TScalarStyle::SingleQuoted => value.contains('"'),
                TScalarStyle::DoubleQuoted => value.contains('\''),
                _ => false,
            };
        let search = |patterns: &[String]| {
            patterns
                .iter()
                .any(|p| Regex::new(p).is_ok_and(|regex| regex.search(value)))
        };
        let message = match conf.required {
            Required::Yes => (plain || !(matches_type(self) || quoted_quotes))
                .then(|| format!("String {node} is not quoted with {quote_type} quotes")),
            Required::No => {
                if !plain && !matches_type(self) && !quoted_quotes {
                    Some(format!(
                        "String {node} is not quoted with {quote_type} quotes"
                    ))
                } else if plain && search(&conf.extra_required) {
                    Some(format!("String {node} is not quoted"))
                } else {
                    None
                }
            }
            Required::OnlyWhenNeeded => {
                if !plain
                    && is_str
                    && !value.is_empty()
                    && !self.quotes_are_needed(token, *style, value)
                {
                    (!(search(&conf.extra_required) || search(&conf.extra_allowed))).then(|| {
                        format!("String {node} is redundantly quoted with {quote_type} quotes")
                    })
                } else if !plain && !matches_type(self) && !quoted_quotes {
                    Some(format!(
                        "String {node} is not quoted with {quote_type} quotes"
                    ))
                } else if plain && search(&conf.extra_required) {
                    Some(format!("String {node} is not quoted"))
                } else {
                    None
                }
            }
        };
        if let Some(message) = message {
            self.push(
                token.start.line + 1,
                token.start.column + 1,
                "quoted-strings",
                message,
            );
        }
    }

    fn quote_match(&mut self, quote_type: &str, style: TScalarStyle) -> bool {
        if quote_type == "consistent" && style != TScalarStyle::Plain {
            return *self.consistent_quote.get_or_insert(style) == style;
        }
        quote_type == "any"
            || quote_type == "single" && style == TScalarStyle::SingleQuoted
            || quote_type == "double" && style == TScalarStyle::DoubleQuoted
    }

    /// yamllint's `_quotes_are_needed`: would `key: <value>` read the
    /// value back as the same plain scalar?
    fn quotes_are_needed(&self, token: &Token, style: TScalarStyle, value: &str) -> bool {
        if self.upstream >= Upstream::V24
            && self.flow_nesting > 0
            && value.contains([',', '[', ']', '{', '}'])
        {
            return true;
        }
        if self.upstream >= Upstream::V25 && style == TScalarStyle::DoubleQuoted {
            if value.chars().any(|c| !is_printable(c)) {
                return true;
            }
            if token.start.line != token.end.line {
                let inner: String = self.stream.chars
                    [token.start.pointer + 1..token.end.pointer.saturating_sub(1)]
                    .iter()
                    .collect();
                if inner.contains("\\\n") || inner.contains("\\\r\n") {
                    return true;
                }
            }
        }
        // PyYAML cannot read a plain scalar with a tab or a Unicode line
        // break in it; yaml-rust2 can.
        if value.contains(['\t', '\u{85}', '\u{2028}', '\u{2029}']) {
            return true;
        }
        let text = format!("key: {value}");
        let mut scanner = Scanner::new(text.chars());
        let tokens: Vec<_> = scanner.by_ref().take(7).collect();
        if scanner.get_error().is_some() || tokens.len() < 7 {
            return true;
        }
        !matches!(
            (&tokens[5].1, &tokens[6].1),
            (TokenType::Scalar(TScalarStyle::Plain, read), TokenType::BlockEnd) if read == value
        )
    }

    /// yamllint's `comments_between_tokens`, feeding `comments-indentation`.
    fn comments_between(&mut self, before: &Token, after: Option<&Token>) {
        let chars = &self.stream.chars;
        let (from, to) = match after {
            None => (before.end.pointer, chars.len()),
            Some(after) => {
                if before.end.line == after.start.line
                    && !matches!(before.ty, TokenType::StreamStart(_))
                    && !matches!(after.ty, TokenType::StreamEnd)
                {
                    return;
                }
                (before.end.pointer, after.start.pointer)
            }
        };
        let Some(after) = after else { return };
        if from >= to {
            return;
        }
        let mut column_no = before.end.column + 1;
        // (line, column, inline) of the comment before, between these two.
        let mut comment_before: Option<(usize, usize, bool)> = None;
        for (offset, line) in chars[from..to].split(|c| *c == '\n').enumerate() {
            let line_no = before.end.line + 1 + offset;
            if let Some(pos) = line.iter().position(|c| *c == '#') {
                let column = column_no + pos;
                let inline = !matches!(before.ty, TokenType::StreamStart(_))
                    && line_no == before.end.line + 1
                    && chars[before.end.pointer - 1] != '\n';
                self.comment_indentation(line_no, column, before, after, comment_before);
                comment_before = Some((line_no, column, inline));
            }
            column_no = 1;
        }
    }

    fn comment_indentation(
        &mut self,
        line_no: usize,
        column_no: usize,
        before: &Token,
        after: &Token,
        comment_before: Option<(usize, usize, bool)>,
    ) {
        let stream_start = matches!(before.ty, TokenType::StreamStart(_));
        // Only block comments.
        if !stream_start && before.end.line + 1 == line_no {
            return;
        }
        let next_indent = if matches!(after.ty, TokenType::StreamEnd) {
            0
        } else {
            after.start.column
        };
        let mut prev_indent = if stream_start {
            0
        } else {
            self.stream.line_indent(before)
        };
        prev_indent = prev_indent.max(next_indent);
        if let Some((_, column, false)) = comment_before {
            prev_indent = column - 1;
        }
        if column_no - 1 != prev_indent && column_no - 1 != next_indent {
            self.push(
                line_no,
                column_no,
                "comments-indentation",
                "Comment not indented like content",
            );
        }
    }
}

/// The key stacks of `key-duplicates` and `key-ordering`: `Some((key,
/// (line, column)))` when `token` is a key, in a mapping, that is a scalar.
fn track_keys(
    stack: &mut Vec<Option<Vec<String>>>,
    token: &Token,
    next: Option<&Token>,
) -> Option<(String, (usize, usize))> {
    match token.ty {
        TokenType::BlockMappingStart | TokenType::FlowMappingStart => stack.push(Some(Vec::new())),
        TokenType::BlockSequenceStart | TokenType::FlowSequenceStart => stack.push(None),
        TokenType::BlockEnd | TokenType::FlowMappingEnd | TokenType::FlowSequenceEnd => {
            stack.pop();
        }
        TokenType::Key => {
            let next = next?;
            let TokenType::Scalar(_, key) = &next.ty else {
                return None;
            };
            // Keys can be found in flow sequences: `[a: 1]`.
            if matches!(stack.last(), Some(Some(_))) {
                return Some((key.clone(), (next.start.line + 1, next.start.column + 1)));
            }
        }
        _ => {}
    }
    None
}

/// yamllint's `spaces_after`: `(line, column, message)`.
fn spaces_after(
    token: &Token,
    next: Option<&Token>,
    min: i64,
    max: i64,
    min_desc: &str,
    max_desc: &str,
) -> Option<(usize, usize, String)> {
    let next = next?;
    if token.end.line != next.start.line {
        return None;
    }
    let spaces = next.start.pointer as i64 - token.end.pointer as i64;
    if max != -1 && spaces > max {
        Some((
            token.start.line + 1,
            next.start.column,
            max_desc.to_string(),
        ))
    } else if min != -1 && spaces < min {
        Some((
            token.start.line + 1,
            next.start.column + 1,
            min_desc.to_string(),
        ))
    } else {
        None
    }
}

/// yamllint's `spaces_before`.
fn spaces_before(
    stream: &Stream,
    token: &Token,
    prev: Option<&Token>,
    min: i64,
    max: i64,
    min_desc: &str,
    max_desc: &str,
) -> Option<(usize, usize, String)> {
    let prev = prev?;
    // A token (only scalars?) can end at the start of the next line.
    if prev.end.line != token.start.line
        || (prev.end.pointer != 0 && stream.chars[prev.end.pointer - 1] == '\n')
    {
        return None;
    }
    let spaces = token.start.pointer as i64 - prev.end.pointer as i64;
    if max != -1 && spaces > max {
        Some((
            token.start.line + 1,
            token.start.column,
            max_desc.to_string(),
        ))
    } else if min != -1 && spaces < min {
        Some((
            token.start.line + 1,
            token.start.column + 1,
            min_desc.to_string(),
        ))
    } else {
        None
    }
}

/// PyYAML's `Reader.check_printable`.
fn is_printable(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r' | ' '..='~' | '\u{85}' | '\u{A0}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' | '\u{10000}'..='\u{10FFFF}')
}

struct FloatPatterns {
    nan: Regex,
    inf: Regex,
    scientific: Regex,
    no_numeral: Regex,
}

fn float_patterns() -> &'static FloatPatterns {
    static PATTERNS: OnceLock<FloatPatterns> = OnceLock::new();
    PATTERNS.get_or_init(|| FloatPatterns {
        nan: Regex::new(r"(\.nan|\.NaN|\.NAN)$").expect("valid"),
        inf: Regex::new(r"[-+]?(\.inf|\.Inf|\.INF)$").expect("valid"),
        scientific: Regex::new(r"[-+]?(\.[0-9]+|[0-9]+(\.[0-9]*)?)([eE][-+]?[0-9]+)$")
            .expect("valid"),
        no_numeral: Regex::new(r"[-+]?(\.[0-9]+)([eE][-+]?[0-9]+)?$").expect("valid"),
    })
}

/// Whether PyYAML's YAML 1.1 resolver — with the `int` pattern yamllint
/// adds to it — reads a plain `value` as a string.
fn resolves_to_str(value: &str) -> bool {
    static RESOLVERS: OnceLock<Vec<(&'static str, Regex)>> = OnceLock::new();
    let resolvers = RESOLVERS.get_or_init(|| {
        [
            ("yYnNtTfFoO", r"^(?:yes|Yes|YES|no|No|NO|true|True|TRUE|false|False|FALSE|on|On|ON|off|Off|OFF)$"),
            ("-+0123456789.", r"^(?:[-+]?(?:[0-9][0-9_]*)\.[0-9_]*(?:[eE][-+][0-9]+)?|\.[0-9][0-9_]*(?:[eE][-+][0-9]+)?|[-+]?[0-9][0-9_]*(?::[0-5]?[0-9])+\.[0-9_]*|[-+]?\.(?:inf|Inf|INF)|\.(?:nan|NaN|NAN))$"),
            ("-+0123456789", r"^(?:[-+]?0b[0-1_]+|[-+]?0[0-7_]+|[-+]?(?:0|[1-9][0-9_]*)|[-+]?0x[0-9a-fA-F_]+|[-+]?[1-9][0-9_]*(?::[0-5]?[0-9])+)$"),
            ("-+0123456789", r"^(?:[-+]?0b[0-1_]+|[-+]?0o?[0-7_]+|[-+]?0[0-7_]+|[-+]?(?:0|[1-9][0-9_]*)|[-+]?0x[0-9a-fA-F_]+|[-+]?[1-9][0-9_]*(?::[0-5]?[0-9])+)$"),
            ("<", r"^(?:<<)$"),
            ("~nN", r"^(?:~|null|Null|NULL)$"),
            ("0123456789", r"^(?:[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]|[0-9][0-9][0-9][0-9]-[0-9][0-9]?-[0-9][0-9]?(?:[Tt]|[ \t]+)[0-9][0-9]?:[0-9][0-9]:[0-9][0-9](?:\.[0-9]*)?(?:[ \t]*(?:Z|[-+][0-9][0-9]?(?::[0-9][0-9])?))?)$"),
            ("=", r"^(?:=)$"),
            ("!&*", r"^(?:!|&|\*)$"),
        ]
        .into_iter()
        .map(|(first, pattern)| (first, Regex::new(pattern).expect("valid resolver")))
        .collect()
    });
    // The empty string is null.
    let Some(first) = value.chars().next() else {
        return false;
    };
    !resolvers
        .iter()
        .any(|(starts, regex)| starts.contains(first) && regex.search(value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::YamllintConfig;

    fn run(src: &str, config: &YamllintConfig) -> Vec<(usize, usize, &'static str, String)> {
        let stream = crate::yaml::tokens::scan(src).expect("scans");
        check(&stream, config, Upstream::Latest)
            .into_iter()
            .map(|p| (p.line, p.column, p.rule, p.message))
            .collect()
    }

    fn rules_of(src: &str, config: &YamllintConfig) -> Vec<(usize, usize, &'static str)> {
        run(src, config)
            .into_iter()
            .map(|p| (p.0, p.1, p.2))
            .collect()
    }

    #[test]
    fn spacing_in_flow_collections_colons_commas_and_hyphens() {
        let config = YamllintConfig::default();
        let src = "---\na: {  b: 1  }\nc: [ 1 ,2]\nd :  1\n";
        let found = rules_of(src, &config);
        assert!(found.contains(&(2, 6, "braces")), "{found:?}");
        assert!(found.contains(&(2, 12, "braces")), "{found:?}");
        assert!(found.contains(&(3, 5, "brackets")), "{found:?}");
        assert!(found.contains(&(3, 7, "commas")), "{found:?}");
        assert!(found.contains(&(3, 9, "commas")), "{found:?}");
        assert!(found.contains(&(4, 2, "colons")), "{found:?}");
        assert!(found.contains(&(4, 5, "colons")), "{found:?}");
        assert_eq!(found.len(), 7, "{found:?}");
        assert_eq!(rules_of("---\n-  e\n", &config), vec![(2, 3, "hyphens")]);
    }

    #[test]
    fn anchors_duplicates_and_truthy() {
        let config = YamllintConfig::default();
        let found = run("---\na: *x\nb: 1\nb: 2\nc: yes\nyes: 1\n", &config);
        let rules: Vec<_> = found.iter().map(|p| (p.0, p.2)).collect();
        assert_eq!(
            rules,
            vec![
                (2, "anchors"),
                (4, "key-duplicates"),
                (5, "truthy"),
                (6, "truthy")
            ]
        );
        assert_eq!(
            found[2].3,
            "Truthy value should be one of [false, true] (found `yes`)"
        );
    }

    #[test]
    fn comments_indentation_matches_yamllint() {
        let config = YamllintConfig {
            comments_indentation: true,
            ..YamllintConfig::default()
        };
        let src = "---\nobj:\n # wrong\n  a: 1\n# fine\nlist:\n  - 1\n    # wrong\n  - 2\n";
        assert_eq!(
            rules_of(src, &config),
            vec![
                (3, 2, "comments-indentation"),
                (8, 5, "comments-indentation")
            ]
        );
    }

    #[test]
    fn quoted_strings_only_when_needed() {
        let config = YamllintConfig {
            quoted_strings: Some(QuotedStrings {
                quote_type: "any".into(),
                required: Required::OnlyWhenNeeded,
                extra_required: Vec::new(),
                extra_allowed: Vec::new(),
                allow_quoted_quotes: false,
                check_keys: false,
            }),
            ..YamllintConfig::default()
        };
        let src = "---\na: 'plain'\nb: 'yes'\nc: 'a: b'\nd: '1'\ne: plain\nf: ''\ng: '#x'\nh: \"a\\tb\"\n";
        assert_eq!(rules_of(src, &config), vec![(2, 4, "quoted-strings")]);
    }

    #[test]
    fn document_end_empty_values_and_floats() {
        let mut config = YamllintConfig::default();
        config.document_end = Some(true);
        config.empty_values = Some(crate::config::EmptyValues {
            forbid_in_block_mappings: true,
            forbid_in_flow_mappings: true,
            forbid_in_block_sequences: true,
        });
        config.float_values = Some(crate::config::FloatValues {
            require_numeral_before_decimal: true,
            forbid_scientific_notation: true,
            forbid_nan: true,
            forbid_inf: true,
        });
        let src = "---\na:\nb: .5\nc: 1e3\nd: .nan\ne: -.inf\nf: {g: }\n";
        assert_eq!(
            rules_of(src, &config),
            vec![
                (2, 3, "empty-values"),
                (3, 4, "float-values"),
                (4, 4, "float-values"),
                (5, 4, "float-values"),
                (6, 4, "float-values"),
                (7, 7, "empty-values"),
                (7, 1, "document-end"),
            ]
        );
    }

    #[test]
    fn key_ordering_and_new_lines() {
        let config = YamllintConfig {
            key_ordering: Some(vec!["^z".into()]),
            ..YamllintConfig::default()
        };
        let src = "---\nb: 1\na: 2\nz: 3\nc: {y: 1, x: 2}\n";
        assert_eq!(
            rules_of(src, &config),
            vec![(3, 1, "key-ordering"), (5, 11, "key-ordering")]
        );
        assert_eq!(
            check_new_lines("a: 1\r\nb: 2\r\n", NewLines::Unix).map(|p| (p.line, p.column)),
            Some((1, 5))
        );
        assert_eq!(check_new_lines("a: 1\nb: 2\n", NewLines::Unix), None);
        assert!(check_new_lines("a: 1\n", NewLines::Dos).is_some());
    }

    #[test]
    fn the_resolver_tells_strings_from_other_scalars() {
        for value in [
            "yes",
            "1",
            "0o17",
            "1.5",
            "~",
            "2024-01-01",
            "<<",
            "=",
            "-.inf",
        ] {
            assert!(!resolves_to_str(value), "{value}");
        }
        for value in ["plain", "1.2.3", "yes please", "0o9"] {
            assert!(resolves_to_str(value), "{value}");
        }
    }
}
