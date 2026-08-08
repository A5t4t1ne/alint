//! A Language Server Protocol server over the same lint pipeline the CLI
//! uses.
//!
//! # Why this fits
//!
//! [`crate::runner::lint_source`] is a buffer-in, findings-out function
//! with no filesystem dependency, which is precisely the shape a language
//! server needs: an editor holds unsaved text, and the server must lint
//! *that*, not what is on disk. Nothing in this module reaches into the
//! rule pipeline — it calls the same entry point with the same config and
//! the same rule selection the binary would, so `alint` on the command
//! line and `alint --lsp` in an editor always agree.
//!
//! # Why it is hand-written
//!
//! No async runtime, no LSP framework, no new dependencies. The protocol
//! surface used here is a header-framed JSON body ([`codec`]) and a dozen
//! message types ([`server`]); an async stack would add tens of crates and
//! a few megabytes to a binary whose stated design priorities are speed
//! and frugality. It also keeps the server single-threaded, which removes
//! stale-result races rather than managing them.
//!
//! # Layout
//!
//! ```text
//! codec       Content-Length framing and JSON-RPC read/write
//! document    open buffers; alint <-> LSP coordinate translation
//! symbols     the plays/tasks/handlers outline
//! completion  context detection and candidates (a text scan, not an AST walk)
//! server      dispatch, diagnostics, code actions, hover
//! ```
//!
//! # What it provides
//!
//! * **Diagnostics** on open and on every keystroke, from the workspace's
//!   own `.ansible-lint` and `.yamllint`.
//! * **Completion** of task keywords, fully qualified module names,
//!   module arguments and their choices, `notify:` handlers and rule ids.
//! * **Quick fixes** that add or extend a `# noqa` comment.
//! * **Hover** giving a rule's description, profile and tags.
//! * **Document symbols** outlining plays, blocks, tasks and handlers.

mod codec;
mod completion;
mod document;
mod server;
mod symbols;

pub use server::run;
