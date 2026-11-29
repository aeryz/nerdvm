use std::{
    collections::HashMap,
    marker::PhantomData,
    net::{TcpListener, TcpStream},
};

use gdbstub::{
    stub::{BaseStopReason, GdbStub, SingleThreadStopReason, run_blocking},
    target::{
        Target,
        ext::{
            base::{
                BaseOps,
                singlethread::{SingleThreadBase, SingleThreadResume, SingleThreadSingleStep},
            },
            breakpoints::{Breakpoints, SwBreakpoint},
        },
    },
};
use kvm_bindings::{
    KVM_GUESTDBG_ENABLE, KVM_GUESTDBG_SINGLESTEP, KVM_GUESTDBG_USE_SW_BP, kvm_debug_exit_arch,
};
use vm_memory::{Bytes, GuestAddress};

use crate::vmm::Vm;

pub struct DebugVm<'a> {
    pub vm: &'a mut Vm,
    pub breakpoints: HashMap<u64, u8>,
    pub stepping: bool,
}

impl<'a> DebugVm<'a> {
    pub fn attach_blocking(vm: &mut Vm) {
        let mut debug_vm = DebugVm {
            vm,
            breakpoints: HashMap::new(),
            stepping: false,
        };

        let stub = GdbStub::<DebugVm, _>::new(wait_for_gdb_connection(8080).unwrap());

        stub.run_blocking::<MyGdbBlockingEventLoop>(&mut debug_vm)
            .unwrap();
    }

    pub fn run(&mut self) -> BaseStopReason<(), u64> {
        let cb = |_: &mut Vm, exit: kvm_debug_exit_arch| {
            if exit.exception == 3 {
                return Some(BaseStopReason::SwBreak(()));
            }

            println!("here???");
            if self.stepping {
                return Some(BaseStopReason::DoneStep);
            }

            None
        };

        self.vm.run(cb)
    }

    pub fn add_breakpoint(&mut self, addr: u64, byte: u8) {
        self.breakpoints.insert(addr, byte);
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
        None
    }

    fn support_hw_watchpoint(
        &mut self,
    ) -> Option<gdbstub::target::ext::breakpoints::HwWatchpointOps<'_, Self>> {
        None
    }
}

impl<'a> SwBreakpoint for DebugVm<'a> {
    #[tracing::instrument(target = "gdb", skip(self, _kind))]
    fn add_sw_breakpoint(
        &mut self,
        addr: <Self::Arch as gdbstub::arch::Arch>::Usize,
        _kind: <Self::Arch as gdbstub::arch::Arch>::BreakpointKind,
    ) -> gdbstub::target::TargetResult<bool, Self> {
        println!("add bp");
        let mut byte = [0u8];
        let _ = self
            .vm
            .guest_memory
            .read(&mut byte, GuestAddress(addr))
            .unwrap();

        self.vm
            .guest_memory
            .write(&[0xcc], GuestAddress(addr))
            .unwrap();

        self.add_breakpoint(addr, byte[0]);

        Ok(true)
    }

    #[tracing::instrument(target = "gdb", skip(self, _kind))]
    fn remove_sw_breakpoint(
        &mut self,
        addr: <Self::Arch as gdbstub::arch::Arch>::Usize,
        _kind: <Self::Arch as gdbstub::arch::Arch>::BreakpointKind,
    ) -> gdbstub::target::TargetResult<bool, Self> {
        println!("remove bp");
        let byte = self.breakpoints.remove(&addr).unwrap();
        self.vm
            .guest_memory
            .write(&[byte], GuestAddress(addr))
            .unwrap();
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

    #[tracing::instrument(target = "gdb", skip(self, data))]
    fn read_addrs(
        &mut self,
        start_addr: <Self::Arch as gdbstub::arch::Arch>::Usize,
        data: &mut [u8],
    ) -> gdbstub::target::TargetResult<usize, Self> {
        println!(
            "[GDB] reading addrs from {start_addr} for {} bytes",
            data.len()
        );
        self.vm
            .guest_memory
            .read_slice(data, GuestAddress(start_addr))
            .unwrap();
        Ok(data.len())
    }

    #[tracing::instrument(target = "gdb", skip(self, _data))]
    fn write_addrs(
        &mut self,
        _start_addr: <Self::Arch as gdbstub::arch::Arch>::Usize,
        _data: &[u8],
    ) -> gdbstub::target::TargetResult<(), Self> {
        todo!()
    }

    fn support_resume(
        &mut self,
    ) -> Option<gdbstub::target::ext::base::singlethread::SingleThreadResumeOps<'_, Self>> {
        Some(self)
    }
}

impl<'a> SingleThreadResume for DebugVm<'a> {
    #[tracing::instrument(target = "gdb", skip_all)]
    fn resume(&mut self, _signal: Option<gdbstub::common::Signal>) -> Result<(), Self::Error> {
        if self.stepping {
            self.vm
                .vcpu_fd
                .set_guest_debug(&kvm_bindings::kvm_guest_debug {
                    control: KVM_GUESTDBG_ENABLE | KVM_GUESTDBG_USE_SW_BP,
                    ..Default::default()
                })
                .unwrap();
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
    #[tracing::instrument(target = "gdb", skip_all)]
    fn step(&mut self, _signal: Option<gdbstub::common::Signal>) -> Result<(), Self::Error> {
        println!("Stepping in");
        self.stepping = true;
        self.vm
            .vcpu_fd
            .set_guest_debug(&kvm_bindings::kvm_guest_debug {
                control: KVM_GUESTDBG_ENABLE | KVM_GUESTDBG_USE_SW_BP | KVM_GUESTDBG_SINGLESTEP,
                ..Default::default()
            })
            .unwrap();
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
