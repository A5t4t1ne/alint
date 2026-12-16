//! alint — a fast, memory-frugal Ansible linter.
//!
//! # Architecture
//!
//! ```text
//! discovery  ->  runner (rayon, one file per worker at a time)
//!                  |- yaml::loader   span-preserving YAML -> Node tree
//!                  |- ansible::*     classify file, extract plays/tasks
//!                  |- rules::*       static registry of stateless rules
//!                  '- config         skip/warn/enable filtering
//!                output               pretty | pep8 | json | sarif
//!
//! lsp        ->  runner::lint_source (same pipeline, buffer instead of file)
//! ```
//!
//! The language server is a second front end over the same pipeline, not a
//! second implementation: it calls [`runner::lint_source`] with the same
//! config and rule selection the binary uses, so an editor and a command
//! line never disagree about a file.
//!
//! Design constraints, in priority order:
//!
//! 1. **Reliability** — malformed, hostile or giant input must produce a
//!    diagnostic, never a panic or an OOM (see the loader's node budget
//!    and the runner's file-size cap).
//! 2. **Speed** — one parse per file feeds every rule; rules are static
//!    and allocation-light; files are linted in parallel.
//! 3. **Memory** — nothing about a file outlives its lint: peak usage is
//!    O(threads x largest file), independent of repository size.

pub mod ansible;
pub mod cli;
pub mod config;
pub mod discovery;
pub mod env;
pub mod fix;
pub mod lsp;
pub mod noqa;
pub mod output;
pub mod rules;
pub mod runner;
pub mod upstream;
pub mod violation;
pub mod yaml;
