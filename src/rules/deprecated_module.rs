//! `deprecated-module` — a task uses a module that has been deprecated
//! for years and is kept, if at all, only for backwards compatibility.
//!
//! Upstream's list is fixed and old; most of its entries are long gone
//! from Ansible, so a task using one already fails `syntax-check`. The
//! entry that still matters is `include`: ansible-core 2.16 still loads
//! it (see [`crate::ansible::collections::Collections::is_builtin_task`]),
//! so a project on that core gets this finding where a newer core
//! refuses the playbook outright.

use crate::ansible::Task;
use crate::config::Profile;
use crate::rules::{Ctx, Rule};

pub struct DeprecatedModuleRule;

/// Upstream's `_modules`, sorted for `binary_search` (a test checks).
const DEPRECATED_MODULES: &[&str] = &[
    "accelerate",
    "aos_asn_pool",
    "aos_blueprint",
    "aos_blueprint_param",
    "aos_blueprint_virtnet",
    "aos_device",
    "aos_external_router",
    "aos_ip_pool",
    "aos_logical_device",
    "aos_logical_device_map",
    "aos_login",
    "aos_rack_type",
    "aos_template",
    "azure",
    "cl_bond",
    "cl_bridge",
    "cl_img_install",
    "cl_interface",
    "cl_interface_policy",
    "cl_license",
    "cl_ports",
    "cs_nic",
    "docker",
    "ec2_ami_find",
    "ec2_ami_search",
    "ec2_remote_facts",
    "ec2_vpc",
    "include",
    "kubernetes",
    "netscaler",
    "nxos_ip_interface",
    "nxos_mtu",
    "nxos_portchannel",
    "nxos_switchport",
    "oc",
    "panos_nat_policy",
    "panos_security_policy",
    "vsphere_guest",
    "win_msi",
];

impl Rule for DeprecatedModuleRule {
    fn id(&self) -> &'static str {
        "deprecated-module"
    }

    fn description(&self) -> &'static str {
        "Deprecated module"
    }

    fn profile(&self) -> Option<Profile> {
        Some(Profile::Basic)
    }

    fn tags(&self) -> &'static [&'static str] {
        &["deprecations"]
    }

    fn check_task(&self, task: &Task, ctx: &mut Ctx) {
        let Some(action) = &task.action else { return };
        // Upstream compares the name as written, less `ansible.builtin.`
        // and `ansible.legacy.`: another collection's `docker` is not
        // the one that was deprecated.
        let name = action
            .module
            .strip_prefix("ansible.builtin.")
            .or_else(|| action.module.strip_prefix("ansible.legacy."))
            .unwrap_or(action.module);
        // A module the installed Ansible has removed is no longer merely
        // deprecated: the syntax check reports it, and upstream, which
        // lints nothing else in a playbook that fails that check, says
        // no more.
        let removed = ctx
            .file
            .collections
            .is_some_and(|collections| collections.removed_message(action.module).is_some());
        if !removed && DEPRECATED_MODULES.binary_search(&name).is_ok() {
            ctx.report(
                "deprecated-module",
                action.key_span,
                format!("`{name}` is a deprecated module; usage is discouraged"),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::testutil::{has_rule, lint, lint_with_config};

    #[test]
    fn the_list_is_sorted() {
        assert!(DEPRECATED_MODULES.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn include_is_deprecated_and_its_successors_are_not() {
        // Without an ansible-core to say whether `include` still loads.
        let config = crate::config::Config::default();
        let task = |action: &str| format!("---\n- name: T\n  {action}: x.yml\n");
        let found = |action: &str| {
            has_rule(
                &lint_with_config("tasks/main.yml", &task(action), &config),
                "deprecated-module",
            )
        };
        for action in ["include", "ansible.builtin.include"] {
            assert!(found(action), "{action}");
        }
        for action in ["include_tasks", "import_tasks", "acme.tools.include"] {
            assert!(!found(action), "{action}");
        }
    }

    /// The fixture ansible-core has removed `include`, as 2.17 did: the
    /// syntax check says so, and this rule says nothing more.
    #[test]
    fn a_removed_module_is_left_to_the_syntax_check() {
        let results = lint("tasks/main.yml", "---\n- name: T\n  include: x.yml\n");
        assert!(!has_rule(&results, "deprecated-module"), "{results:?}");
    }
}
