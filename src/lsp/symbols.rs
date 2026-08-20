//! The outline behind `textDocument/documentSymbol`.
//!
//! This walks the parsed [`Node`] tree directly instead of reusing
//! [`crate::ansible::tasks`], because the two want opposite things: the
//! lint pipeline flattens `block`/`rescue`/`always` so every rule sees a
//! plain list of tasks, whereas an outline is only useful if that nesting
//! is preserved. Walking here keeps that difference local to the LSP layer
//! and leaves the shared extraction untouched.
//!
//! Everything here is read-only over an already-parsed document, so a file
//! that fails to parse simply has no symbols.

use crate::ansible::{classify, FileKind};
use crate::yaml::{Node, Pos, Span, Value};

/// LSP `SymbolKind` values, named so the mapping is readable at the use
/// site. Only the handful the outline emits are listed.
mod kind {
    pub const MODULE: u32 = 2;
    pub const NAMESPACE: u32 = 3;
    pub const FUNCTION: u32 = 12;
    pub const VARIABLE: u32 = 13;
    pub const EVENT: u32 = 24;
}

pub struct Symbol {
    pub name: String,
    /// Trailing grey text in the outline: the module a task runs, the
    /// hosts a play targets, the section a task sits in.
    pub detail: Option<String>,
    pub kind: u32,
    /// Full extent of the construct.
    pub span: Span,
    /// The identifying token within `span` (the `name:` value when there
    /// is one). LSP requires this to be contained in `span`.
    pub selection: Span,
    pub children: Vec<Symbol>,
}

impl Symbol {
    fn new(name: String, kind: u32, span: Span, selection: Span) -> Self {
        // A selection escaping its range makes some clients drop the whole
        // symbol tree, so contain it here once rather than trusting every
        // construction site.
        let selection = if contains(span, selection) {
            selection
        } else {
            span
        };
        Symbol {
            name,
            detail: None,
            kind,
            span,
            selection,
            children: Vec::new(),
        }
    }

    fn with_detail(mut self, detail: Option<String>) -> Self {
        self.detail = detail;
        self
    }
}

fn contains(outer: Span, inner: Span) -> bool {
    !before(inner.start, outer.start) && !before(outer.end, inner.end)
}

fn before(a: Pos, b: Pos) -> bool {
    (a.line, a.col) < (b.line, b.col)
}

/// Build the outline for one file's documents.
pub fn outline(rel_path: &str, docs: &[Node]) -> Vec<Symbol> {
    let mut out = Vec::new();
    for root in docs {
        // Classify per document, exactly as the runner does, so a file
        // holding several `---`-separated documents is read the same way
        // the linter reads it.
        match classify(rel_path, Some(root)) {
            FileKind::Playbook => out.extend(plays(root)),
            FileKind::Tasks => task_list(root, false, None, &mut out),
            FileKind::Handlers => task_list(root, true, None, &mut out),
            FileKind::Vars => out.extend(variables(root)),
            FileKind::Meta
            | FileKind::MetaRuntime
            | FileKind::Galaxy
            | FileKind::Requirements
            | FileKind::Unknown => {}
        }
    }
    tighten(&mut out, None);
    out
}

/// Pull each symbol's end back to just before its next sibling starts.
///
/// yaml-rust2 reports a block container as ending where the *following*
/// token begins, so raw sibling spans overlap by a line. That is harmless
/// for diagnostics (which are line-anchored anyway) but not for an
/// outline: an editor deciding which symbol the cursor is in would
/// attribute the first line of a task to the task above it, and
/// breadcrumbs would lag by one entry.
fn tighten(symbols: &mut [Symbol], parent_end: Option<Pos>) {
    for index in 0..symbols.len() {
        let boundary = symbols
            .get(index + 1)
            .map(|next| next.span.start)
            .or(parent_end);
        let symbol = &mut symbols[index];
        if let Some(boundary) = boundary {
            // Compared by line, not by full position: the end marker
            // lands at column 0 of the next sibling's line, which is
            // *before* that sibling's own column, so a positional test
            // would think there was no overlap. The neighbour must also
            // genuinely start on a later line — flow style (`- [a, b]`)
            // can put siblings on one line, and there is nothing to pull
            // back there.
            if boundary.line > symbol.span.start.line && symbol.span.end.line >= boundary.line {
                symbol.span.end = Pos {
                    line: boundary.line - 1,
                    // Clamped against the real line width on conversion.
                    col: u32::MAX,
                };
            }
        }
        if !contains(symbol.span, symbol.selection) {
            symbol.selection = symbol.span;
        }
        let own_end = symbol.span.end;
        tighten(&mut symbol.children, Some(own_end));
    }
}

fn plays(root: &Node) -> Vec<Symbol> {
    let Some(items) = root.as_seq() else {
        return Vec::new();
    };
    items
        .iter()
        .filter(|item| item.as_map().is_some())
        .map(|play| {
            let (name, selection) = play_name(play);
            let mut symbol = Symbol::new(name, kind::MODULE, play.span, selection)
                .with_detail(scalar_text(play.get("hosts")));
            for (section, is_handler) in [
                ("pre_tasks", false),
                ("tasks", false),
                ("post_tasks", false),
                ("handlers", true),
            ] {
                if let Some(seq) = play.get(section) {
                    // The section is worth surfacing only when it is not
                    // the plain `tasks:` one; a whole extra outline level
                    // per section would bury the tasks themselves.
                    let label = (section != "tasks").then(|| section.to_string());
                    task_list(seq, is_handler, label.as_deref(), &mut symbol.children);
                }
            }
            symbol
        })
        .collect()
}

fn play_name(play: &Node) -> (String, Span) {
    if let Some((key, value)) = play.entry("name") {
        if let Some(text) = value.as_str() {
            return (text.to_string(), merge(key.span, value.span));
        }
    }
    if let Some((key, value)) = play.entry("import_playbook") {
        let target = value.as_str().unwrap_or("?");
        return (
            format!("import_playbook: {target}"),
            merge(key.span, value.span),
        );
    }
    if let Some((key, value)) = play.entry("hosts") {
        let hosts = scalar_text(Some(value)).unwrap_or_else(|| "?".to_string());
        return (format!("hosts: {hosts}"), merge(key.span, value.span));
    }
    ("play".to_string(), play.span)
}

/// Walk a sequence of task-ish mappings, recursing into block structures.
fn task_list(seq: &Node, is_handler: bool, section: Option<&str>, out: &mut Vec<Symbol>) {
    let Some(items) = seq.as_seq() else { return };
    for item in items {
        if item.as_map().is_none() {
            continue;
        }
        if item.has("block") || item.has("rescue") || item.has("always") {
            out.push(block_symbol(item, is_handler, section));
        } else {
            out.push(task_symbol(item, is_handler, section));
        }
    }
}

fn block_symbol(item: &Node, is_handler: bool, section: Option<&str>) -> Symbol {
    let (name, selection) = match item.entry("name") {
        Some((key, value)) if value.as_str().is_some() => (
            value.as_str().unwrap_or_default().to_string(),
            merge(key.span, value.span),
        ),
        _ => ("block".to_string(), item.span),
    };
    let mut symbol = Symbol::new(name, kind::NAMESPACE, item.span, selection)
        .with_detail(section.map(str::to_string));
    for part in ["block", "rescue", "always"] {
        let Some(inner) = item.get(part) else {
            continue;
        };
        if part == "block" {
            // The happy path reads better inlined under the block itself.
            task_list(inner, is_handler, section, &mut symbol.children);
        } else {
            let mut nested = Symbol::new(part.to_string(), kind::NAMESPACE, inner.span, inner.span);
            task_list(inner, is_handler, section, &mut nested.children);
            symbol.children.push(nested);
        }
    }
    symbol
}

fn task_symbol(item: &Node, is_handler: bool, section: Option<&str>) -> Symbol {
    let module = module_of(item);
    let (name, selection) = match item.entry("name") {
        Some((key, value)) if value.as_str().is_some() => (
            value.as_str().unwrap_or_default().to_string(),
            merge(key.span, value.span),
        ),
        // An unnamed task still deserves a row — it is exactly the one
        // `name[missing]` is complaining about, so being able to jump to
        // it from the outline is useful.
        _ => (
            module.clone().unwrap_or_else(|| "task".to_string()),
            item.span,
        ),
    };
    let kind = if is_handler {
        kind::EVENT
    } else {
        kind::FUNCTION
    };
    let detail = match (module, section) {
        (Some(module), Some(section)) => Some(format!("{module} ({section})")),
        (Some(module), None) => Some(module),
        (None, Some(section)) => Some(section.to_string()),
        (None, None) => None,
    };
    Symbol::new(name, kind, item.span, selection).with_detail(detail)
}

/// The module a task invokes, by the same "first key that is not a task
/// keyword" reading the linter uses.
fn module_of(item: &Node) -> Option<String> {
    let map = item.as_map()?;
    for (key, value) in map {
        let key = key.as_str()?;
        if key == "action" || key == "local_action" {
            return match &value.value {
                Value::Str(text) => text.split_whitespace().next().map(str::to_string),
                Value::Map(_) => value.get("module")?.as_str().map(str::to_string),
                _ => None,
            };
        }
        if !crate::ansible::keywords::is_task_keyword(key) {
            return Some(key.to_string());
        }
    }
    None
}

fn variables(root: &Node) -> Vec<Symbol> {
    let Some(entries) = root.as_map() else {
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(|(key, value)| {
            let name = key.as_str()?;
            Some(
                Symbol::new(
                    name.to_string(),
                    kind::VARIABLE,
                    merge(key.span, value.span),
                    key.span,
                )
                .with_detail(scalar_text(Some(value))),
            )
        })
        .collect()
}

/// A short one-line rendering of a scalar, for the `detail` field.
/// Containers render as their shape rather than their contents.
fn scalar_text(node: Option<&Node>) -> Option<String> {
    let node = node?;
    let text = match &node.value {
        Value::Str(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Int(i) => i.to_string(),
        Value::Float(f) => f.to_string(),
        Value::Seq(items) => format!("[{} items]", items.len()),
        Value::Map(_) | Value::Null => return None,
    };
    let text = text.replace(['\n', '\r'], " ");
    Some(if text.chars().count() > 60 {
        format!("{}…", text.chars().take(59).collect::<String>())
    } else {
        text
    })
}

fn merge(a: Span, b: Span) -> Span {
    Span {
        start: if before(a.start, b.start) {
            a.start
        } else {
            b.start
        },
        end: if before(a.end, b.end) { b.end } else { a.end },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::yaml::parse_str;

    fn outline_of(path: &str, src: &str) -> Vec<Symbol> {
        let parsed = parse_str(src).expect("test source must parse");
        outline(path, &parsed.docs)
    }

    fn names(symbols: &[Symbol]) -> Vec<&str> {
        symbols.iter().map(|s| s.name.as_str()).collect()
    }

    #[test]
    fn playbook_outlines_plays_with_their_tasks() {
        let src = "\
---
- name: Provision web servers
  hosts: web
  pre_tasks:
    - name: Update cache
      ansible.builtin.apt:
        update_cache: true
  tasks:
    - name: Install nginx
      ansible.builtin.apt:
        name: nginx
  handlers:
    - name: Restart nginx
      ansible.builtin.service:
        name: nginx
";
        let symbols = outline_of("site.yml", src);
        assert_eq!(names(&symbols), ["Provision web servers"]);
        assert_eq!(symbols[0].detail.as_deref(), Some("web"));
        assert_eq!(
            names(&symbols[0].children),
            ["Update cache", "Install nginx", "Restart nginx"]
        );
        // Section is surfaced only where it is not the plain `tasks:` one.
        let details: Vec<_> = symbols[0]
            .children
            .iter()
            .map(|s| s.detail.as_deref())
            .collect();
        assert_eq!(
            details,
            [
                Some("ansible.builtin.apt (pre_tasks)"),
                Some("ansible.builtin.apt"),
                Some("ansible.builtin.service (handlers)"),
            ]
        );
        assert_eq!(symbols[0].children[2].kind, kind::EVENT);
    }

    #[test]
    fn blocks_keep_their_nesting_unlike_the_lint_view() {
        let src = "\
- name: Guarded
  block:
    - name: Try this
      ansible.builtin.command: /bin/true
  rescue:
    - name: Recover
      ansible.builtin.debug:
        msg: oops
";
        let symbols = outline_of("roles/r/tasks/main.yml", src);
        assert_eq!(names(&symbols), ["Guarded"]);
        assert_eq!(symbols[0].kind, kind::NAMESPACE);
        assert_eq!(names(&symbols[0].children), ["Try this", "rescue"]);
        assert_eq!(names(&symbols[0].children[1].children), ["Recover"]);
    }

    #[test]
    fn unnamed_tasks_fall_back_to_their_module() {
        let symbols = outline_of("roles/r/tasks/main.yml", "- ansible.builtin.ping:\n");
        assert_eq!(names(&symbols), ["ansible.builtin.ping"]);
    }

    #[test]
    fn vars_files_outline_their_keys() {
        let symbols = outline_of(
            "group_vars/all.yml",
            "http_port: 80\nservers:\n  - a\n  - b\n",
        );
        assert_eq!(names(&symbols), ["http_port", "servers"]);
        assert_eq!(symbols[0].detail.as_deref(), Some("80"));
        assert_eq!(symbols[1].detail.as_deref(), Some("[2 items]"));
        assert_eq!(symbols[0].kind, kind::VARIABLE);
    }

    #[test]
    fn every_selection_is_contained_in_its_range() {
        let src = "\
---
- name: Play
  hosts: all
  tasks:
    - name: A task
      ansible.builtin.ping:
    - block:
        - name: Nested
          ansible.builtin.ping:
";
        fn check(symbols: &[Symbol]) {
            for symbol in symbols {
                assert!(
                    contains(symbol.span, symbol.selection),
                    "selection escaped range for {}",
                    symbol.name
                );
                check(&symbol.children);
            }
        }
        check(&outline_of("site.yml", src));
    }

    #[test]
    fn sibling_ranges_do_not_overlap() {
        let src = "\
- name: First
  ansible.builtin.ping:
- name: Second
  ansible.builtin.ping:
- name: Third
  ansible.builtin.ping:
";
        let symbols = outline_of("roles/r/tasks/main.yml", src);
        assert_eq!(names(&symbols), ["First", "Second", "Third"]);
        for pair in symbols.windows(2) {
            assert!(
                pair[0].span.end.line < pair[1].span.start.line,
                "{} (ends line {}) overlaps {} (starts line {})",
                pair[0].name,
                pair[0].span.end.line,
                pair[1].name,
                pair[1].span.start.line
            );
        }
        // Each task still covers both of its own lines.
        assert_eq!(
            (symbols[0].span.start.line, symbols[0].span.end.line),
            (1, 2)
        );
        assert_eq!(
            (symbols[1].span.start.line, symbols[1].span.end.line),
            (3, 4)
        );
    }

    #[test]
    fn children_stay_within_their_parent() {
        let src = "\
---
- name: Play one
  hosts: a
  tasks:
    - name: Task one
      ansible.builtin.ping:
- name: Play two
  hosts: b
  tasks:
    - name: Task two
      ansible.builtin.ping:
";
        let symbols = outline_of("site.yml", src);
        assert_eq!(names(&symbols), ["Play one", "Play two"]);
        for play in &symbols {
            for task in &play.children {
                assert!(
                    contains(play.span, task.span),
                    "{} escaped {}",
                    task.name,
                    play.name
                );
            }
        }
    }

    #[test]
    fn multi_document_files_outline_every_document() {
        let src = "---\n- hosts: a\n  tasks: []\n---\n- hosts: b\n  tasks: []\n";
        assert_eq!(outline_of("site.yml", src).len(), 2);
    }

    #[test]
    fn unrecognized_files_have_no_outline() {
        assert!(outline_of("data.yml", "- 1\n- 2\n").is_empty());
    }
}
