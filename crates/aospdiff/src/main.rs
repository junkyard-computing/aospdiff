//! `aospdiff` — the single binary. A thin clap root that registers each domain crate's
//! subcommand (`dt` first; `defconfig`/`driver-bind`/`boot-log` later) and maps results onto
//! the shared exit-code contract owned by `differ-core`.

use clap::{Parser, Subcommand};
use differ_core::cli::ExitCode;
use dt::cmd::DtCommand;

#[derive(Parser)]
#[command(
    name = "aospdiff",
    version,
    about = "host-side AOSP-vs-mainline differ family (dt first)"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Device-tree differ: node / irq / gpio / resolve / phandle.
    #[command(subcommand)]
    Dt(DtCommand),
}

fn main() {
    let cli = Cli::parse();
    let result = match cli.command {
        Command::Dt(cmd) => dt::cmd::run(cmd),
    };
    match result {
        Ok(code) => std::process::exit(code.code()),
        Err(e) => {
            // Engine errors (selector not found, unparseable/absent input) are exit code 3.
            eprintln!("error: {e:#}");
            std::process::exit(ExitCode::Unresolvable.code());
        }
    }
}
