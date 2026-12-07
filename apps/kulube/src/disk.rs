//! Disk files: how an empty one is made and how one is copied for a machine or a build. On macOS and Linux a disk is a
//! sparse raw file, copied as a copy-on-write clone where the file system has them. Hyper-V attaches only virtual hard
//! disks and refuses sparse files, so on Windows a disk is a dynamic VHDX that grows as it is written, and a copy is a
//! differencing disk: a child that holds only what comes to differ from its parent, which must then stay where it is.

#[cfg(not(windows))]
use anyhow::Result;
use std::path::{Path, PathBuf};

/// The extension of a disk file.
#[cfg(not(windows))]
pub const EXT: &str = "raw";
#[cfg(windows)]
pub const EXT: &str = "vhdx";

/// A name for a disk to be made under before it is complete, `NAME.partial-WRITER.EXT`, which no other writer uses:
/// Windows opens a virtual disk only under its own extension.
pub fn partial(disk: &Path) -> PathBuf {
    let stem = disk.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    disk.with_file_name(format!("{stem}.partial-{}.{EXT}", crate::paths::writer_tag()))
}

/// Makes an empty disk of `bytes` that takes room only as it is written.
#[cfg(not(windows))]
pub fn create(path: &Path, bytes: u64) -> Result<()> {
    std::fs::File::create(path)?.set_len(bytes)?;
    Ok(())
}

/// A copy-on-write clone: instant, and it takes room only where the copy comes to differ.
#[cfg(target_os = "macos")]
pub fn clone(from: &Path, to: &Path) -> Result<()> {
    use std::ffi::CString;
    let (from_c, to_c) =
        (CString::new(from.as_os_str().as_encoded_bytes())?, CString::new(to.as_os_str().as_encoded_bytes())?);
    if unsafe { libc::clonefile(from_c.as_ptr(), to_c.as_ptr(), 0) } != 0 {
        let e = std::io::Error::last_os_error();
        anyhow::bail!("{} could not be cloned to {}: {e}", from.display(), to.display());
    }
    Ok(())
}

/// A clone where the file system shares blocks between files (Btrfs, XFS), else a copy that keeps the holes.
#[cfg(target_os = "linux")]
pub fn clone(from: &Path, to: &Path) -> Result<()> {
    let status = std::process::Command::new("cp")
        .args(["--reflink=auto", "--sparse=always", "--"])
        .arg(from)
        .arg(to)
        .status()?;
    if !status.success() {
        anyhow::bail!("{} could not be copied to {}: cp ended with {status}", from.display(), to.display());
    }
    Ok(())
}

/// A copy of a disk that stands alone: a clone where a clone does not lean on its source, as on macOS and Linux.
#[cfg(not(windows))]
pub fn copy(from: &Path, to: &Path) -> Result<()> {
    clone(from, to)
}

/// Whether `copy` can be taken of a running machine's disk: on Windows the machine holds it open.
pub const COPIES_WHILE_RUNNING: bool = cfg!(not(windows));

/// A copy of a disk that stands alone. A Windows clone is a differencing disk that leans on its source, which a
/// container's root disk is not fit for, as it keeps changing: a whole copy, which keeps the root's own parent.
#[cfg(windows)]
pub fn copy(from: &Path, to: &Path) -> Result<()> {
    std::fs::copy(from, to)?;
    Ok(())
}

#[cfg(windows)]
pub use self::vhd::{clone, create};

#[cfg(windows)]
mod vhd {
    use anyhow::{Result, bail};
    use std::path::Path;
    use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HANDLE};
    use windows::Win32::Storage::Vhd::{
        CREATE_VIRTUAL_DISK_FLAG_NONE, CREATE_VIRTUAL_DISK_PARAMETERS, CREATE_VIRTUAL_DISK_PARAMETERS_0,
        CREATE_VIRTUAL_DISK_PARAMETERS_0_1, CREATE_VIRTUAL_DISK_VERSION_2, CreateVirtualDisk, VIRTUAL_DISK_ACCESS_NONE,
        VIRTUAL_STORAGE_TYPE, VIRTUAL_STORAGE_TYPE_DEVICE_VHDX, VIRTUAL_STORAGE_TYPE_VENDOR_MICROSOFT,
    };
    use windows::core::{HSTRING, PCWSTR};

    /// A block of a dynamic disk is the step it grows by; a small one keeps a file system's scattered metadata from
    /// taking room it does not use.
    const BLOCK: u32 = 1 << 20;

    pub fn create(path: &Path, bytes: u64) -> Result<()> {
        make(path, bytes, None)
    }

    /// A differencing disk whose parent is `from`.
    pub fn clone(from: &Path, to: &Path) -> Result<()> {
        make(to, 0, Some(&std::path::absolute(from)?))
    }

    fn make(path: &Path, bytes: u64, parent: Option<&Path>) -> Result<()> {
        let storage = VIRTUAL_STORAGE_TYPE {
            DeviceId: VIRTUAL_STORAGE_TYPE_DEVICE_VHDX,
            VendorId: VIRTUAL_STORAGE_TYPE_VENDOR_MICROSOFT,
        };
        let parent_path = parent.map(HSTRING::from);
        let params = CREATE_VIRTUAL_DISK_PARAMETERS {
            Version: CREATE_VIRTUAL_DISK_VERSION_2,
            Anonymous: CREATE_VIRTUAL_DISK_PARAMETERS_0 {
                Version2: CREATE_VIRTUAL_DISK_PARAMETERS_0_1 {
                    MaximumSize: bytes,
                    BlockSizeInBytes: if parent.is_some() { 0 } else { BLOCK },
                    ParentPath: parent_path.as_ref().map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr())),
                    ..Default::default()
                },
            },
        };
        let target = HSTRING::from(std::path::absolute(path)?.as_path());
        let mut handle = HANDLE::default();
        let error = unsafe {
            CreateVirtualDisk(
                &storage,
                &target,
                VIRTUAL_DISK_ACCESS_NONE,
                None,
                CREATE_VIRTUAL_DISK_FLAG_NONE,
                0,
                &params,
                None,
                &mut handle,
            )
        };
        if error != ERROR_SUCCESS {
            let what = match parent {
                Some(parent) => format!("a copy of {} at {}", parent.display(), path.display()),
                None => format!("a disk at {}", path.display()),
            };
            bail!("{what} could not be made: {}", windows::core::Error::from(error.to_hresult()).message());
        }
        unsafe { CloseHandle(handle)? };
        Ok(())
    }
}
