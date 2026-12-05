use std::{
    collections::HashMap,
    marker::PhantomData,
    net::{TcpListener, TcpStream},
};

use gdbstub::{
    stub::{BaseStopReason, GdbStub, SingleThreadStopReason, run_blocking},
    target::{
        Target, TargetError,
        ext::{
            base::{
                BaseOps,
                singlethread::{SingleThreadBase, SingleThreadResume, SingleThreadSingleStep},
            },
            breakpoints::{Breakpoints, HwBreakpoint, SwBreakpoint},
        },
    },
};
use kvm_bindings::{
    KVM_GUESTDBG_ENABLE, KVM_GUESTDBG_SINGLESTEP, KVM_GUESTDBG_USE_HW_BP, KVM_GUESTDBG_USE_SW_BP,
    kvm_debug_exit_arch, kvm_guest_debug,
};
use vm_memory::{Bytes, GuestAddress};

use crate::vmm::Vm;

// TODO: this should walk the page tables instead
fn debug_guest_address(address: u64) -> GuestAddress {
    const KERNEL_BASE: u64 = 0xffff_ffff_8000_0000;
    const MAPPED_SIZE: u64 = 0x1000_0000;

    GuestAddress(
        if (KERNEL_BASE..KERNEL_BASE + MAPPED_SIZE).contains(&address) {
            address - KERNEL_BASE
        } else {
            address
        },
    )
}

pub struct DebugVm<'a> {
    pub vm: &'a mut Vm,
    pub breakpoints: HashMap<u64, u8>,
    pub stepping: bool,
    pub current_debug_state: kvm_guest_debug,
}

impl<'a> DebugVm<'a> {
    pub fn attach_blocking(vm: &mut Vm, port: u16) {
        let mut debug_vm = DebugVm {
            vm,
            breakpoints: HashMap::new(),
            stepping: false,
            current_debug_state: kvm_guest_debug {
                control: KVM_GUESTDBG_ENABLE | KVM_GUESTDBG_USE_SW_BP | KVM_GUESTDBG_USE_HW_BP,
                ..Default::default()
            },
        };

        debug_vm.update_debug_state(|_| {});

        let stub = GdbStub::<DebugVm, _>::new(wait_for_gdb_connection(port).unwrap());

        stub.run_blocking::<MyGdbBlockingEventLoop>(&mut debug_vm)
            .unwrap();
    }

    pub fn run(&mut self) -> BaseStopReason<(), u64> {
        let cb = |_: &mut Vm, exit: kvm_debug_exit_arch| {
            if exit.exception == 1 {
                if exit.dr6 & 0xf != 0 {
                    return Some(BaseStopReason::HwBreak(()));
                }
                if self.stepping {
                    return Some(BaseStopReason::DoneStep);
                }
            }

            if exit.exception == 3 {
                return Some(BaseStopReason::SwBreak(()));
            }

            None
        };

        self.vm.run(cb)
    }

    pub fn add_breakpoint(&mut self, addr: u64, byte: u8) {
        self.breakpoints.insert(addr, byte);
    }

    pub fn update_debug_state(&mut self, mut cb: impl FnMut(&mut DebugVm)) {
        cb(self);
        self.vm
            .vcpu_fd
            .set_guest_debug(&self.current_debug_state)
            .unwrap();
    }
}

impl<'a> Target for DebugVm<'a> {
    type Arch = gdbstub_arch::x86::X86_64_SSE;

    type Error = ();

    fn base_ops(&mut self) -> BaseOps<'_, Self::Arch, Self::Error> {
        BaseOps::SingleThread(self)
    }

    fn support_breakpoints(
        &mut self,
    ) -> Option<gdbstub::target::ext::breakpoints::BreakpointsOps<'_, Self>> {
        Some(self)
    }
}

impl<'a> Breakpoints for DebugVm<'a> {
    fn support_sw_breakpoint(
        &mut self,
    ) -> Option<gdbstub::target::ext::breakpoints::SwBreakpointOps<'_, Self>> {
        Some(self)
    }

    fn support_hw_breakpoint(
        &mut self,
    ) -> Option<gdbstub::target::ext::breakpoints::HwBreakpointOps<'_, Self>> {
        Some(self)
    }

    fn support_hw_watchpoint(
        &mut self,
    ) -> Option<gdbstub::target::ext::breakpoints::HwWatchpointOps<'_, Self>> {
        None
    }
}

impl<'a> HwBreakpoint for DebugVm<'a> {
    fn add_hw_breakpoint(
        &mut self,
        addr: <Self::Arch as gdbstub::arch::Arch>::Usize,
        _kind: <Self::Arch as gdbstub::arch::Arch>::BreakpointKind,
    ) -> gdbstub::target::TargetResult<bool, Self> {
        self.update_debug_state(|debug_vm| {
            debug_vm.current_debug_state.arch.debugreg[0] = addr;
            debug_vm.current_debug_state.arch.debugreg[7] = 1;
        });

        Ok(true)
    }

    fn remove_hw_breakpoint(
        &mut self,
        // we don't use addr because we only support a single hw bp right now
        _addr: <Self::Arch as gdbstub::arch::Arch>::Usize,
        _kind: <Self::Arch as gdbstub::arch::Arch>::BreakpointKind,
    ) -> gdbstub::target::TargetResult<bool, Self> {
        self.update_debug_state(|debug_vm| {
            debug_vm.current_debug_state.arch.debugreg[7] = 0;
        });

        Ok(true)
    }
}

impl<'a> SwBreakpoint for DebugVm<'a> {
    #[tracing::instrument(level = "debug", target = "gdb", skip(self, _kind))]
    fn add_sw_breakpoint(
        &mut self,
        addr: <Self::Arch as gdbstub::arch::Arch>::Usize,
        _kind: <Self::Arch as gdbstub::arch::Arch>::BreakpointKind,
    ) -> gdbstub::target::TargetResult<bool, Self> {
        let physical = debug_guest_address(addr);
        let mut byte = [0u8];
        self.vm
            .guest_memory
            .read_slice(&mut byte, physical)
            .map_err(|_| TargetError::NonFatal)?;

        self.vm
            .guest_memory
            .write_slice(&[0xcc], physical)
            .map_err(|_| TargetError::NonFatal)?;

        self.add_breakpoint(addr, byte[0]);

        Ok(true)
    }

    #[tracing::instrument(level = "debug", target = "gdb", skip(self, _kind))]
    fn remove_sw_breakpoint(
        &mut self,
        addr: <Self::Arch as gdbstub::arch::Arch>::Usize,
        _kind: <Self::Arch as gdbstub::arch::Arch>::BreakpointKind,
    ) -> gdbstub::target::TargetResult<bool, Self> {
        let byte = *self.breakpoints.get(&addr).ok_or(TargetError::NonFatal)?;
        self.vm
            .guest_memory
            .write_slice(&[byte], debug_guest_address(addr))
            .map_err(|_| TargetError::NonFatal)?;
        self.breakpoints.remove(&addr);
        Ok(true)
    }
}

impl<'a> SingleThreadBase for DebugVm<'a> {
    fn read_registers(
        &mut self,
        regs: &mut <Self::Arch as gdbstub::arch::Arch>::Registers,
    ) -> gdbstub::target::TargetResult<(), Self> {
        let registers = self.vm.vcpu_fd.get_regs().unwrap();
        // RAX, RBX, RCX, RDX, RSI, RDI, RBP, RSP, r8-r15
        regs.regs = [
            registers.rax,
            registers.rbx,
            registers.rcx,
            registers.rdx,
            registers.rsi,
            registers.rdi,
            registers.rbp,
            registers.rsp,
            registers.r8,
            registers.r9,
            registers.r10,
            registers.r11,
            registers.r12,
            registers.r13,
            registers.r14,
            registers.r15,
        ];
        regs.rip = registers.rip;
        // XXX: is this the same thing??
        regs.eflags = registers.rflags as u32;

        let sregs = self.vm.vcpu_fd.get_sregs().unwrap();
        regs.segments.cs = sregs.cs.selector as u32;
        regs.segments.ss = sregs.ss.selector as u32;
        regs.segments.ds = sregs.ds.selector as u32;
        regs.segments.fs = sregs.fs.selector as u32;
        regs.segments.gs = sregs.gs.selector as u32;

        Ok(())
    }

    fn write_registers(
        &mut self,
        _regs: &<Self::Arch as gdbstub::arch::Arch>::Registers,
    ) -> gdbstub::target::TargetResult<(), Self> {
        todo!()
    }

    #[tracing::instrument(level = "debug", target = "gdb", skip(self, data))]
    fn read_addrs(
        &mut self,
        start_addr: <Self::Arch as gdbstub::arch::Arch>::Usize,
        data: &mut [u8],
    ) -> gdbstub::target::TargetResult<usize, Self> {
        self.vm
            .guest_memory
            .read_slice(data, debug_guest_address(start_addr))
            .map_err(|_| TargetError::NonFatal)?;
        Ok(data.len())
    }

    #[tracing::instrument(level = "debug", target = "gdb", skip(self, data))]
    fn write_addrs(
        &mut self,
        start_addr: <Self::Arch as gdbstub::arch::Arch>::Usize,
        data: &[u8],
    ) -> gdbstub::target::TargetResult<(), Self> {
        self.vm
            .guest_memory
            .write_slice(data, debug_guest_address(start_addr))
            .map_err(|_| TargetError::NonFatal)?;
        Ok(())
    }

    fn support_resume(
        &mut self,
    ) -> Option<gdbstub::target::ext::base::singlethread::SingleThreadResumeOps<'_, Self>> {
        Some(self)
    }
}

impl<'a> SingleThreadResume for DebugVm<'a> {
    #[tracing::instrument(level = "debug", target = "gdb", skip_all)]
    fn resume(&mut self, _signal: Option<gdbstub::common::Signal>) -> Result<(), Self::Error> {
        if self.stepping {
            self.stepping = false;
            self.update_debug_state(|debug_vm| {
                debug_vm.current_debug_state.control &= !KVM_GUESTDBG_SINGLESTEP;
            });
        }
        Ok(())
    }

    fn support_single_step(
        &mut self,
    ) -> Option<gdbstub::target::ext::base::singlethread::SingleThreadSingleStepOps<'_, Self>> {
        Some(self)
    }
}

impl<'a> SingleThreadSingleStep for DebugVm<'a> {
    #[tracing::instrument(level = "debug", target = "gdb", skip_all)]
    fn step(&mut self, _signal: Option<gdbstub::common::Signal>) -> Result<(), Self::Error> {
        self.stepping = true;
        self.update_debug_state(|debug_vm| {
            debug_vm.current_debug_state.control |= KVM_GUESTDBG_SINGLESTEP;
        });
        Ok(())
    }
}

pub struct MyGdbBlockingEventLoop<'a> {
    _marker: PhantomData<&'a ()>,
}

impl<'a> run_blocking::BlockingEventLoop for MyGdbBlockingEventLoop<'a> {
    type Target = DebugVm<'a>;

    type Connection = TcpStream;

    type StopReason = SingleThreadStopReason<u64>;

    fn wait_for_stop_reason(
        target: &mut Self::Target,
        _: &mut Self::Connection,
    ) -> Result<
        run_blocking::Event<Self::StopReason>,
        run_blocking::WaitForStopReasonError<
            <Self::Target as Target>::Error,
            <Self::Connection as gdbstub::conn::Connection>::Error,
        >,
    > {
        loop {
            let stop_reason = target.run();
            return Ok(run_blocking::Event::TargetStopped(stop_reason));
        }
    }

    fn on_interrupt(
        _target: &mut Self::Target,
    ) -> Result<Option<Self::StopReason>, <Self::Target as Target>::Error> {
        todo!()
    }
}

fn wait_for_gdb_connection(port: u16) -> anyhow::Result<TcpStream> {
    let sockaddr = format!("localhost:{}", port);
    eprintln!("Waiting for a GDB connection on {:?}...", sockaddr);
    let sock = TcpListener::bind(sockaddr)?;
    let (stream, addr) = sock.accept()?;

    // Blocks until a GDB client connects via TCP.
    // i.e: Running `target remote localhost:<port>` from the GDB prompt.

    eprintln!("Debugger connected from {}", addr);
    Ok(stream) // `TcpStream` implements `gdbstub::Connection`
}
