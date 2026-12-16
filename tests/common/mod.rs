//! Shared by the tests that run the alint binary.

use std::process::Command;

/// The alint binary, started without the environment of whoever runs the
/// tests: no `ANSIBLE_*` or `ALINT_*` variables, no `PATH` to find an
/// installed Ansible on, no `HOME`. That way a test means the same thing
/// on every machine (see `alint::env`). The only variables kept are those
/// test tooling needs in the child: `LLVM_*` (coverage) and `RUST_*`
/// (backtraces).
pub fn alint() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_alint"));
    command.env_clear();
    for (name, value) in std::env::vars_os() {
        let keep = name
            .to_str()
            .is_some_and(|name| name.starts_with("LLVM_") || name.starts_with("RUST_"));
        if keep {
            command.env(name, value);
        }
    }
    command
}
