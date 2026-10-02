#!/usr/bin/env python3
"""Generate src/ansible/argspecs.rs from the installed ansible-core.

This is the *only* place ansible-core is needed: it runs at development
time, and its output is committed. The linter itself never shells out to
Python, which is the whole point of alint.

    python3 tools/gen-argspecs.py > src/ansible/argspecs.rs

Regenerate when bumping the ansible-core baseline; the version used is
recorded in the generated file's header.
"""

import json
import subprocess
import sys

# Documented "options" that are not real dict parameters. Ansible's docs
# use these to describe the free-form string a module accepts instead of
# (or alongside) a mapping, e.g. `command: echo hi`. alint models that as
# `Action::free_form`, so carrying them as parameters would both invent
# arguments nobody passes and hide genuinely unknown ones.
PSEUDO_PARAMS = {"free_form", "free-form", "key_value"}

# Modules that accept keys beyond the ones they document. Their argument
# spec is open by design, so unknown-parameter checking must be disabled
# for them or every real use would be flagged:
#   set_fact: any fact name at all
#   add_host: any host variable alongside name/groups
# This list is deliberately explicit rather than inferred: getting it
# wrong produces false positives on completely valid playbooks.
ARBITRARY_PARAM_MODULES = {"set_fact", "add_host"}

TYPES = {
    "str": "Str",
    "bool": "Bool",
    "int": "Int",
    "float": "Float",
    "list": "List",
    "dict": "Dict",
    "path": "Path",
    "raw": "Raw",
    "jsonarg": "Str",
    "bytes": "Str",
    "bits": "Str",
    # An undocumented type is treated as `raw`, i.e. never type-checked.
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

    listing = json.loads(run(["ansible-doc", "--json", "--list", "-t", "module", "ansible.builtin"]))
    names = sorted(listing)
    docs = json.loads(run(["ansible-doc", "--json", "-t", "module", *names]))

    modules = []
    for fqcn in names:
        short = fqcn.rsplit(".", 1)[-1]
        doc = (docs.get(fqcn) or {}).get("doc") or {}
        options = doc.get("options") or {}

        params = []
        for name, option in sorted(options.items()):
            if name in PSEUDO_PARAMS:
                continue
            choices = option.get("choices") or []
            # Newer ansible-doc emits choices as a mapping of value ->
            # description; older versions emit a plain list.
            if isinstance(choices, dict):
                choices = list(choices.keys())
            params.append(
                {
                    "name": name,
                    "ty": TYPES.get(option.get("type"), "Raw"),
                    "required": bool(option.get("required")),
                    "aliases": sorted(option.get("aliases") or []),
                    "choices": [str(c) for c in choices],
                }
            )

        # A module left with no real parameters tells us nothing useful,
        # and treating it as "documents everything" would flag any
        # argument at all. `meta` (free-form only) lands here.
        arbitrary = short in ARBITRARY_PARAM_MODULES or not params
        modules.append({"name": short, "params": params, "arbitrary": arbitrary})

    modules.sort(key=lambda m: m["name"])
    emit(modules, version)


def emit(modules, version):
    param_count = sum(len(m["params"]) for m in modules)
    buf = []
    out = buf.append

    out(f'''//! Argument specifications for the `ansible.builtin` modules.
//!
//! GENERATED FILE — do not edit by hand.
//! Regenerate with `python3 tools/gen-argspecs.py > src/ansible/argspecs.rs`.
//!
//! Source: {version}
//! Covers {len(modules)} modules and {param_count} parameters.
//!
//! Vendoring this table is what lets the `args` rule check module
//! arguments without alint ever depending on Python at lint time. Only
//! `ansible.builtin` is covered here; other collections' modules are read
//! from the installed collection at lint time instead (see
//! `crate::ansible::collections`), and a module found in neither produces
//! no findings rather than guesses.

/// A parameter's declared type. Only the distinctions the `args` rule
/// acts on are modelled; everything Ansible would coerce freely collapses
/// into a type the rule ignores.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArgType {{
    Str,
    Bool,
    Int,
    Float,
    List,
    Dict,
    Path,
    Raw,
}}

pub struct Param {{
    pub name: &'static str,
    pub ty: ArgType,
    pub required: bool,
    /// Alternative spellings Ansible accepts for this parameter.
    pub aliases: &'static [&'static str],
    /// Permitted values, empty when the parameter is not an enumeration.
    pub choices: &'static [&'static str],
}}

impl Param {{
    /// Whether `name` refers to this parameter, by its own name or any
    /// alias.
    pub fn matches(&self, name: &str) -> bool {{
        self.name == name || self.aliases.contains(&name)
    }}
}}

pub struct ModuleSpec {{
    pub name: &'static str,
    /// Sorted by name.
    pub params: &'static [Param],
    /// The module accepts keys beyond those it documents (`set_fact`
    /// takes any fact name), so unknown parameters cannot be detected.
    pub arbitrary_params: bool,
}}

impl ModuleSpec {{
    pub fn param(&self, name: &str) -> Option<&'static Param> {{
        self.params.iter().find(|param| param.matches(name))
    }}
}}

/// Look up a module by its short (unqualified) name.
pub fn spec(module: &str) -> Option<&'static ModuleSpec> {{
    MODULES
        .binary_search_by_key(&module, |spec| spec.name)
        .ok()
        .map(|index| &MODULES[index])
}}

/// Every `ansible.builtin` module, sorted by name for binary search.
pub static MODULES: &[ModuleSpec] = &[
''')

    for module in modules:
        out(f'    ModuleSpec {{\n')
        out(f'        name: {rust_str(module["name"])},\n')
        out(f'        arbitrary_params: {str(module["arbitrary"]).lower()},\n')
        if not module["params"]:
            out(f'        params: &[],\n')
        else:
            out(f'        params: &[\n')
            for param in module["params"]:
                aliases = ", ".join(rust_str(a) for a in param["aliases"])
                choices = ", ".join(rust_str(c) for c in param["choices"])
                out(f'            Param {{\n')
                out(f'                name: {rust_str(param["name"])},\n')
                out(f'                ty: ArgType::{param["ty"]},\n')
                out(f'                required: {str(param["required"]).lower()},\n')
                out(f'                aliases: &[{aliases}],\n')
                out(f'                choices: &[{choices}],\n')
                out(f'            }},\n')
            out(f'        ],\n')
        out(f'    }},\n')

    out('''];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_is_sorted_for_binary_search() {
        assert!(MODULES.windows(2).all(|w| w[0].name < w[1].name));
        for module in MODULES {
            assert!(
                module.params.windows(2).all(|w| w[0].name < w[1].name),
                "{} has unsorted params",
                module.name
            );
        }
    }

    #[test]
    fn lookup_finds_modules_and_their_parameters() {
        let apt = spec("apt").expect("apt should be in the table");
        assert!(apt.param("name").is_some());
        // `pkg` is a documented alias of `name`.
        assert!(apt.param("pkg").is_some());
        assert!(apt.param("no_such_parameter").is_none());
        assert!(spec("not_a_module").is_none());
    }

    #[test]
    fn pseudo_parameters_are_not_in_the_table() {
        // `free_form` documents the string form of `command: echo hi`,
        // not a key anybody writes in a mapping.
        let command = spec("command").expect("command should be in the table");
        assert!(command.param("free_form").is_none());
        assert!(command.param("chdir").is_some());
    }

    #[test]
    fn open_ended_modules_are_marked() {
        assert!(spec("set_fact").expect("set_fact").arbitrary_params);
        assert!(spec("add_host").expect("add_host").arbitrary_params);
        assert!(!spec("apt").expect("apt").arbitrary_params);
    }

    #[test]
    fn choices_and_requirements_survived_generation() {
        let apt = spec("apt").expect("apt");
        let state = apt.param("state").expect("apt has a state parameter");
        assert!(state.choices.contains(&"present"));

        let file = spec("file").expect("file");
        assert!(file.param("path").expect("file has a path").required);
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
