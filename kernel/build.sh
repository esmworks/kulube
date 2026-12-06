#!/bin/sh
# Builds the kernel inside a Debian machine. Expects the configuration at /root/config; leaves the kernel at
# /root/out/Image and the configuration it was built with at /root/out/config.
set -eu

VERSION=6.18.67
SHA256=5101aecb9198c8153f6915b5f5186333b8e5f01b7f19ae465f39c14dc3a0a54c

export DEBIAN_FRONTEND=noninteractive
apt-get update -qq
apt-get install -y -qq --no-install-recommends \
    bc bison build-essential ca-certificates cpio curl flex kmod libelf-dev libssl-dev perl python3 xz-utils >/dev/null

cd /root
if [ ! -f "linux-$VERSION.tar.xz" ]; then
    curl -fsSLO "https://cdn.kernel.org/pub/linux/kernel/v6.x/linux-$VERSION.tar.xz"
fi
echo "$SHA256  linux-$VERSION.tar.xz" | sha256sum -c -
rm -rf "linux-$VERSION"
tar -xf "linux-$VERSION.tar.xz"
cd "linux-$VERSION"

cp /root/config .config
# No debugging information: it makes the kernel larger and slower to build, and no one reads it on a user's Mac.
scripts/config \
    --disable DEBUG_INFO_DWARF_TOOLCHAIN_DEFAULT --enable DEBUG_INFO_NONE --disable DEBUG_INFO_BTF \
    --set-str LOCALVERSION "-kulube"
make olddefconfig >/dev/null
make -j"$(nproc)" Image 2>&1 | tail -5

mkdir -p /root/out
cp arch/arm64/boot/Image /root/out/Image
cp .config /root/out/config
ls -l /root/out
