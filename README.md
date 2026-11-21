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
