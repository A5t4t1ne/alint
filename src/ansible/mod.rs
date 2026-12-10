//! Ansible semantics layered over the YAML tree: file classification,
//! play/task extraction and static vocabulary (keywords, builtin modules).

pub mod argspecs;
pub mod collections;
pub mod file;
pub mod keyword_types;
pub mod keywords;
pub mod kinds;
pub mod roles;
pub mod splitter;
pub mod task;

pub use file::{classify, classify_like_ansible_lint, role_of, FileKind, LintFile, Workspace};
pub use task::{plays, tasks, Action, Play, Task};
