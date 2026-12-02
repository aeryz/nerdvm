set disassemble-next-line on
add-auto-load-safe-path /nix/store/33fr3vkgj7d4m5yrlgqm6nc008ds068f-linux-6.18.62-dev/lib/modules/6.18.62/source/scripts/gdb/vmlinux-gdb.py
file ./result/vmlinux
target remote :8080

