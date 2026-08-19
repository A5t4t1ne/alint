//! What Ansible will and will not accept for a declared type.
//!
//! Shared by [`super::args`] (module arguments) and [`super::keyword`]
//! (play/task keywords) so there is exactly one definition of Ansible's
//! boolean set and one answer to "would this actually fail?". Two copies
//! would drift, and a drifted copy means false positives on working
//! playbooks.
//!
//! # Why so little is checked
//!
//! Ansible coerces far more freely than its documented types suggest, and
//! a check that ignores this flags playbooks that run fine. Mirroring
//! [`ansible.module_utils.common.validation`][validation]:
//!
//! * **`str`/`path` are never checked.** `check_type_str` converts
//!   whatever it is given, so passing an int is not a type error.
//! * **`list`/`dict` are never checked.** A string is accepted and split
//!   — `groups: a,b` and `groups: [a, b]` both work — and ansible-core
//!   types the conditionals (`when`, `until`) as lists while accepting
//!   bare strings and booleans for them.
//! * **`bool`/`int`/`float` are checked**, and then only for values that
//!   genuinely cannot convert. `no_log: "yes"` is fine, because Ansible's
//!   boolean set contains the string `"yes"`; `no_log: asdf` is not.
//!
//! [validation]: https://github.com/ansible/ansible/blob/devel/lib/ansible/module_utils/common/validation.py

use crate::ansible::argspecs::ArgType;
use crate::yaml::{Node, Value};

/// Whether a value contains Jinja anywhere in a nested structure. A
/// templated value's runtime type is unknowable, so nothing about it can
/// be asserted.
pub fn is_templated(node: &Node) -> bool {
    let mut found = false;
    node.walk_strings(&mut |_, text| {
        if text.contains("{{") || text.contains("{%") {
            found = true;
        }
    });
    found
}

/// The English name of the expected type when `value` genuinely cannot be
/// converted to it, or `None` when Ansible would accept it.
///
/// Silence is the default: only the three types Ansible refuses to coerce
/// arbitrary values into are considered.
pub fn uncoercible(ty: ArgType, value: &Node) -> Option<&'static str> {
    match ty {
        ArgType::Str | ArgType::Path | ArgType::List | ArgType::Dict | ArgType::Raw => None,
        ArgType::Bool => (!coerces_to_bool(value)).then_some("a boolean"),
        ArgType::Int => (!coerces_to_number(value, true)).then_some("an integer"),
        ArgType::Float => (!coerces_to_number(value, false)).then_some("a number"),
    }
}

/// Ansible's boolean set (`module_utils.parsing.convert_bool`): the
/// strings `y/yes/on/1/true/t` and their negatives, plus the integers 1
/// and 0 and real booleans.
fn coerces_to_bool(node: &Node) -> bool {
    match &node.value {
        Value::Bool(_) => true,
        Value::Int(i) => *i == 0 || *i == 1,
        Value::Str(text) => matches!(
            text.trim().to_ascii_lowercase().as_str(),
            "y" | "yes" | "on" | "1" | "true" | "t" | "n" | "no" | "off" | "0" | "false" | "f"
        ),
        // An empty value is "key present, value omitted", which is too
        // ambiguous to call an error.
        Value::Null => true,
        Value::Float(_) | Value::Seq(_) | Value::Map(_) => false,
    }
}

fn coerces_to_number(node: &Node, integral: bool) -> bool {
    match &node.value {
        // Python's `int` accepts a bool, and so does Ansible's check.
        Value::Int(_) | Value::Bool(_) | Value::Null => true,
        Value::Float(_) => !integral,
        Value::Str(text) => {
            let text = text.trim();
            if integral {
                text.parse::<i64>().is_ok()
            } else {
                text.parse::<f64>().is_ok()
            }
        }
        Value::Seq(_) | Value::Map(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::yaml::parse_str;

    /// The value of `x` in a one-entry mapping, so real YAML resolution
    /// (quoted vs plain) is exercised rather than hand-built nodes.
    fn value(source: &str) -> Node {
        let parsed = parse_str(&format!("x: {source}\n")).expect("test source must parse");
        parsed.docs[0].get("x").expect("x").clone()
    }

    #[test]
    fn ansible_boolean_spellings_are_accepted() {
        for source in [
            "yes", "'yes'", "\"no\"", "true", "'1'", "0", "1", "on", "off", "N",
        ] {
            assert!(
                uncoercible(ArgType::Bool, &value(source)).is_none(),
                "{source} should be accepted as a boolean"
            );
        }
    }

    #[test]
    fn a_word_that_is_not_a_boolean_is_rejected() {
        for source in ["asdf", "maybe", "'2'", "3", "1.5"] {
            assert!(
                uncoercible(ArgType::Bool, &value(source)).is_some(),
                "{source} should not be accepted as a boolean"
            );
        }
    }

    #[test]
    fn integers_accept_numeric_strings_only() {
        assert!(uncoercible(ArgType::Int, &value("3")).is_none());
        assert!(uncoercible(ArgType::Int, &value("'3'")).is_none());
        assert!(uncoercible(ArgType::Int, &value("soon")).is_some());
        assert!(uncoercible(ArgType::Int, &value("[1, 2]")).is_some());
    }

    #[test]
    fn floats_accept_integers_but_integers_do_not_accept_floats() {
        assert!(uncoercible(ArgType::Float, &value("1.5")).is_none());
        assert!(uncoercible(ArgType::Float, &value("2")).is_none());
        assert!(uncoercible(ArgType::Int, &value("1.5")).is_some());
    }

    #[test]
    fn permissive_types_are_never_flagged() {
        for ty in [
            ArgType::Str,
            ArgType::Path,
            ArgType::List,
            ArgType::Dict,
            ArgType::Raw,
        ] {
            for source in ["asdf", "3", "true", "[a, b]", "{a: 1}"] {
                assert!(
                    uncoercible(ty, &value(source)).is_none(),
                    "{ty:?} should never be type-checked"
                );
            }
        }
    }

    #[test]
    fn an_omitted_value_is_not_an_error() {
        // `no_log:` with nothing after it is ambiguous, not wrong.
        assert!(uncoercible(ArgType::Bool, &value("")).is_none());
    }

    #[test]
    fn templates_are_detected_anywhere_in_a_value() {
        assert!(is_templated(&value("\"{{ enabled }}\"")));
        assert!(is_templated(&value("[a, \"{{ b }}\"]")));
        assert!(!is_templated(&value("plain")));
    }
}
