use std::io::Write;

use gdbstub::stub::BaseStopReason;
use kvm_bindings::{KVM_MEM_LOG_DIRTY_PAGES, kvm_debug_exit_arch, kvm_userspace_memory_region};
use kvm_ioctls::{Kvm, VcpuExit, VcpuFd, VmFd};
use linux_loader::{
    bootparam::boot_params,
    configurator::{BootConfigurator, BootParams, linux::LinuxBootConfigurator},
    loader::KernelLoader,
};
use vm_memory::{Address, Bytes, GuestAddress, GuestMemoryBackend};

type GuestMemoryMmap = vm_memory::GuestMemoryMmap<()>;

// pub const CONFIG_ADDRESS: u16 = 0xcf8;
pub const CONFIG_DATA: u16 = 0xcfc;

const GUEST_PHYSICAL_RAM_START: GuestAddress = GuestAddress(0);

const BOOT_PARAMS_ADDR: GuestAddress = GuestAddress(0x1000);
const BOOT_CMDLINE_PTR_ADDR: GuestAddress = GuestAddress(0x20000);
// TODO: We wanna make this configurable and move the default config to the clap definition
const BOOT_CMDLINE_DEFAULT: &[u8] = b"acpi=off nokaslr console=ttyS0,115200";

/// A single-threaded VM
pub struct Vm {
    pub vcpu_fd: VcpuFd,
    pub guest_memory: GuestMemoryMmap,
}

impl Vm {
    pub fn boot(kernel_path: &str, memory_mib: usize) -> anyhow::Result<Self> {
        let vm = VmBuilder::new(kernel_path, memory_mib)?
            .create_vcpu()?
            .create_boot_page_tables()?
            .load_kernel_addr()?;

        Ok(vm)
    }

    pub fn run(
        &mut self,
        mut debug_cb: impl FnMut(&mut Vm, kvm_debug_exit_arch) -> Option<BaseStopReason<(), u64>>,
    ) -> BaseStopReason<(), u64> {
        loop {
            let exit_reason = self.vcpu_fd.run().expect("run failed");
            match exit_reason {
                VcpuExit::IoIn(addr, mut out) => {
                    if addr == CONFIG_DATA {
                        out.write(&[0xff]).unwrap();
                    }
                    println!(
                        "regs at config data in: 0x{:x}",
                        self.vcpu_fd.get_regs().unwrap().rip
                    );
                    println!("io in addr: 0x{addr:x}");
                }
                VcpuExit::IoOut(addr, data) => {
                    println!("io out addr: 0x{addr:x}, data: {data:?}");
                }
                VcpuExit::Debug(exit) => {
                    if let Some(reason) = debug_cb(self, exit) {
                        return reason;
                    }
                }
                VcpuExit::MmioRead(addr, mut _out) => {
                    let regs = self.vcpu_fd.get_regs().unwrap();
                    println!("mmio read happened at {addr}, {:x}", regs.rip);
                }
                VcpuExit::MmioWrite(_addr, _data) => {
                    println!("mmio write happened boss");
                }
                VcpuExit::Hlt => {
                    panic!("halt??");
                }
                VcpuExit::InternalError => {
                    unsafe {
                        eprintln!(
                            "internal: {:?}",
                            self.vcpu_fd.get_kvm_run().__bindgen_anon_1.internal
                        );
                    }
                    eprintln!("regs: {:#x?}", self.vcpu_fd.get_regs().unwrap());
                    eprintln!("sregs: {:#x?}", self.vcpu_fd.get_sregs().unwrap());
                    panic!("");
                }
                r => panic!("Unexpected exit reason: {:?}", r),
            }
        }
    }
}

struct VmBuilder {
    kvm: Kvm,
    vm: VmFd,
    kernel_load_addr: GuestAddress,
    guest_memory: GuestMemoryMmap,
    vcpu_fd: Option<VcpuFd>,
}

impl VmBuilder {
    fn new(kernel_path: &str, memory_mib: usize) -> anyhow::Result<Self> {
        let mut kernel_image = std::fs::OpenOptions::new().read(true).open(kernel_path)?;

        let guest_memory =
            GuestMemoryMmap::from_ranges(&[(GUEST_PHYSICAL_RAM_START, memory_mib * 1024 * 1024)])?;

        let loader_res =
            linux_loader::loader::BzImage::load(&guest_memory, None, &mut kernel_image, None)?;

        let mut raw_boot_params = boot_params::default();
        let setup_header = loader_res
            .setup_header
            .as_ref()
            .expect("setup header should be there")
            .clone();

        raw_boot_params.hdr = setup_header;
        guest_memory.write_slice(BOOT_CMDLINE_DEFAULT, BOOT_CMDLINE_PTR_ADDR)?;
        raw_boot_params.hdr.cmd_line_ptr = BOOT_CMDLINE_PTR_ADDR.raw_value() as u32;

        let boot_params = BootParams::new(&raw_boot_params, BOOT_PARAMS_ADDR);
        LinuxBootConfigurator::write_bootparams(&boot_params, &guest_memory)?;

        let kvm = Kvm::new()?;
        let vm = kvm.create_vm()?;

        let host_memory = guest_memory.get_host_address(GUEST_PHYSICAL_RAM_START)?;

        let mem_region = kvm_userspace_memory_region {
            slot: 0,
            flags: KVM_MEM_LOG_DIRTY_PAGES,
            guest_phys_addr: GUEST_PHYSICAL_RAM_START.raw_value() as u64,
            memory_size: memory_mib as u64 * 1024 * 1024,
            userspace_addr: host_memory as u64,
        };

        unsafe {
            vm.set_user_memory_region(mem_region)?;
        }

        Ok(VmBuilder {
            kvm,
            vm,
            kernel_load_addr: loader_res.kernel_load,
            guest_memory,
            vcpu_fd: None,
        })
    }

    // TODO: currently only a single core is supported
    fn create_vcpu(mut self) -> anyhow::Result<Self> {
        let vcpu_fd = self.vm.create_vcpu(0)?;
        let cpuid = self
            .kvm
            .get_supported_cpuid(kvm_bindings::KVM_MAX_CPUID_ENTRIES)?;
        vcpu_fd.set_cpuid2(&cpuid)?;

        self.vcpu_fd = Some(vcpu_fd);
        Ok(self)
    }

    fn create_boot_page_tables(self) -> anyhow::Result<Self> {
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
            self.guest_memory
                .write_slice(&[0; 4096], GuestAddress(table))?;
        }

        // Both virtual ranges share the same physical pages through one directory.
        let table_flags = PRESENT | WRITABLE;
        self.write_page_table_entry(PML4, 0, LOW_PDPT | table_flags)?;
        self.write_page_table_entry(LOW_PDPT, 0, PD | table_flags)?;
        self.write_page_table_entry(
            PML4,
            ((KERNEL_BASE >> 39) & 0x1ff) as usize,
            HIGH_PDPT | table_flags,
        )?;
        self.write_page_table_entry(
            HIGH_PDPT,
            ((KERNEL_BASE >> 30) & 0x1ff) as usize,
            PD | table_flags,
        )?;

        // Preserve the initial 256 MiB identity window, also aliased at KERNEL_BASE.
        for index in 0..128 {
            let physical_base = (index as u64) * PAGE_SIZE;
            self.write_page_table_entry(PD, index, physical_base | table_flags | HUGE_PAGE)?;
        }

        let mut sregs = self
            .vcpu_fd
            .as_ref()
            .expect("vcpu exists")
            .get_sregs()
            .unwrap();

        sregs.cr3 = PML4;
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

        self.vcpu_fd
            .as_ref()
            .expect("vcpu exists")
            .set_sregs(&sregs)
            .unwrap();

        Ok(self)
    }

    fn load_kernel_addr(self) -> anyhow::Result<Vm> {
        let vcpu_fd = self.vcpu_fd.as_ref().expect("vcpu exists");
        let mut regs = vcpu_fd.get_regs()?;
        regs.rip = self.kernel_load_addr.0 + 0x200;
        regs.rsp = 0;
        regs.rsi = 0x1000;
        regs.rflags = 2;
        vcpu_fd.set_regs(&regs)?;
        Ok(Vm {
            vcpu_fd: self.vcpu_fd.expect("vcpu exists"),
            guest_memory: self.guest_memory,
        })
    }

    fn write_page_table_entry(&self, table: u64, index: usize, value: u64) -> anyhow::Result<()> {
        self.guest_memory.write_slice(
            &value.to_le_bytes(),
            GuestAddress(table + (index as u64) * 8),
        )?;
        Ok(())
    }
}
