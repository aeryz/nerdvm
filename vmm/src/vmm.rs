use std::io::Write;

use gdbstub::stub::BaseStopReason;
use kvm_bindings::kvm_debug_exit_arch;
use kvm_ioctls::{VcpuExit, VcpuFd};
use vm_memory::GuestMemoryMmap;

pub const CONFIG_ADDRESS: u16 = 0xcf8;
pub const CONFIG_DATA: u16 = 0xcfc;

pub struct Vm {
    pub vcpu_fd: VcpuFd,
    pub guest_memory: GuestMemoryMmap<()>,
}

impl Vm {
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
