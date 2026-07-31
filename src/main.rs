use std::io::{BufWriter, IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;

use alint::cli::Args;
use alint::config::{discover_config, discover_yamllint, load_config, load_yamllint, Config};
use alint::discovery::discover;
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

    let rules = active_rules(config.profile, |id, tags| {
        config.is_enabled_extra(id, id, tags)
    });

    let paths = if args.paths.is_empty() {
        vec![PathBuf::from(".")]
    } else {
        args.paths.clone()
    };
    let candidates = discover(&paths, &config.exclude_paths);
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

    // ansible-lint compatible: 2 when violations failed the run.
    Ok(if summary.errors > 0 {
        ExitCode::from(2)
    } else {
        ExitCode::SUCCESS
    })
}

/// Load the config file (explicit or discovered) and fold CLI options in.
/// CLI scalar options win; list options are appended.
fn resolve_config(args: &Args) -> Result<Config, String> {
    let config_path = match &args.config {
        Some(path) => Some(path.clone()),
        None => discover_config(&PathBuf::from(".")),
    };
    let mut config = match config_path {
        Some(path) => load_config(&path).map_err(|e| e.to_string())?,
        None => Config::default(),
    };
    if let Some(path) = discover_yamllint(&PathBuf::from(".")) {
        config.yamllint = load_yamllint(&path).map_err(|e| e.to_string())?;
    }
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
