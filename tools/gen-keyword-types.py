#!/usr/bin/env python3
"""Generate src/ansible/keyword_types.rs from the installed ansible-core.

ansible-core is needed only at development time, the output is
committed, and the linter never shells out to Python.

    python3 tools/gen-keyword-types.py > src/ansible/keyword_types.rs

Module argument specs are read from the installed ansible-core at lint
time (src/ansible/collections.rs); this describes what a *play or task
keyword* accepts instead — `no_log`, `check_mode`, `retries` and friends,
which live on the task mapping rather than inside the module's arguments
and are therefore invisible to the `args` rule. Keyword types are not in
any documentation block alint could read at lint time (ansible-core
declares them in Python class attributes), hence the generated table:
57 entries of name, type and where the keyword applies.

Regenerate when bumping the ansible-core baseline; the version used is
recorded in the generated file's header.
"""

import json
import subprocess
import sys

# ansible-doc's keyword types, mapped onto the same `ArgType` the module
# argument specs use so both tables share one vocabulary — and one
# definition of what Ansible will and will not coerce.
TYPES = {
    "str": "Str",
    "string": "Str",
    "bool": "Bool",
    "int": "Int",
    "float": "Float",
    "list": "List",
    "dict": "Dict",
    # `class` is an internal object (loop_control); an absent type means
    # ansible-core does not constrain it (register). Both become `Raw`,
    # which the rule never type-checks.
    "class": "Raw",
    None: "Raw",
}


def run(args):
    result = subprocess.run(args, capture_output=True, text=True)
    if result.returncode != 0:
        sys.exit(f"{' '.join(args)} failed:\n{result.stderr}")
    return result.stdout


def rust_str(text):
    escaped = str(text).replace("\\", "\\\\").replace('"', '\\"')
    return f'"{escaped}"'


def main():
    version = run(["ansible-doc", "--version"]).splitlines()[0].strip()
    names = sorted(json.loads(run(["ansible-doc", "--json", "-t", "keyword", "--list"])))
    docs = json.loads(run(["ansible-doc", "--json", "-t", "keyword", *names]))

    keywords = []
    for name in names:
        entry = docs.get(name) or {}
        applies = entry.get("applies_to") or []
        on_play, on_task = "Play" in applies, "Task" in applies
        if not (on_play or on_task):
            continue
        keywords.append(
            {
                "name": name,
                "ty": TYPES.get(entry.get("type"), "Raw"),
                "on_play": on_play,
                "on_task": on_task,
            }
        )
    keywords.sort(key=lambda k: k["name"])
    emit(keywords, version)


def emit(keywords, version):
    buf = []
    out = buf.append
    checkable = sum(1 for k in keywords if k["ty"] in ("Bool", "Int", "Float"))

    out(f'''//! Types of the play and task keywords.
//!
//! GENERATED FILE — do not edit by hand.
//! Regenerate with
//! `python3 tools/gen-keyword-types.py > src/ansible/keyword_types.rs`.
//!
//! Source: {version}
//! Covers {len(keywords)} keywords, {checkable} of which carry a type the
//! `keyword` rule can actually check.
//!
//! [`super::argspecs`] describes what a *module* accepts; this describes
//! what a *keyword* accepts. The distinction matters because they live in
//! different places: `no_log` sits on the task mapping, while
//! `update_cache` sits inside the module's own arguments, so the `args`
//! rule never sees the former.
//!
//! Types are recorded faithfully, including the ones nothing checks —
//! deciding what is worth flagging is the rule's job, not this table's.
//! In particular the conditionals (`when`, `changed_when`, `failed_when`,
//! `until`) are typed `list` by ansible-core but accept a bare string or
//! boolean, which is exactly why `List` is never type-checked.

use super::argspecs::ArgType;

pub struct KeywordSpec {{
    pub name: &'static str,
    pub ty: ArgType,
    /// Valid directly on a play.
    pub on_play: bool,
    /// Valid on a task or handler.
    pub on_task: bool,
}}

/// Every play/task keyword, sorted by name for binary search.
pub static KEYWORDS: &[KeywordSpec] = &[
''')

    for keyword in keywords:
        out("    KeywordSpec {\n")
        out(f'        name: {rust_str(keyword["name"])},\n')
        out(f'        ty: ArgType::{keyword["ty"]},\n')
        out(f'        on_play: {str(keyword["on_play"]).lower()},\n')
        out(f'        on_task: {str(keyword["on_task"]).lower()},\n')
        out("    },\n")

    out('''];

/// Look up a keyword by name.
pub fn keyword(name: &str) -> Option<&'static KeywordSpec> {
    KEYWORDS
        .binary_search_by_key(&name, |spec| spec.name)
        .ok()
        .map(|index| &KEYWORDS[index])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_is_sorted_for_binary_search() {
        assert!(KEYWORDS.windows(2).all(|w| w[0].name < w[1].name));
    }

    #[test]
    fn the_checkable_keywords_carry_their_types() {
        assert_eq!(keyword("no_log").expect("no_log").ty, ArgType::Bool);
        assert_eq!(keyword("check_mode").expect("check_mode").ty, ArgType::Bool);
        assert_eq!(keyword("ignore_errors").expect("ignore_errors").ty, ArgType::Bool);
        assert_eq!(keyword("retries").expect("retries").ty, ArgType::Int);
        assert_eq!(keyword("delay").expect("delay").ty, ArgType::Float);
    }

    #[test]
    fn conditionals_are_lists_and_therefore_never_checked() {
        // `when: "x == 1"` is a string and `when: true` is a boolean, yet
        // ansible-core types the keyword as a list. Checking it would
        // flag almost every playbook ever written.
        for name in ["when", "changed_when", "failed_when", "until"] {
            assert_eq!(keyword(name).expect(name).ty, ArgType::List);
        }
    }

    #[test]
    fn scope_is_recorded() {
        let no_log = keyword("no_log").expect("no_log");
        assert!(no_log.on_play && no_log.on_task);
        // `retries` is a task-level concept only.
        assert!(!keyword("retries").expect("retries").on_play);
        // `hosts` never appears on a task.
        assert!(keyword("hosts").is_none_or(|spec| !spec.on_task));
    }

    #[test]
    fn unknown_names_resolve_to_nothing() {
        assert!(keyword("definitely_not_a_keyword").is_none());
    }
}
''')

    sys.stdout.write(rustfmt("".join(buf)))


def rustfmt(source):
    """Format generated Rust exactly as `cargo fmt` would.

    Without this the committed file is unformatted, so `cargo fmt` would
    rewrite it and the regenerate-and-diff drift check would then fail
    against a file nobody edited. The edition must match Cargo.toml's or
    rustfmt makes different choices.
    """
    result = subprocess.run(
        ["rustfmt", "--edition", "2021", "--emit", "stdout"],
        input=source,
        capture_output=True,
        text=True,
    )
    if result.returncode != 0:
        sys.exit(
            "rustfmt failed; the generated file would not match `cargo fmt`:\n"
            + result.stderr
        )
    # `--emit stdout` prefixes a `stdin:` banner line.
    body = result.stdout
    return body.split("\n", 1)[1] if body.startswith("stdin:") else body


if __name__ == "__main__":
    main()
