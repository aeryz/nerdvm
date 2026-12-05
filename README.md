## Nerd VM

VMM for nerds which will eventually be a microVM but for now its just me messing around.

### Extract a kernel image

Run the Linux `extract-vmlinux` script with its decompression dependencies:

```sh
nix run .#extract-vmlinux -- ./vmlinuz-virt > ./vmlinux
```

To build the runnable package instead:

```sh
nix build .#extract-vmlinux
./result/bin/extract-vmlinux ./vmlinuz-virt > ./vmlinux
```

### Build a debug kernel

```sh
nix build .#debug-kernel
```

The output contains `bzImage`, an unstripped `vmlinux` with debug information,
`source`, and `config`.

### Linux boot and filesystem roadmap

#### Boot Linux to userspace

- [x] Build the debug kernel.
- [x] Implement gdbstub for debugging.
- [x] Complete the x86 Linux boot.
- [ ] Implement a serial console with UART.
- [ ] Provide interrupt-controller and timer support.
- [ ] Load a minimal initramfs with a working `/init`, mount `/proc`, `/sys`,
  and `/dev`, and reach an interactive serial shell.

#### Support filesystem operations

- [ ] Verify create, read, write, rename, and unlink inside the initramfs
  filesystem. These operations are implemented by guest Linux, not the VMM.
- [ ] Implement a virtio block device backed by a host disk image: discovery,
  feature negotiation, virtqueues, read/write/flush requests, completion
  interrupts, and guest-memory bounds checks.
- [ ] Mount an ext4 filesystem in the guest, exercise file operations, sync
  and reboot cleanly, and verify the data persists.

Use one vCPU and an initramfs first. Sharing a host directory through
virtio-fs or 9p is a separate optional feature.
