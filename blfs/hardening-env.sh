#!/bin/sh
# Source this file when building BLFS C/C++ packages and MOSS on supported GCC/ld.
# Override FORTIFY level to 2 on older glibc/toolchains that do not support level 3.
FORTIFY_LEVEL=${FORTIFY_LEVEL:-3}
export CFLAGS="${CFLAGS:-} -O2 -fPIE -fstack-protector-strong -fstack-clash-protection -D_FORTIFY_SOURCE=${FORTIFY_LEVEL} -Wformat -Werror=format-security"
export CXXFLAGS="${CXXFLAGS:-} -O2 -fPIE -fstack-protector-strong -fstack-clash-protection -D_FORTIFY_SOURCE=${FORTIFY_LEVEL} -Wformat -Werror=format-security"
export LDFLAGS="${LDFLAGS:-} -pie -Wl,-z,relro,-z,now -Wl,-z,noexecstack"
# Rust uses LLVM/codegen and the system linker; C-only flags are not passed as RUSTFLAGS.
# PIC plus PIE/RELRO/NX link options are supported by the Linux GNU linker targets.
export RUSTFLAGS="${RUSTFLAGS:-} -C relocation-model=pic -C link-arg=-pie -C link-arg=-Wl,-z,relro,-z,now -C link-arg=-Wl,-z,noexecstack"
