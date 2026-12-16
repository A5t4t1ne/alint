//! Span-preserving YAML parsing (see [`loader`] and [`node`]).

pub mod loader;
pub mod node;
pub mod tokens;

pub use loader::{duplicate_anchor, parse_str, LoadError, LoadResult, LoadWarning};
pub use node::{Node, Pos, Span, Value};
