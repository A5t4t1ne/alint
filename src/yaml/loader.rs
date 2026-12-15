//! Event-based YAML loader producing spanned [`Node`] trees.
//!
//! Built directly on `yaml-rust2`'s pull parser rather than its own
//! `YamlLoader` so that we can:
//!
//! * attach a source span to every node (yaml-rust2's tree type has none),
//! * detect duplicate mapping keys while building (surfaced as
//!   `yaml[key-duplicates]` by the yaml rule),
//! * expand YAML merge keys (`<<`) the way Ansible sees them, and
//! * enforce a node budget so alias bombs ("billion laughs") cannot blow
//!   up memory — a linter must survive being pointed at hostile input.
//!
//! The builder is an explicit stack machine, so arbitrarily deep documents
//! cannot overflow the call stack while building the tree.

use std::collections::HashMap;

use yaml_rust2::parser::{Event, MarkedEventReceiver, Parser};
use yaml_rust2::scanner::{Marker, ScanError, TScalarStyle};

use super::node::{Node, Pos, Span, Value};

/// Hard cap on the number of nodes a single file may expand to.
/// A legitimate Ansible file is a few thousand nodes; this cap only
/// exists to stop alias bombs from consuming unbounded memory.
const MAX_NODES: usize = 2_000_000;

/// Hard cap on container nesting depth. Real Ansible content nests ~10
/// levels; this cap exists because dropping (and cloning) a `Node` tree
/// recurses with its depth, so unbounded nesting (`- - - - ...`) would
/// otherwise overflow the stack. yaml-rust2 caps flow-style nesting
/// itself, but block-style sequences nest arbitrarily deep.
const MAX_DEPTH: usize = 512;

pub struct LoadResult {
    /// Documents in the file (usually exactly one for Ansible content).
    pub docs: Vec<Node>,
    pub warnings: Vec<LoadWarning>,
}

/// A non-fatal problem noticed while loading (e.g. a duplicate key or a
/// non-canonical truthy spelling). `rule` is the full `yaml[...]` id the
/// yaml rule should report this under.
#[derive(Debug)]
pub struct LoadWarning {
    pub span: Span,
    pub rule: &'static str,
    pub message: String,
    /// Set only for `yaml[octal-values]` warnings, since that rule's two
    /// forms are independently configurable via `.yamllint` — the
    /// `rule` field alone (`"yaml[octal-values]"`) cannot tell them
    /// apart. `yaml[truthy]` is configurable too, but as a single
    /// on/off switch, so `rule` is enough to look it up — see
    /// [`crate::config::YamllintConfig`]. `key-duplicates` has no
    /// configuration alint reads at all; it stays unconditionally on.
    pub octal_kind: Option<OctalKind>,
}

/// Which of yamllint's two `octal-values` sub-checks fired.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OctalKind {
    /// A bare leading-zero number, e.g. `0755`.
    Implicit,
    /// An explicit `0o`-prefixed number, e.g. `0o755`.
    Explicit,
}

#[derive(Debug)]
pub enum LoadError {
    Scan(ScanError),
    /// The node budget was exceeded (almost certainly an alias bomb).
    TooLarge,
    /// The nesting-depth cap was exceeded (hostile input; would risk a
    /// stack overflow when the tree is dropped).
    TooDeep,
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LoadError::Scan(e) => write!(f, "{e}"),
            LoadError::TooLarge => write!(
                f,
                "document expands to more than {MAX_NODES} nodes (possible alias bomb)"
            ),
            LoadError::TooDeep => write!(f, "document nesting exceeds {MAX_DEPTH} levels"),
        }
    }
}

impl std::error::Error for LoadError {}

impl LoadError {
    /// Where in the source the failure was detected, when that is known.
    ///
    /// A scan error carries the marker the parser gave up at, which is the
    /// only useful place to anchor the resulting `load-failure`. The two
    /// budget errors have no meaningful single position — they are a
    /// property of the whole document — so they report `None` and the
    /// caller falls back to the top of the file.
    pub fn position(&self) -> Option<Pos> {
        match self {
            LoadError::Scan(e) => Some(pos_of(*e.marker())),
            LoadError::TooLarge | LoadError::TooDeep => None,
        }
    }
}

/// The first anchor a document names twice (`&env` … `&env`), with where
/// it is named again. YAML 1.2 lets a later anchor replace an earlier
/// one, and so does alint's parser, but PyYAML, which Ansible and
/// ansible-lint load YAML with, refuses the file ("found duplicate
/// anchor"). Anchors start afresh in each document, as PyYAML has it.
pub fn duplicate_anchor(source: &str) -> Option<(String, Pos)> {
    use yaml_rust2::scanner::{Scanner, TokenType};
    if !source.contains('&') {
        return None;
    }
    let mut seen = std::collections::HashSet::new();
    for token in Scanner::new(source.chars()) {
        match token.1 {
            TokenType::DocumentStart | TokenType::DocumentEnd => seen.clear(),
            TokenType::Anchor(name) if !seen.insert(name.clone()) => {
                return Some((name, pos_of(token.0)));
            }
            _ => {}
        }
    }
    None
}

pub fn parse_str(source: &str) -> Result<LoadResult, LoadError> {
    parse_str_with_budget(source, MAX_NODES)
}

/// Like [`parse_str`] but with an explicit node budget (used by tests).
pub fn parse_str_with_budget(source: &str, budget: usize) -> Result<LoadResult, LoadError> {
    let mut builder = Builder {
        budget,
        ..Builder::default()
    };
    // Pump events with `next_token` in a flat loop rather than
    // `Parser::load`: the latter recurses once per nesting level, so a
    // hostile `- - - - ...` document would overflow the stack inside the
    // parser before our depth cap could help. This loop also lets us
    // abort the moment a budget trips instead of parsing to EOF.
    let mut parser = Parser::new_from_str(source);
    loop {
        let (event, marker) = parser.next_token().map_err(LoadError::Scan)?;
        let done = matches!(event, Event::StreamEnd);
        builder.on_event(event, marker);
        if builder.too_deep {
            return Err(LoadError::TooDeep);
        }
        if builder.overflow {
            return Err(LoadError::TooLarge);
        }
        if done {
            break;
        }
    }
    Ok(LoadResult {
        docs: builder.docs,
        warnings: builder.warnings,
    })
}

#[derive(Default)]
struct Builder {
    stack: Vec<Frame>,
    docs: Vec<Node>,
    /// Anchor id -> the anchored node, for alias resolution.
    anchors: HashMap<usize, Node>,
    warnings: Vec<LoadWarning>,
    nodes_built: usize,
    budget: usize,
    overflow: bool,
    too_deep: bool,
}

enum Frame {
    Seq {
        anchor: usize,
        start: Pos,
        items: Vec<Node>,
    },
    Map {
        anchor: usize,
        start: Pos,
        entries: Vec<(Node, Node)>,
        pending_key: Option<Node>,
    },
}

fn pos_of(mark: Marker) -> Pos {
    Pos {
        line: mark.line() as u32,
        col: mark.col() as u32,
    }
}

/// Number of nodes in a subtree; used to charge alias expansion against
/// the node budget.
fn subtree_size(node: &Node) -> usize {
    match &node.value {
        Value::Seq(items) => 1 + items.iter().map(subtree_size).sum::<usize>(),
        Value::Map(entries) => {
            1 + entries
                .iter()
                .map(|(k, v)| subtree_size(k) + subtree_size(v))
                .sum::<usize>()
        }
        _ => 1,
    }
}

impl Builder {
    /// Attach a completed node to the enclosing container (or the document
    /// list when at top level), registering its anchor if it has one.
    fn emit(&mut self, node: Node, anchor: usize) {
        self.nodes_built += 1;
        if self.nodes_built > self.budget {
            self.overflow = true;
            return;
        }
        if anchor != 0 {
            self.anchors.insert(anchor, node.clone());
        }
        match self.stack.last_mut() {
            Some(Frame::Seq { items, .. }) => items.push(node),
            Some(Frame::Map {
                entries,
                pending_key,
                ..
            }) => match pending_key.take() {
                Some(key) => entries.push((key, node)),
                None => *pending_key = Some(node),
            },
            None => self.docs.push(node),
        }
    }

    fn warn_duplicates(&mut self, entries: &[(Node, Node)]) {
        // O(n²) over string keys; task mappings are small so this is cheap.
        for (i, (key, _)) in entries.iter().enumerate() {
            let Some(name) = key.as_str() else { continue };
            if name == "<<" {
                continue;
            }
            if entries[..i]
                .iter()
                .any(|(prev, _)| prev.as_str() == Some(name))
            {
                self.warnings.push(LoadWarning {
                    span: key.span,
                    rule: "yaml[key-duplicates]",
                    message: format!("duplicate key \"{name}\""),
                    octal_kind: None,
                });
            }
        }
    }
}

/// Expand YAML merge keys (`<<`). Explicit keys always win over merged
/// ones, and earlier merge sources win over later ones, per the YAML 1.1
/// merge specification.
fn expand_merge_keys(entries: Vec<(Node, Node)>) -> Vec<(Node, Node)> {
    if !entries.iter().any(|(k, _)| k.as_str() == Some("<<")) {
        return entries;
    }
    let mut base: Vec<(Node, Node)> = Vec::with_capacity(entries.len());
    let mut merged: Vec<(Node, Node)> = Vec::new();
    for (key, value) in entries {
        if key.as_str() == Some("<<") {
            match value.value {
                Value::Map(inner) => merged.extend(inner),
                Value::Seq(seq) => {
                    for item in seq {
                        if let Value::Map(inner) = item.value {
                            merged.extend(inner);
                        }
                    }
                }
                _ => {}
            }
        } else {
            base.push((key, value));
        }
    }
    for (key, value) in merged {
        let name = key.as_str();
        let exists = name.is_some() && base.iter().any(|(bk, _)| bk.as_str() == name);
        if !exists {
            base.push((key, value));
        }
    }
    base
}

/// True for plain-scalar spellings that YAML 1.1 resolves to a boolean
/// other than the canonical lowercase `true`/`false` (`yes`, `Yes`, `ON`,
/// `False`, ...). Mirrors yamllint's default `truthy` rule.
fn is_noncanonical_truthy(text: &str) -> bool {
    matches!(
        text,
        "True"
            | "TRUE"
            | "yes"
            | "Yes"
            | "YES"
            | "on"
            | "On"
            | "ON"
            | "False"
            | "FALSE"
            | "no"
            | "No"
            | "NO"
            | "off"
            | "Off"
            | "OFF"
    )
}

/// True for plain scalars YAML 1.1 resolves via legacy leading-zero octal,
/// e.g. `0755` (mirrors yamllint's `octal-values` `forbid-implicit-octal`:
/// more than one digit, leading `0`, every remaining digit in `0`-`7`).
fn is_implicit_octal(text: &str) -> bool {
    text.len() > 1
        && text.starts_with('0')
        && text.as_bytes()[1..]
            .iter()
            .all(|b| (b'0'..=b'7').contains(b))
}

/// True for plain scalars using the explicit `0o` octal prefix, e.g.
/// `0o755` (mirrors yamllint's `forbid-explicit-octal`).
fn is_explicit_octal(text: &str) -> bool {
    text.len() > 2
        && text.starts_with("0o")
        && text.as_bytes()[2..]
            .iter()
            .all(|b| (b'0'..=b'7').contains(b))
}

impl MarkedEventReceiver for Builder {
    fn on_event(&mut self, ev: Event, mark: Marker) {
        if self.overflow || self.too_deep {
            return;
        }
        if matches!(ev, Event::SequenceStart(..) | Event::MappingStart(..))
            && self.stack.len() >= MAX_DEPTH
        {
            self.too_deep = true;
            return;
        }
        let pos = pos_of(mark);
        match ev {
            Event::Nothing
            | Event::StreamStart
            | Event::StreamEnd
            | Event::DocumentStart
            | Event::DocumentEnd => {}
            Event::Scalar(text, style, anchor, _tag) => {
                if style == TScalarStyle::Plain {
                    if is_noncanonical_truthy(&text) {
                        self.warnings.push(LoadWarning {
                            span: Span::point(pos),
                            rule: "yaml[truthy]",
                            message: format!(
                                "Truthy value should be `true` or `false` (found `{text}`)"
                            ),
                            octal_kind: None,
                        });
                    }
                    if is_implicit_octal(&text) {
                        self.warnings.push(LoadWarning {
                            span: Span::point(pos),
                            rule: "yaml[octal-values]",
                            message: format!("Forbidden implicit octal value \"{text}\""),
                            octal_kind: Some(OctalKind::Implicit),
                        });
                    } else if is_explicit_octal(&text) {
                        self.warnings.push(LoadWarning {
                            span: Span::point(pos),
                            rule: "yaml[octal-values]",
                            message: format!("Forbidden explicit octal value \"{text}\""),
                            octal_kind: Some(OctalKind::Explicit),
                        });
                    }
                }
                let value = if style == TScalarStyle::Plain {
                    Value::from_plain(text)
                } else {
                    Value::Str(text)
                };
                self.emit(
                    Node {
                        value,
                        span: Span::point(pos),
                    },
                    anchor,
                );
            }
            Event::SequenceStart(anchor, _tag) => self.stack.push(Frame::Seq {
                anchor,
                start: pos,
                items: Vec::new(),
            }),
            Event::SequenceEnd => {
                if let Some(Frame::Seq {
                    anchor,
                    start,
                    items,
                }) = self.stack.pop()
                {
                    self.emit(
                        Node {
                            value: Value::Seq(items),
                            span: Span { start, end: pos },
                        },
                        anchor,
                    );
                }
            }
            Event::MappingStart(anchor, _tag) => self.stack.push(Frame::Map {
                anchor,
                start: pos,
                entries: Vec::new(),
                pending_key: None,
            }),
            Event::MappingEnd => {
                if let Some(Frame::Map {
                    anchor,
                    start,
                    entries,
                    ..
                }) = self.stack.pop()
                {
                    self.warn_duplicates(&entries);
                    let entries = expand_merge_keys(entries);
                    // The parser's MappingStart marker points past the first
                    // key; anchor the span at the first key itself so
                    // task-level diagnostics land where a human would look.
                    let start = entries.first().map(|(k, _)| k.span.start).unwrap_or(start);
                    self.emit(
                        Node {
                            value: Value::Map(entries),
                            span: Span { start, end: pos },
                        },
                        anchor,
                    );
                }
            }
            Event::Alias(id) => {
                let node = match self.anchors.get(&id) {
                    Some(anchored) => {
                        // Charge the whole cloned subtree against the budget;
                        // this is what defuses alias bombs.
                        self.nodes_built += subtree_size(anchored);
                        if self.nodes_built > self.budget {
                            self.overflow = true;
                            return;
                        }
                        anchored.clone()
                    }
                    None => {
                        self.warnings.push(LoadWarning {
                            span: Span::point(pos),
                            rule: "yaml[alias-unresolved]",
                            message: "unresolved YAML alias".to_string(),
                            octal_kind: None,
                        });
                        Node {
                            value: Value::Null,
                            span: Span::point(pos),
                        }
                    }
                };
                self.emit(node, 0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_one(src: &str) -> Node {
        parse_str(src).unwrap().docs.into_iter().next().unwrap()
    }

    #[test]
    fn spans_are_recorded() {
        let root = parse_one("---\n- name: hello\n  command: echo hi\n");
        let task = &root.as_seq().unwrap()[0];
        let (key, value) = task.entry("command").unwrap();
        assert_eq!(key.span.start.line, 3);
        assert_eq!(key.span.start.col, 2);
        assert_eq!(value.as_str(), Some("echo hi"));
    }

    #[test]
    fn quoted_scalars_stay_strings() {
        let root = parse_one("a: yes\nb: 'yes'\nc: \"123\"\n");
        assert_eq!(root.get("a").unwrap().as_bool(), Some(true));
        assert_eq!(root.get("b").unwrap().as_str(), Some("yes"));
        assert_eq!(root.get("c").unwrap().as_str(), Some("123"));
    }

    #[test]
    fn duplicate_keys_are_reported() {
        let result = parse_str("a: 1\nb: 2\na: 3\n").unwrap();
        assert_eq!(result.warnings.len(), 1);
        assert_eq!(result.warnings[0].rule, "yaml[key-duplicates]");
        assert!(result.warnings[0].message.contains("\"a\""));
        assert_eq!(result.warnings[0].span.start.line, 3);
    }

    #[test]
    fn noncanonical_truthy_spellings_are_reported() {
        let result = parse_str("a: yes\nb: true\nc: Off\nd: 'no'\ne: false\n").unwrap();
        let flagged_lines: Vec<u32> = result
            .warnings
            .iter()
            .filter(|w| w.rule == "yaml[truthy]")
            .map(|w| w.span.start.line)
            .collect();
        // `a: yes` (1) and `c: Off` (3) are non-canonical; `b: true` (2)
        // is already canonical, `d: 'no'` (4) is quoted so it is a plain
        // string not a boolean, and `e: false` (5) is canonical.
        assert_eq!(flagged_lines, vec![1, 3]);
    }

    #[test]
    fn implicit_and_explicit_octal_values_are_reported() {
        let result = parse_str("a: 0755\nb: 0o755\nc: '0755'\nd: 8\ne: 018\nf: 010,021\n").unwrap();
        let octal: Vec<(&str, OctalKind)> = result
            .warnings
            .iter()
            .filter(|w| w.rule == "yaml[octal-values]")
            .map(|w| (w.message.as_str(), w.octal_kind.unwrap()))
            .collect();
        // `a` is implicit octal, `b` is explicit; `c` is quoted so it's a
        // plain string; `d` has no leading zero; `e` has an `8`, which is
        // not a valid octal digit; `f` contains a comma so it never looks
        // like a bare number to begin with (matches yamllint's own
        // `010,021` "passes" example).
        assert_eq!(octal.len(), 2);
        assert_eq!(octal[0].1, OctalKind::Implicit);
        assert!(octal[0].0.contains("\"0755\""));
        assert_eq!(octal[1].1, OctalKind::Explicit);
        assert!(octal[1].0.contains("\"0o755\""));
    }

    #[test]
    fn anchors_and_aliases_resolve() {
        let root = parse_one("base: &b\n  x: 1\nother: *b\n");
        assert_eq!(
            root.get("other").unwrap().get("x").unwrap().as_int(),
            Some(1)
        );
    }

    #[test]
    fn merge_keys_expand_with_explicit_keys_winning() {
        let root = parse_one("defaults: &d\n  a: 1\n  b: 2\nitem:\n  <<: *d\n  b: 9\n");
        let item = root.get("item").unwrap();
        assert_eq!(item.get("a").unwrap().as_int(), Some(1));
        assert_eq!(item.get("b").unwrap().as_int(), Some(9));
        assert!(!item.has("<<"));
    }

    #[test]
    fn alias_bomb_is_rejected() {
        // Each level doubles the expanded size; a tiny budget must trip.
        let src = "a: &a [1, 2, 3, 4]\nb: &b [*a, *a, *a, *a]\nc: &c [*b, *b, *b, *b]\nd: [*c, *c, *c, *c]\n";
        assert!(matches!(
            parse_str_with_budget(src, 100),
            Err(LoadError::TooLarge)
        ));
        // ... while a sane budget accepts it.
        assert!(parse_str_with_budget(src, 100_000).is_ok());
    }

    #[test]
    fn hostile_nesting_is_rejected_without_crashing() {
        // Block sequences nest without indentation growth, so a small
        // file can request enormous depth; must error, not overflow.
        let deep_seq = format!("{}a", "- ".repeat(500_000));
        assert!(matches!(parse_str(&deep_seq), Err(LoadError::TooDeep)));

        // Deep block mappings likewise.
        let mut deep_map = String::new();
        for i in 0..600 {
            deep_map.push_str(&"  ".repeat(i));
            deep_map.push_str("a:\n");
        }
        assert!(matches!(parse_str(&deep_map), Err(LoadError::TooDeep)));

        // Sane nesting stays accepted.
        assert!(parse_str("a:\n  b:\n    - c\n").is_ok());
    }

    #[test]
    fn multiple_documents() {
        let result = parse_str("---\na: 1\n---\nb: 2\n").unwrap();
        assert_eq!(result.docs.len(), 2);
    }

    #[test]
    fn empty_input_yields_no_docs() {
        assert!(parse_str("").unwrap().docs.is_empty());
    }

    /// The vendored parser's relaxed indentation (see
    /// vendor/yaml-rust2/ALINT-PATCHES.md): each of these is rejected by
    /// stock yaml-rust2 and read by PyYAML — values checked against what
    /// PyYAML returns for the same text.
    #[test]
    fn vendored_parser_accepts_what_pyyaml_accepts() {
        // A real galaxy.yml: closing brace in column 0 after quoted keys.
        let root = parse_one(
            "dependencies: {\n  \"community.general\": \">=12.5.0,<13.0.0\",\n  \"ansible.posix\": \">=2.1.0,<3.0.0\",\n}\n",
        );
        let deps = root.get("dependencies").unwrap();
        assert_eq!(
            deps.get("ansible.posix").and_then(Node::as_str),
            Some(">=2.1.0,<3.0.0")
        );
        let root = parse_one(
            "a: [\n  \"b\",\n]\nc: \"first\nsecond\"\nd:\n  x: {\n    b: 1,\n }\ne: [\n1,\n]\n",
        );
        assert_eq!(
            root.get("a").and_then(Node::as_seq).unwrap()[0].as_str(),
            Some("b")
        );
        assert_eq!(root.get("c").and_then(Node::as_str), Some("first second"));
        assert_eq!(
            root.get("d")
                .and_then(|d| d.get("x"))
                .and_then(|x| x.get("b"))
                .and_then(Node::as_int),
            Some(1)
        );
        assert_eq!(
            root.get("e").and_then(Node::as_seq).unwrap()[0].as_int(),
            Some(1)
        );
        // Block context is unchanged: a dedent that breaks the structure
        // is still an error.
        assert!(parse_str("a:\n  b: 1\n c: 2\n").is_err());
    }
}
