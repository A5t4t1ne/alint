//! Module argument specifications: what a module accepts, as the `args`
//! rule and the editor's completion use it.
//!
//! These are only the types. The specs themselves are read at lint time
//! from what is installed — `ansible.builtin` modules from ansible-core,
//! the rest from their collections — by [`super::collections`], so alint
//! ships no copy of any module's documentation and always describes the
//! version actually installed.

/// A parameter's declared type. Only the distinctions the `args` rule
/// acts on are modelled; everything Ansible would coerce freely collapses
/// into a type the rule ignores.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArgType {
    Str,
    Bool,
    Int,
    Float,
    List,
    Dict,
    Path,
    Raw,
}

pub struct Param {
    pub name: &'static str,
    pub ty: ArgType,
    pub required: bool,
    /// Alternative spellings Ansible accepts for this parameter.
    pub aliases: &'static [&'static str],
    /// Permitted values, empty when the parameter is not an enumeration.
    pub choices: &'static [&'static str],
}

impl Param {
    /// Whether `name` refers to this parameter, by its own name or any
    /// alias.
    pub fn matches(&self, name: &str) -> bool {
        self.name == name || self.aliases.contains(&name)
    }
}

pub struct ModuleSpec {
    pub name: &'static str,
    /// Sorted by name.
    pub params: &'static [Param],
    /// The module accepts keys beyond those it documents (`set_fact`
    /// takes any fact name), so unknown parameters cannot be detected.
    pub arbitrary_params: bool,
    /// The module's source defines (or imports) a `main()`: it runs as a
    /// module rather than only documenting an action plugin.
    pub has_main: bool,
}

impl ModuleSpec {
    pub fn param(&self, name: &str) -> Option<&'static Param> {
        self.params.iter().find(|param| param.matches(name))
    }
}
