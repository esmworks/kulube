//! What depends on the processor. Machines run the host's own architecture, so an image's Linux programs are built for
//! the processor kulube itself runs on.

/// The architecture as image registries name it.
#[cfg(target_arch = "aarch64")]
pub const IMAGE: &str = "arm64";
#[cfg(target_arch = "x86_64")]
pub const IMAGE: &str = "amd64";

/// Where a Debian-like image keeps its libraries, and the name of its program loader there.
#[cfg(target_arch = "aarch64")]
pub const LIBS: &str = "usr/lib/aarch64-linux-gnu";
#[cfg(target_arch = "aarch64")]
pub const LOADER: &str = "ld-linux-aarch64.so.1";
#[cfg(target_arch = "x86_64")]
pub const LIBS: &str = "usr/lib/x86_64-linux-gnu";
#[cfg(target_arch = "x86_64")]
pub const LOADER: &str = "ld-linux-x86-64.so.2";

/// The kernel's file name under kulube's home when no other kernel is named.
#[cfg(target_arch = "aarch64")]
pub const KERNEL: &str = "Image";
#[cfg(target_arch = "x86_64")]
pub const KERNEL: &str = "bzImage";
