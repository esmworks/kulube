#!/bin/sh
# Builds the kernel inside a Debian machine. Takes the architecture to build for (arm64, the default, or x86_64) and
# expects its configuration at /root/config; leaves the kernel at /root/out/Image (arm64) or /root/out/bzImage (x86_64)
# and the configuration it was built with at /root/out/config. When /root/fragment is there, its settings are laid over
# the configuration first, and the build stops when one of them does not hold: that is how the x86_64 configuration
# started from the arm64 one, and how settings a machine cannot do without are kept from being lost.
set -eu

ARCH=${1:-arm64}
VERSION=6.18.67
SHA256=5101aecb9198c8153f6915b5f5186333b8e5f01b7f19ae465f39c14dc3a0a54c

case $ARCH in
    arm64) image=arch/arm64/boot/Image target=Image cross=aarch64-linux-gnu- tools="gcc-aarch64-linux-gnu binutils-aarch64-linux-gnu" ;;
    x86_64) image=arch/x86/boot/bzImage target=bzImage cross=x86_64-linux-gnu- tools="gcc-x86-64-linux-gnu binutils-x86-64-linux-gnu" ;;
    *)
        echo "no kernel for $ARCH" >&2
        exit 2
        ;;
esac
case $(uname -m)-$ARCH in
    aarch64-arm64 | x86_64-x86_64) cross= tools= ;;
esac

export DEBIAN_FRONTEND=noninteractive
apt-get update -qq
# shellcheck disable=SC2086
apt-get install -y -qq --no-install-recommends \
    bc bison build-essential ca-certificates cpio curl flex kmod libelf-dev libssl-dev perl python3 xz-utils \
    $tools >/dev/null

cd /root
if [ ! -f "linux-$VERSION.tar.xz" ]; then
    curl -fsSLO "https://cdn.kernel.org/pub/linux/kernel/v6.x/linux-$VERSION.tar.xz"
fi
echo "$SHA256  linux-$VERSION.tar.xz" | sha256sum -c -
rm -rf "linux-$VERSION"
tar -xf "linux-$VERSION.tar.xz"
cd "linux-$VERSION"

export ARCH CROSS_COMPILE="$cross"
cp /root/config .config
make olddefconfig >/dev/null
if [ -f /root/fragment ]; then
    scripts/kconfig/merge_config.sh -m .config /root/fragment >/dev/null
fi
# No debugging information: it makes the kernel larger and slower to build, and no one reads it on a user's computer.
scripts/config \
    --disable DEBUG_INFO_DWARF_TOOLCHAIN_DEFAULT --enable DEBUG_INFO_NONE --disable DEBUG_INFO_BTF \
    --set-str LOCALVERSION "-kulube"
make olddefconfig >/dev/null
if [ -f /root/fragment ]; then
    missing=$(grep -E '^CONFIG_[A-Z0-9_]+=' /root/fragment | while read -r line; do
        grep -qx "$line" .config || echo "$line"
    done)
    if [ -n "$missing" ]; then
        echo "settings the configuration did not take:" >&2
        echo "$missing" >&2
        exit 1
    fi
fi
make -j"$(nproc)" "$target" 2>&1 | tail -5

mkdir -p /root/out
cp "$image" "/root/out/$target"
cp .config /root/out/config
ls -l /root/out
