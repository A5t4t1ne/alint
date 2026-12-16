//! The one door to the process environment.
//!
//! What alint reports depends on more than the files it lints: `ANSIBLE_*`
//! variables, `ALINT_ANSIBLE_LINT_VERSION`, the Ansible on `PATH`, `HOME`
//! and the machine-wide defaults under `/usr/share/ansible` and
//! `/etc/ansible`. That is the point when alint runs for real, since it
//! must see what Ansible would see, but it means a test can pass on one
//! machine and fail on the next, depending on the shell it ran from.
//!
//! So every read of the environment goes through here, and *isolated*
//! mode turns them all off: no variable is set and no machine-wide
//! default exists. The library's own unit tests start isolated; an
//! integration test calls [`isolate`] first.

use std::ffi::OsString;
use std::sync::atomic::{AtomicBool, Ordering};

static ISOLATED: AtomicBool = AtomicBool::new(cfg!(test));

/// Ignore the environment from now on, for the rest of the process:
/// every variable reads as unset and [`isolated`] is true. For tests,
/// which need the same answer on every machine.
#[doc(hidden)]
pub fn isolate() {
    ISOLATED.store(true, Ordering::Relaxed);
}

/// Let a test that is about this machine read the real environment.
#[cfg(test)]
pub(crate) fn set_isolated(isolated: bool) {
    ISOLATED.store(isolated, Ordering::Relaxed);
}

/// Whether the environment is being ignored. Code that falls back on a
/// machine-wide location (`/etc/ansible/ansible.cfg`, `~/.ansible/...`)
/// checks this too, since those are environment as much as variables.
pub fn isolated() -> bool {
    ISOLATED.load(Ordering::Relaxed)
}

/// [`std::env::var_os`], or `None` when isolated.
pub fn var_os(name: &str) -> Option<OsString> {
    if isolated() {
        return None;
    }
    std::env::var_os(name)
}

/// [`std::env::var`] as an `Option`: `None` when the variable is unset,
/// not Unicode, or the environment is isolated.
pub fn var(name: &str) -> Option<String> {
    var_os(name)?.into_string().ok()
}
