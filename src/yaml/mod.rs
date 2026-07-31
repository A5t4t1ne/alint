//! Span-preserving YAML parsing (see [`loader`] and [`node`]).

pub mod loader;
pub mod node;

pub use loader::{parse_str, LoadError, LoadResult, LoadWarning, OctalKind};
pub use node::{Node, Pos, Span, Value};
