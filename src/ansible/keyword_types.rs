//! Types of the play and task keywords.
//!
//! GENERATED FILE — do not edit by hand.
//! Regenerate with
//! `python3 tools/gen-keyword-types.py > src/ansible/keyword_types.rs`.
//!
//! Source: ansible-doc [core 2.21.2]
//! Covers 57 keywords, 19 of which carry a type the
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

pub struct KeywordSpec {
    pub name: &'static str,
    pub ty: ArgType,
    /// Valid directly on a play.
    pub on_play: bool,
    /// Valid on a task or handler.
    pub on_task: bool,
}

/// Every play/task keyword, sorted by name for binary search.
pub static KEYWORDS: &[KeywordSpec] = &[
    KeywordSpec {
        name: "action",
        ty: ArgType::Str,
        on_play: false,
        on_task: true,
    },
    KeywordSpec {
        name: "any_errors_fatal",
        ty: ArgType::Bool,
        on_play: true,
        on_task: true,
    },
    KeywordSpec {
        name: "args",
        ty: ArgType::Dict,
        on_play: false,
        on_task: true,
    },
    KeywordSpec {
        name: "async",
        ty: ArgType::Int,
        on_play: false,
        on_task: true,
    },
    KeywordSpec {
        name: "become",
        ty: ArgType::Bool,
        on_play: true,
        on_task: true,
    },
    KeywordSpec {
        name: "become_exe",
        ty: ArgType::Str,
        on_play: true,
        on_task: true,
    },
    KeywordSpec {
        name: "become_flags",
        ty: ArgType::Str,
        on_play: true,
        on_task: true,
    },
    KeywordSpec {
        name: "become_method",
        ty: ArgType::Str,
        on_play: true,
        on_task: true,
    },
    KeywordSpec {
        name: "become_user",
        ty: ArgType::Str,
        on_play: true,
        on_task: true,
    },
    KeywordSpec {
        name: "changed_when",
        ty: ArgType::List,
        on_play: false,
        on_task: true,
    },
    KeywordSpec {
        name: "check_mode",
        ty: ArgType::Bool,
        on_play: true,
        on_task: true,
    },
    KeywordSpec {
        name: "collections",
        ty: ArgType::List,
        on_play: true,
        on_task: true,
    },
    KeywordSpec {
        name: "connection",
        ty: ArgType::Str,
        on_play: true,
        on_task: true,
    },
    KeywordSpec {
        name: "debugger",
        ty: ArgType::Str,
        on_play: true,
        on_task: true,
    },
    KeywordSpec {
        name: "delay",
        ty: ArgType::Float,
        on_play: false,
        on_task: true,
    },
    KeywordSpec {
        name: "delegate_facts",
        ty: ArgType::Bool,
        on_play: false,
        on_task: true,
    },
    KeywordSpec {
        name: "delegate_to",
        ty: ArgType::Str,
        on_play: false,
        on_task: true,
    },
    KeywordSpec {
        name: "diff",
        ty: ArgType::Bool,
        on_play: true,
        on_task: true,
    },
    KeywordSpec {
        name: "environment",
        ty: ArgType::List,
        on_play: true,
        on_task: true,
    },
    KeywordSpec {
        name: "fact_path",
        ty: ArgType::Str,
        on_play: true,
        on_task: false,
    },
    KeywordSpec {
        name: "failed_when",
        ty: ArgType::List,
        on_play: false,
        on_task: true,
    },
    KeywordSpec {
        name: "force_handlers",
        ty: ArgType::Bool,
        on_play: true,
        on_task: false,
    },
    KeywordSpec {
        name: "gather_facts",
        ty: ArgType::Bool,
        on_play: true,
        on_task: false,
    },
    KeywordSpec {
        name: "gather_subset",
        ty: ArgType::List,
        on_play: true,
        on_task: false,
    },
    KeywordSpec {
        name: "gather_timeout",
        ty: ArgType::Int,
        on_play: true,
        on_task: false,
    },
    KeywordSpec {
        name: "handlers",
        ty: ArgType::List,
        on_play: true,
        on_task: false,
    },
    KeywordSpec {
        name: "hosts",
        ty: ArgType::List,
        on_play: true,
        on_task: false,
    },
    KeywordSpec {
        name: "ignore_errors",
        ty: ArgType::Bool,
        on_play: true,
        on_task: true,
    },
    KeywordSpec {
        name: "ignore_unreachable",
        ty: ArgType::Bool,
        on_play: true,
        on_task: true,
    },
    KeywordSpec {
        name: "loop",
        ty: ArgType::List,
        on_play: false,
        on_task: true,
    },
    KeywordSpec {
        name: "loop_control",
        ty: ArgType::Raw,
        on_play: false,
        on_task: true,
    },
    KeywordSpec {
        name: "max_fail_percentage",
        ty: ArgType::Raw,
        on_play: true,
        on_task: false,
    },
    KeywordSpec {
        name: "module_defaults",
        ty: ArgType::List,
        on_play: true,
        on_task: true,
    },
    KeywordSpec {
        name: "name",
        ty: ArgType::Str,
        on_play: true,
        on_task: true,
    },
    KeywordSpec {
        name: "no_log",
        ty: ArgType::Bool,
        on_play: true,
        on_task: true,
    },
    KeywordSpec {
        name: "notify",
        ty: ArgType::List,
        on_play: false,
        on_task: true,
    },
    KeywordSpec {
        name: "order",
        ty: ArgType::Str,
        on_play: true,
        on_task: false,
    },
    KeywordSpec {
        name: "poll",
        ty: ArgType::Int,
        on_play: false,
        on_task: true,
    },
    KeywordSpec {
        name: "port",
        ty: ArgType::Int,
        on_play: true,
        on_task: true,
    },
    KeywordSpec {
        name: "post_tasks",
        ty: ArgType::List,
        on_play: true,
        on_task: false,
    },
    KeywordSpec {
        name: "pre_tasks",
        ty: ArgType::List,
        on_play: true,
        on_task: false,
    },
    KeywordSpec {
        name: "register",
        ty: ArgType::Raw,
        on_play: false,
        on_task: true,
    },
    KeywordSpec {
        name: "remote_user",
        ty: ArgType::Str,
        on_play: true,
        on_task: true,
    },
    KeywordSpec {
        name: "retries",
        ty: ArgType::Int,
        on_play: false,
        on_task: true,
    },
    KeywordSpec {
        name: "roles",
        ty: ArgType::List,
        on_play: true,
        on_task: false,
    },
    KeywordSpec {
        name: "run_once",
        ty: ArgType::Bool,
        on_play: true,
        on_task: true,
    },
    KeywordSpec {
        name: "serial",
        ty: ArgType::List,
        on_play: true,
        on_task: false,
    },
    KeywordSpec {
        name: "strategy",
        ty: ArgType::Str,
        on_play: true,
        on_task: false,
    },
    KeywordSpec {
        name: "tags",
        ty: ArgType::List,
        on_play: true,
        on_task: true,
    },
    KeywordSpec {
        name: "tasks",
        ty: ArgType::List,
        on_play: true,
        on_task: false,
    },
    KeywordSpec {
        name: "throttle",
        ty: ArgType::Int,
        on_play: true,
        on_task: true,
    },
    KeywordSpec {
        name: "timeout",
        ty: ArgType::Int,
        on_play: true,
        on_task: true,
    },
    KeywordSpec {
        name: "until",
        ty: ArgType::List,
        on_play: false,
        on_task: true,
    },
    KeywordSpec {
        name: "vars",
        ty: ArgType::Dict,
        on_play: true,
        on_task: true,
    },
    KeywordSpec {
        name: "vars_files",
        ty: ArgType::List,
        on_play: true,
        on_task: false,
    },
    KeywordSpec {
        name: "vars_prompt",
        ty: ArgType::List,
        on_play: true,
        on_task: false,
    },
    KeywordSpec {
        name: "when",
        ty: ArgType::List,
        on_play: false,
        on_task: true,
    },
];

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
        assert_eq!(
            keyword("ignore_errors").expect("ignore_errors").ty,
            ArgType::Bool
        );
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
