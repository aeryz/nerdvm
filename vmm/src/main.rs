mod debug;
mod vmm;

use gdbstub_arch::x86::reg::id::X86SegmentRegId::FS;
use kvm_bindings::KVM_GUESTDBG_ENABLE;
use kvm_bindings::KVM_GUESTDBG_USE_SW_BP;
use kvm_ioctls::Kvm;
use linux_loader::bootparam::boot_params;
use linux_loader::configurator::BootConfigurator;
use linux_loader::configurator::BootParams;
use linux_loader::configurator::linux::LinuxBootConfigurator;
use linux_loader::loader::KernelLoader;
use linux_loader::loader::KernelLoaderResult;
use tracing_subscriber::fmt::format::FmtSpan;
use tracing_subscriber::{filter::EnvFilter, layer::SubscriberExt};
use vm_memory::Bytes;
use vm_memory::GuestAddress;
use vm_memory::GuestMemoryBackend;

use std::io::Cursor;

use kvm_bindings::KVM_MEM_LOG_DIRTY_PAGES;
use kvm_bindings::kvm_userspace_memory_region;

use crate::debug::DebugVm;
use crate::vmm::Vm;

type GuestMemoryMmap = vm_memory::GuestMemoryMmap<()>;

const RAM_GUEST_ADDR: u64 = 0;
const KERNEL_IMAGE_MEMSIZE: usize = 128 * 1024 * 1024;

use clap::Parser;

/// Simple program to greet a person
#[derive(Parser, Debug)]
#[command(version, about, long_about = None)]
struct Args {
    /// Kernel image to be booted
    #[arg(long)]
    kernel: String,

    /// How much physical memory the guest will have in MiB
    #[arg(long)]
    memory_mib: u16,

    /// Gdb server's port
    #[arg(long, default_value_t = 8080)]
    gdb_port: u16,
}

// Boot data occupies 0x1000; page tables occupy 0x2000..0x6000.

fn create_memory(kernel_path: &str) -> (KernelLoaderResult, GuestMemoryMmap) {
    let guest_memory =
        GuestMemoryMmap::from_ranges(&[(GuestAddress(RAM_GUEST_ADDR), KERNEL_IMAGE_MEMSIZE)])
            .unwrap();
    let kernel_image = std::fs::read(kernel_path).unwrap();
    let result = linux_loader::loader::BzImage::load(
        &guest_memory,
        None,
        &mut Cursor::new(&kernel_image),
        None,
    )
    .unwrap();

    let mut params = boot_params::default();
    let setup_header = result.setup_header.as_ref().unwrap().clone();
    params.hdr = setup_header;
    let cmdline_addr = 0x20000u64;
    guest_memory
        .write_slice(
            b"acpi=off nokaslr console=ttyS0,115200",
            GuestAddress(cmdline_addr),
        )
        .unwrap();
    params.hdr.cmd_line_ptr = cmdline_addr as u32;

    let boot_params = BootParams::new(&params, GuestAddress(0x1000));
    LinuxBootConfigurator::write_bootparams::<GuestMemoryMmap>(&boot_params, &guest_memory)
        .unwrap();

    (result, guest_memory)
}

fn write_page_table_entry(
    memory: &GuestMemoryMmap,
    table: u64,
    index: usize,
    value: u64,
) -> anyhow::Result<()> {
    memory.write_slice(
        &value.to_le_bytes(),
        GuestAddress(table + (index as u64) * 8),
    )?;
    Ok(())
}

fn create_boot_page_tables(memory: &GuestMemoryMmap) -> anyhow::Result<u64> {
    const PML4: u64 = 0x2000;
    const LOW_PDPT: u64 = 0x3000;
    const PD: u64 = 0x4000;
    const HIGH_PDPT: u64 = 0x5000;
    const PRESENT: u64 = 1 << 0;
    const WRITABLE: u64 = 1 << 1;
    const HUGE_PAGE: u64 = 1 << 7;
    const KERNEL_BASE: u64 = 0xffff_ffff_8000_0000;
    const PAGE_SIZE: u64 = 0x20_0000;

    for table in [PML4, LOW_PDPT, PD, HIGH_PDPT] {
        memory.write_slice(&[0; 4096], GuestAddress(table))?;
    }

    // Both virtual ranges share the same physical pages through one directory.
    let table_flags = PRESENT | WRITABLE;
    write_page_table_entry(memory, PML4, 0, LOW_PDPT | table_flags)?;
    write_page_table_entry(memory, LOW_PDPT, 0, PD | table_flags)?;
    write_page_table_entry(
        memory,
        PML4,
        ((KERNEL_BASE >> 39) & 0x1ff) as usize,
        HIGH_PDPT | table_flags,
    )?;
    write_page_table_entry(
        memory,
        HIGH_PDPT,
        ((KERNEL_BASE >> 30) & 0x1ff) as usize,
        PD | table_flags,
    )?;

    // Preserve the initial 256 MiB identity window, also aliased at KERNEL_BASE.
    for index in 0..128 {
        let physical_base = (index as u64) * PAGE_SIZE;
        write_page_table_entry(memory, PD, index, physical_base | table_flags | HUGE_PAGE)?;
    }

    Ok(PML4)
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("vmm=info")),
        )
        .with_span_events(FmtSpan::ENTER)
        .with_writer(std::io::stderr)
        .init();

    let args = Args::parse();

    let (kernel_loader_result, guest_memory) = create_memory(&args.kernel);

    let kvm = Kvm::new().unwrap();
    let vm = kvm.create_vm().unwrap();

    let host_memory = guest_memory
        .get_host_address(GuestAddress(RAM_GUEST_ADDR))
        .unwrap();

    let mem_region = kvm_userspace_memory_region {
        slot: 0,
        flags: KVM_MEM_LOG_DIRTY_PAGES,
        guest_phys_addr: RAM_GUEST_ADDR,
        memory_size: KERNEL_IMAGE_MEMSIZE as u64,
        userspace_addr: host_memory as u64,
    };
    unsafe {
        vm.set_user_memory_region(mem_region).unwrap();
    }

    // 4. Create one vCPU.
    let vcpu_fd = vm.create_vcpu(0).unwrap();
    let cpuid = kvm
        .get_supported_cpuid(kvm_bindings::KVM_MAX_CPUID_ENTRIES)
        .unwrap();
    vcpu_fd.set_cpuid2(&cpuid).unwrap();

    let page_table_root = create_boot_page_tables(&guest_memory).unwrap();

    // 5. Initialize general purpose and special registers.
    // x86_64 specific registry setup.
    let mut sregs = vcpu_fd.get_sregs().unwrap();

    sregs.cr3 = page_table_root;
    sregs.cr4 = 1 << 5; // PAE
    sregs.cr0 = (1 << 0) | (1 << 4) | (1 << 5) | (1 << 31);
    sregs.efer = (1 << 8) | (1 << 10); // LME | LMA

    let code = kvm_bindings::kvm_segment {
        base: 0,
        limit: 0xffff_ffff,
        selector: 0x8,
        type_: 11,
        present: 1,
        dpl: 0,
        db: 0,
        s: 1,
        l: 1, // Decode instructions as 64-bit
        g: 1,
        ..Default::default()
    };

    let data = kvm_bindings::kvm_segment {
        selector: 0x10,
        type_: 3,
        l: 0,
        db: 1,
        ..code
    };

    sregs.cs = code;
    sregs.ds = data;
    sregs.es = data;
    sregs.fs = data;
    sregs.gs = data;
    sregs.ss = data;

    vcpu_fd.set_sregs(&sregs).unwrap();

    let mut regs = vcpu_fd.get_regs().unwrap();
    regs.rip = kernel_loader_result.kernel_load.0 + 0x200;
    regs.rsp = 0;
    regs.rsi = 0x1000;
    regs.rflags = 2;
    vcpu_fd.set_regs(&regs).unwrap();

    vcpu_fd
        .set_guest_debug(&kvm_bindings::kvm_guest_debug {
            control: KVM_GUESTDBG_ENABLE | KVM_GUESTDBG_USE_SW_BP,
            ..Default::default()
        })
        .unwrap();

    let mut vm = Vm {
        vcpu_fd,
        guest_memory,
    };

    DebugVm::attach_blocking(&mut vm, args.gdb_port);
}
