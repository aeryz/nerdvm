mod debug;
mod vmm;

use crate::debug::DebugVm;
use crate::vmm::Vm;

use tracing_subscriber::filter::EnvFilter;
use tracing_subscriber::fmt::format::FmtSpan;

use clap::Parser;

/// Simple program to greet a person
#[derive(Parser, Debug)]
#[command(version, about, long_about = None)]
struct Args {
    /// Kernel image to be booted
    #[arg(long)]
    kernel: String,

    /// How much physical memory the guest will have in MiB
    #[arg(long, default_value_t = 512)]
    memory_mib: usize,

    /// Gdb server's port
    #[arg(long, default_value_t = 8080)]
    gdb_port: u16,
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("vmm=info")),
        )
        .with_span_events(FmtSpan::ENTER)
        .with_writer(std::io::stderr)
        .init();

    let args = Args::parse();

    let mut vm = Vm::boot(&args.kernel, args.memory_mib)?;

    DebugVm::attach_blocking(&mut vm, args.gdb_port);

    Ok(())
}
