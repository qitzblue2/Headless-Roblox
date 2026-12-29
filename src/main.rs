use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use rcc::{app::App, config::Config, diagnostics, ui};

const USAGE: &str = "\
RCC - Roblox Console Client

Usage: rcc [options]
  --config <file>    Configuration file (default: ./config.yaml, if present)
  --data-dir <dir>   Where the credential vault is kept
  --service          Run without a terminal; connects accounts with auto_connect
  --version, --help

Environment:
  RCC_PASSPHRASE_FILE   File holding the vault passphrase, for unattended use
";

#[derive(Default)]
struct Args {
    config: Option<PathBuf>,
    data_dir: Option<PathBuf>,
    service: bool,
}

fn main() -> ExitCode {
    match start() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("rcc: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn start() -> Result<()> {
    let mut args = Args::default();
    let mut words = std::env::args_os().skip(1);
    while let Some(word) = words.next() {
        let mut value = || words.next().map(PathBuf::from).context("a value is missing; see --help");
        match word.to_str() {
            Some("--config") => args.config = Some(value()?),
            Some("--data-dir") => args.data_dir = Some(value()?),
            Some("--service") => args.service = true,
            Some("--version") => {
                println!("rcc {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            Some("--help" | "-h") => {
                print!("{USAGE}");
                return Ok(());
            }
            _ => bail!("unknown option {}; see --help", word.display()),
        }
    }
    let default = PathBuf::from("config.yaml");
    let config = match args.config {
        Some(path) => Config::load(&path)?,
        None if default.exists() => Config::load(&default)?,
        None => Config::default(),
    };
    let data_dir = args.data_dir.or_else(default_data_dir).context("no home directory; use --data-dir")?;

    let output = ui::Output::default();
    let ui = if args.service { None } else { Some(ui::Ui::start(&output)?) };
    diagnostics::start_logging(config.general.log_level, config.general.log_file.as_deref(), output.clone())?;

    // One thread is enough for a few small requests per second.
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let result = runtime.block_on(App::new(config, data_dir, output, ui)?.run());
    // The terminal thread may still be blocked on a read; do not wait for it.
    runtime.shutdown_background();
    result
}

fn default_data_dir() -> Option<PathBuf> {
    let var = |name| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    if cfg!(windows) {
        return var("APPDATA").map(|d| d.join("rcc"));
    }
    var("XDG_DATA_HOME").or_else(|| var("HOME").map(|h| h.join(".local/share"))).map(|d| d.join("rcc"))
}
