#!/bin/sh
set -e
cd "$(dirname "$0")"
clang --target=aarch64-linux-gnu -c coop.S -o coop.o
ld.lld -Ttext=0x3c461d0 -e start --defsym ST=0x4ea4800 --defsym PG_4c7d=0x4c7d000 --defsym PG_4c7e=0x4c7e000 --defsym PG_4c7f=0x4c7f000 --defsym PG_4e7c=0x4e7c000 --defsym CREATE=0x372a70 --defsym TAKE=0x36fbd0 --defsym DROP=0x36fde0 -o coop.elf coop.o
llvm-objcopy -O binary coop.elf coop.bin
ls -l coop.bin
llvm-nm coop.elf | sort
