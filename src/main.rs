use std::path::PathBuf;

use chnroutes::{Source, Target};
use clap::Parser;
use log::LevelFilter;

#[inline]
fn log_init() {
    #[cfg(not(debug_assertions))]
    log_init_with_default_level(LevelFilter::Info);
    #[cfg(debug_assertions)]
    log_init_with_default_level(LevelFilter::Debug);
}

#[inline]
fn log_init_with_default_level(level: LevelFilter) {
    let mut filter = env_filter::Builder::new();
    filter.filter_level(level);
    filter.filter_module("reqwest", LevelFilter::Info);
    if let Ok(rust_log) = std::env::var("RUST_LOG") {
        filter.parse(&rust_log);
    }

    _ = spdlog::init_log_crate_proxy();
    spdlog::log_crate_proxy().set_filter(Some(filter.build()));
    spdlog::default_logger().set_level_filter(spdlog::LevelFilter::All);
    log::set_max_level(LevelFilter::Trace);
}

#[derive(Parser, Clone, Debug)]
#[command(author, version, about, long_about = None)]
struct Cli {
    #[command(subcommand)]
    subcommand: Subcommand,
    /// Source to generate ip rules
    #[arg(short, long, value_enum, default_value_t = Source::Apnic, global = true)]
    source: Source,
}

#[derive(Debug, clap::Subcommand, Clone)]
enum Subcommand {
    /// Export up and down scripts for windows, mac, linux, android, openvpn
    Export(ExportArgs),
    /// Write IP rules to system route table
    Up,
    /// Remove IP rules from system route table
    Down,
}

#[derive(Debug, clap::Args, Clone)]
struct ExportArgs {
    /// The platform of script you want to export
    #[arg(short, long, value_enum)]
    platform: Target,
    /// Directory to write the script files into
    #[arg(short, long, default_value = ".")]
    output: PathBuf,
}

#[tokio::main]
async fn main() {
    log_init();
    let cli = Cli::parse();
    if let Err(err) = run(cli).await {
        eprintln!("{err}");
        std::process::exit(1);
    }
}

async fn run(cli: Cli) -> chnroutes::Result<()> {
    match cli.subcommand {
        Subcommand::Export(args) => args.platform.export_file(&cli.source, &args.output).await?,
        Subcommand::Up => chnroutes::up(&cli.source).await?,
        Subcommand::Down => chnroutes::down(&cli.source).await?,
    }
    Ok(())
}
