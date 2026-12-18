#!/bin/sh
# rustc-remap.sh - the rustc that cargo runs for TheTaaJ's own programs
# (privacy-paths-1): rustc itself, with every path of the machine that
# builds them taken out of what it writes.
#
# Rust keeps source paths in a program: each panic's place ("panicked
# at FILE:LINE"), and debug information. As written they were absolute -
# the builder's home directory with its user name, the source tree's
# place, rustup's copy of the standard library (build-std) - in every
# program on every disk (privacy-paths-1 counted 34 in libc.a, 28 in the
# shell, about 3000 in the kernel). So the same program built in two
# places differed, and it said who built it where.
#
# Each is mapped to a fixed name, the most specific last (rustc applies
# the last mapping that matches): the home directory to "~", then
# rustup's directory to /rustup, cargo's to /cargo, and this source tree
# to "." - so a panic says "./user/src/bin/shell.rs:42", as relative as
# it can be and the same everywhere.
#
# TheKernel's copy of TheTaaJ's tools/rustc-remap.sh: TheKernel builds on
# its own too. Its tree, mapped to ".", is this repository's.
#
# Named as `build.rustc-wrapper` in kernel64/.cargo/config.toml
# (cargo runs it as `rustc-remap.sh RUSTC ARGS...`), not as rustflags:
# those are set per target there, and RUSTFLAGS from outside would
# replace them rather than add to them.
rustc=$1
shift
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
# Inside TheTaaJ (this tree its submodule "kernel"), kernel64 also builds
# the superproject's crates - heap, console, virtio, e1000 - which cargo
# names by absolute paths outside this tree: the superproject is the one
# root then, "./kernel/kernel64/src/..." and "./console/src/..." (MaK-WSL,
# mailbox 369: "$ROOT=." alone left "~/<tree>/console/..."). Built on its
# own, this tree is the root.
TOP=$ROOT
if [ -f "$ROOT/../.gitmodules" ] && grep -q '^[[:space:]]*path = kernel$' "$ROOT/../.gitmodules"; then
    TOP=$(cd "$ROOT/.." && pwd)
fi
exec "$rustc" "$@" \
    "--remap-path-prefix=$HOME=~" \
    "--remap-path-prefix=${RUSTUP_HOME:-$HOME/.rustup}=/rustup" \
    "--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo" \
    "--remap-path-prefix=$TOP=."
