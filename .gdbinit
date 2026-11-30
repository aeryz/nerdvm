set disassemble-next-line on
add-auto-load-safe-path /nix/store/2g6gb9wvnfy7d9clndhkm531n9s7k7j2-linux-6.18.62-dev/lib/modules/6.18.62/source/scripts/gdb/vmlinux-gdb.py
add-auto-load-safe-path /nix/store/2f0pzly778qdqpv8hpg8ll634b0br2vj-linux-6.18.62-dev/lib/modules/6.18.62/source/scripts/gdb/vmlinux-gdb.py
file ./result/vmlinux
target remote :8080

