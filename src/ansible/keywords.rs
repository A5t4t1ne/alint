//! Static vocabulary tables: task keywords and `ansible.builtin` modules.
//!
//! Both tables are sorted `&'static` slices searched with `binary_search` —
//! no allocation, no lazy initialization, and a unit test guarantees the
//! sort order so a careless edit cannot silently break lookups.

/// Keywords valid on a task (play/block keywords that also apply to tasks
/// included). Any other key on a task mapping is the module being invoked.
pub static TASK_KEYWORDS: &[&str] = &[
    "action",
    "always",
    "any_errors_fatal",
    "args",
    "async",
    "become",
    "become_exe",
    "become_flags",
    "become_method",
    "become_user",
    "block",
    "changed_when",
    "check_mode",
    "collections",
    "connection",
    "debugger",
    "delay",
    "delegate_facts",
    "delegate_to",
    "diff",
    "environment",
    "failed_when",
    "ignore_errors",
    "ignore_unreachable",
    "listen",
    "local_action",
    "loop",
    "loop_control",
    "module_defaults",
    "name",
    "no_log",
    "notify",
    "poll",
    "register",
    "remote_user",
    "rescue",
    "retries",
    "run_once",
    "tags",
    "throttle",
    "timeout",
    "until",
    "vars",
    "when",
];

/// Modules shipped in `ansible.builtin` (ansible-core 2.16+).
pub static BUILTIN_MODULES: &[&str] = &[
    "add_host",
    "apt",
    "apt_key",
    "apt_repository",
    "assemble",
    "assert",
    "async_status",
    "blockinfile",
    "command",
    "copy",
    "cron",
    "deb822_repository",
    "debconf",
    "debug",
    "dnf",
    "dnf5",
    "dpkg_selections",
    "expect",
    "fail",
    "fetch",
    "file",
    "find",
    "gather_facts",
    "get_url",
    "getent",
    "git",
    "group",
    "group_by",
    "hostname",
    "import_playbook",
    "import_role",
    "import_tasks",
    "include_role",
    "include_tasks",
    "include_vars",
    "iptables",
    "known_hosts",
    "lineinfile",
    "meta",
    "package",
    "package_facts",
    "pause",
    "ping",
    "pip",
    "raw",
    "reboot",
    "replace",
    "rpm_key",
    "script",
    "service",
    "service_facts",
    "set_fact",
    "set_stats",
    "setup",
    "shell",
    "slurp",
    "stat",
    "subversion",
    "systemd",
    "systemd_service",
    "sysvinit",
    "tempfile",
    "template",
    "unarchive",
    "uri",
    "user",
    "validate_argument_spec",
    "wait_for",
    "wait_for_connection",
    "yum",
    "yum_repository",
];

/// True if `key` is a task keyword rather than a module name. `with_*`
/// lookup-loop keys (`with_items`, `with_dict`, ...) are open-ended, so
/// they are matched by prefix.
pub fn is_task_keyword(key: &str) -> bool {
    TASK_KEYWORDS.binary_search(&key).is_ok() || key.starts_with("with_")
}

pub fn is_builtin_module(name: &str) -> bool {
    BUILTIN_MODULES.binary_search(&name).is_ok()
}

/// Python 3 reserved words. Ansible variables end up as Python
/// identifiers (Jinja context, `vars()`, template globals), so a
/// variable named e.g. `class` or `import` breaks in ways that are
/// surprising and hard to diagnose. Used by `var-naming[no-keyword]`.
pub static PYTHON_KEYWORDS: &[&str] = &[
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue",
    "def", "del", "elif", "else", "except", "finally", "for", "from", "global", "if", "import",
    "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while",
    "with", "yield",
];

/// Ansible's own "magic" variables (facts and loop/inventory context).
/// Shadowing one of these with a user variable silently breaks whatever
/// relied on the original value. `ansible_*`-prefixed facts are matched
/// separately by prefix rather than listed here. Used by
/// `var-naming[no-reserved]`.
pub static RESERVED_VAR_NAMES: &[&str] = &[
    "group_names",
    "groups",
    "hostvars",
    "inventory_dir",
    "inventory_file",
    "inventory_hostname",
    "inventory_hostname_short",
    "omit",
    "play_hosts",
    "playbook_dir",
    "role_name",
    "role_names",
    "role_path",
];

pub fn is_python_keyword(name: &str) -> bool {
    PYTHON_KEYWORDS.binary_search(&name).is_ok()
}

pub fn is_reserved_var_name(name: &str) -> bool {
    name.starts_with("ansible_") || RESERVED_VAR_NAMES.binary_search(&name).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_are_sorted_for_binary_search() {
        assert!(TASK_KEYWORDS.windows(2).all(|w| w[0] < w[1]));
        assert!(BUILTIN_MODULES.windows(2).all(|w| w[0] < w[1]));
        assert!(PYTHON_KEYWORDS.windows(2).all(|w| w[0] < w[1]));
        assert!(RESERVED_VAR_NAMES.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn keyword_lookup() {
        assert!(is_task_keyword("become"));
        assert!(is_task_keyword("with_items"));
        assert!(!is_task_keyword("command"));
        assert!(is_builtin_module("command"));
        assert!(!is_builtin_module("posix_mount"));
    }

    #[test]
    fn python_keyword_and_reserved_name_lookup() {
        assert!(is_python_keyword("class"));
        assert!(is_python_keyword("import"));
        assert!(!is_python_keyword("classroom"));
        assert!(is_reserved_var_name("groups"));
        assert!(is_reserved_var_name("ansible_facts"));
        assert!(!is_reserved_var_name("my_groups"));
    }
}
