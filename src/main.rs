use std::io::{BufWriter, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;

use alint::cli::Args;
use alint::config::{discover_config_for, discover_yamllint, load_config, load_yamllint, Config};
use alint::discovery::{discover_in, Candidate};
use alint::fix::{fix_source, unified_diff};
use alint::output::{write_report, Colors, Format};
use alint::rules::{active_rules, REGISTRY};
use alint::runner::lint_files;

fn main() -> ExitCode {
    let args = Args::parse();
    match run(args) {
        Ok(exit) => exit,
        Err(message) => {
            eprintln!("alint: error: {message}");
            ExitCode::from(1)
        }
    }
}

fn run(args: Args) -> Result<ExitCode, String> {
    if args.list_rules {
        list_rules();
        return Ok(ExitCode::SUCCESS);
    }
    if args.ansible_lint_version.as_deref() == Some("list") {
        let selected = alint::upstream::select(
            None,
            alint::ansible::collections::installed_ansible_lint_version,
        );
        print!("{}", alint::upstream::describe(&selected));
        return Ok(ExitCode::SUCCESS);
    }

    // Serve LSP before anything else touches stdout: from here on that
    // stream carries protocol frames, and a stray byte would desynchronize
    // the client.
    if args.lsp {
        let code = alint::lsp::run().map_err(|e| format!("language server failed: {e}"))?;
        return Ok(ExitCode::from(code as u8));
    }

    let config = resolve_config(&args)?;

    if let Some(threads) = args.threads {
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build_global()
            .map_err(|e| format!("cannot configure thread pool: {e}"))?;
    }

    // `--extra` turns on the opt-in rules that check against Ansible's
    // own rules (see `Rule::in_extras`); policy rules such as
    // `only-builtins` still need `enable_list`.
    let rules = active_rules(config.profile, config.extra_checks, |id, tags| {
        config.is_enabled_extra(id, id, tags)
    });

    let paths = if args.paths.is_empty() {
        vec![PathBuf::from(".")]
    } else {
        args.paths.clone()
    };
    let exclude_root = match &config.config_dir {
        Some(dir) => dir.clone(),
        None => {
            std::env::current_dir().map_err(|e| format!("cannot read working directory: {e}"))?
        }
    };
    let candidates = discover_in(
        &exclude_root,
        &paths,
        &config.exclude_paths,
        config.extra_checks,
    );

    // Fixing happens before reporting, so the report describes what is
    // left rather than what was already repaired.
    let repaired = if args.fix || args.diff {
        Some(repair(&candidates, &config, &rules, args.diff)?)
    } else {
        None
    };

    let summary = lint_files(candidates, &config, &rules);

    let format: Format = args.format.into();
    let stdout = std::io::stdout();
    let color_enabled = !args.no_color
        && std::env::var_os("NO_COLOR").is_none()
        && stdout.is_terminal()
        && format == Format::Pretty;
    let mut writer = BufWriter::new(stdout.lock());
    let write_result = write_report(
        &mut writer,
        format,
        &summary,
        Colors::new(color_enabled),
        args.quiet,
    )
    .and_then(|()| writer.flush());
    match write_result {
        Ok(()) => {}
        // Downstream closed the pipe (e.g. `alint | head`); not an error.
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => {}
        Err(e) => return Err(format!("cannot write output: {e}")),
    }

    if let Some(repaired) = &repaired {
        if !args.quiet && format == Format::Pretty {
            let verb = if args.diff { "Would fix" } else { "Fixed" };
            eprintln!(
                "{verb} {} issue(s) in {} file(s)",
                repaired.fixes, repaired.files
            );
        }
    }

    // ansible-lint compatible: 2 when violations failed the run. `--diff`
    // additionally fails when it found something to change, so it works
    // as a CI check that nothing needs fixing.
    let pending_diff = args.diff && repaired.is_some_and(|r| r.fixes > 0);
    Ok(if summary.errors > 0 || pending_diff {
        ExitCode::from(2)
    } else {
        ExitCode::SUCCESS
    })
}

struct Repaired {
    fixes: usize,
    files: usize,
}

/// Apply every available fix across the candidate files, either writing
/// them back or printing a diff.
///
/// Diffs go to stdout (they are the requested output); the summary line
/// goes to stderr so `alint --diff | git apply` works.
fn repair(
    candidates: &[Candidate],
    config: &Config,
    rules: &[&'static dyn alint::rules::Rule],
    diff_only: bool,
) -> Result<Repaired, String> {
    let mut repaired = Repaired { fixes: 0, files: 0 };
    for candidate in candidates {
        let Ok(content) = std::fs::read_to_string(&candidate.path) else {
            // Unreadable or non-UTF-8; the lint pass reports it properly.
            continue;
        };
        let Some(fixed) = fix_source(&candidate.rel_path, &content, config, rules) else {
            continue;
        };
        repaired.fixes += fixed.applied;
        repaired.files += 1;
        if diff_only {
            print!(
                "{}",
                unified_diff(&candidate.rel_path, &content, &fixed.content)
            );
        } else {
            std::fs::write(&candidate.path, &fixed.content)
                .map_err(|e| format!("cannot write {}: {e}", candidate.rel_path))?;
        }
    }
    Ok(repaired)
}

/// Load the config file (explicit or discovered) and fold CLI options in.
/// CLI scalar options win; list options are appended.
fn resolve_config(args: &Args) -> Result<Config, String> {
    // First, since it decides which config file names are looked for.
    let (upstream, _) = alint::upstream::select(
        args.ansible_lint_version.as_deref(),
        alint::ansible::collections::installed_ansible_lint_version,
    )?;
    let config_path = match &args.config {
        Some(path) => Some(path.clone()),
        None => discover_config_for(&PathBuf::from("."), upstream),
    };
    let mut config = match &config_path {
        Some(path) => load_config(path).map_err(|e| e.to_string())?,
        None => Config::default(),
    };
    config.upstream = upstream;
    if let Some(path) = discover_yamllint(&PathBuf::from(".")) {
        config.yamllint = load_yamllint(&path).map_err(|e| e.to_string())?;
    }
    // The flag can only turn extras on, never off: a config file asking
    // for them and a command line not mentioning them is not a request
    // to switch them back off.
    config.extra_checks |= args.extra;
    // Third-party module specs are read from the collections installed
    // for this project, lazily: nothing is looked at until a task names
    // one.
    // The project is where its config really is (a symlinked config
    // counts where it points; `.config/` is inside the project), as
    // upstream's project root is: collections and modules beside it are
    // looked up from there.
    let project_dir = config_path
        .as_ref()
        .and_then(|path| path.canonicalize().ok())
        .and_then(|path| {
            let dir = path.parent()?;
            Some(if dir.file_name().is_some_and(|n| n == ".config") {
                dir.parent()?.to_path_buf()
            } else {
                dir.to_path_buf()
            })
        })
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));
    config.collections = Some(std::sync::Arc::new(
        alint::ansible::collections::Collections::for_project(project_dir),
    ));
    let profile = args.profile.as_deref().map(str::parse).transpose()?;
    Ok(config.merge_cli(profile, &args.skip_list, &args.warn_list, &args.enable_list))
}

fn list_rules() {
    println!("{:<28} {:<12} DESCRIPTION", "RULE", "PROFILE");
    for rule in REGISTRY {
        let profile = rule
            .profile()
            .map(|p| p.to_string())
            .unwrap_or_else(|| "opt-in".to_string());
        println!("{:<28} {:<12} {}", rule.id(), profile, rule.description());
    }
}
