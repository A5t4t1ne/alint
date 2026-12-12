//! Command-line interface definition (clap derive).

use std::path::PathBuf;

use clap::{Parser, ValueEnum};

use crate::output::Format;

#[derive(Parser, Debug)]
#[command(
    name = "alint",
    version,
    about = "A fast, memory-frugal Ansible linter",
    long_about = "A fast, memory-frugal Ansible linter.\n\n\
                  Exit codes: 0 = no errors, 2 = violations found, 1 = usage/internal error."
)]
pub struct Args {
    /// Files or directories to lint (default: current directory)
    pub paths: Vec<PathBuf>,

    /// Configuration file (default: auto-detect .ansible-lint[.yml|.yaml]
    /// or .config/ansible-lint.yml)
    #[arg(short, long, value_name = "FILE")]
    pub config: Option<PathBuf>,

    /// Output format
    #[arg(short, long, value_enum, default_value_t = FormatArg::Pretty)]
    pub format: FormatArg,

    /// Rule profile: min, basic, moderate, safety, shared or production
    #[arg(short = 'P', long)]
    pub profile: Option<String>,

    /// Rules or tags to skip entirely (repeatable, comma-separated)
    #[arg(
        short = 'x',
        long = "skip-list",
        value_delimiter = ',',
        value_name = "RULE"
    )]
    pub skip_list: Vec<String>,

    /// Rules or tags to report as warnings instead of errors
    #[arg(
        short = 'w',
        long = "warn-list",
        value_delimiter = ',',
        value_name = "RULE"
    )]
    pub warn_list: Vec<String>,

    /// Opt-in rules to enable in addition to the profile
    #[arg(long = "enable-list", value_delimiter = ',', value_name = "RULE")]
    pub enable_list: Vec<String>,

    /// Report everything alint can, including checks ansible-lint has no
    /// equivalent of. Without this the default run stays comparable to
    /// ansible-lint's own output
    #[arg(long = "extra")]
    pub extra: bool,

    /// Match the findings of this ansible-lint release: 6.x (reproduced as
    /// 6.22) or 24.x and later (as the latest). Default: the version of the
    /// installed ansible-lint, else the latest. Also read from the
    /// ALINT_ANSIBLE_LINT_VERSION environment variable
    #[arg(long, value_name = "VERSION")]
    pub ansible_lint_version: Option<String>,

    /// Apply fixes for rules that can be repaired mechanically, rewriting
    /// files in place
    #[arg(long)]
    pub fix: bool,

    /// Show what --fix would change, as a unified diff, without writing
    #[arg(long)]
    pub diff: bool,

    /// List all rules and exit
    #[arg(short = 'L', long)]
    pub list_rules: bool,

    /// Run as a language server on stdin/stdout instead of linting
    #[arg(long)]
    pub lsp: bool,

    /// Accepted and ignored; editors pass it when launching a language
    /// server, and stdio is the only transport alint speaks anyway.
    #[arg(long, hide = true)]
    pub stdio: bool,

    /// Disable colored output (also honored: NO_COLOR env var)
    #[arg(long)]
    pub no_color: bool,

    /// Number of worker threads (default: one per CPU core)
    #[arg(short = 'j', long, value_name = "N")]
    pub threads: Option<usize>,

    /// Suppress the summary line
    #[arg(short, long)]
    pub quiet: bool,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, ValueEnum)]
pub enum FormatArg {
    Pretty,
    Pep8,
    Json,
    Sarif,
}

impl From<FormatArg> for Format {
    fn from(arg: FormatArg) -> Self {
        match arg {
            FormatArg::Pretty => Format::Pretty,
            FormatArg::Pep8 => Format::Pep8,
            FormatArg::Json => Format::Json,
            FormatArg::Sarif => Format::Sarif,
        }
    }
}
