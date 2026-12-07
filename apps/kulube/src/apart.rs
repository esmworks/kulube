//! Starting a machine's background process apart from the command that starts it, so that it outlives that command and
//! holds nothing of it: on Unix in a process group of its own; on Windows out of the caller's console and job, and with
//! only its log inherited. Windows otherwise hands a new process every handle that may be inherited, among them a
//! caller's output pipe it got from its own parent, and a caller that waits for that pipe to close (an SSH session)
//! would wait as long as the machine runs.

#[cfg(unix)]
use anyhow::Result;
#[cfg(unix)]
use std::fs::File;
#[cfg(unix)]
use std::path::Path;

/// A background process that was started apart.
pub struct Apart {
    #[cfg(unix)]
    child: std::process::Child,
    #[cfg(windows)]
    process: windows::Win32::Foundation::HANDLE,
}

#[cfg(unix)]
pub fn spawn(program: &Path, args: &[&str], log: &File) -> Result<Apart> {
    use std::os::unix::process::CommandExt;
    let child = std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log.try_clone()?)
        .process_group(0)
        .spawn()?;
    Ok(Apart { child })
}

#[cfg(unix)]
impl Apart {
    /// How it ended, once it has.
    pub fn ended(&mut self) -> Result<Option<String>> {
        Ok(self.child.try_wait()?.map(|status| status.to_string()))
    }

    pub fn kill(&mut self) {
        let _ = self.child.kill();
    }
}

#[cfg(windows)]
pub use self::windows_process::spawn;

#[cfg(windows)]
mod windows_process {
    use super::Apart;
    use anyhow::{Result, anyhow};
    use std::fs::File;
    use std::os::windows::io::AsRawHandle;
    use std::path::Path;
    use windows::Win32::Foundation::{
        CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE, STILL_ACTIVE, WAIT_OBJECT_0,
    };
    use windows::Win32::System::Threading::{
        CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT,
        CreateProcessW, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess,
        GetExitCodeProcess, InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
        PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, STARTF_USESTDHANDLES,
        STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
    };
    use windows::core::PWSTR;

    /// A copy of a handle that a new process may inherit.
    fn inheritable(file: &File) -> Result<HANDLE> {
        let mut copy = HANDLE::default();
        unsafe {
            let this = GetCurrentProcess();
            DuplicateHandle(this, HANDLE(file.as_raw_handle()), this, &mut copy, 0, true, DUPLICATE_SAME_ACCESS)?;
        }
        Ok(copy)
    }

    fn quoted(text: &str) -> String {
        if text.is_empty() || text.contains([' ', '\t', '"']) {
            format!("\"{}\"", text.replace('"', "\\\""))
        } else {
            text.to_string()
        }
    }

    pub fn spawn(program: &Path, args: &[&str], log: &File) -> Result<Apart> {
        let nul = std::fs::OpenOptions::new().read(true).open("NUL")?;
        let output = inheritable(log)?;
        let input = inheritable(&nul)?;
        let handles = [output, input];
        let started = (|| -> Result<Apart> {
            let mut size = 0usize;
            let _ = unsafe { InitializeProcThreadAttributeList(None, 1, None, &mut size) };
            let mut buffer = vec![0u8; size];
            let list = LPPROC_THREAD_ATTRIBUTE_LIST(buffer.as_mut_ptr().cast());
            unsafe {
                InitializeProcThreadAttributeList(Some(list), 1, None, &mut size)?;
                UpdateProcThreadAttribute(
                    list,
                    0,
                    PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                    Some(handles.as_ptr().cast()),
                    std::mem::size_of_val(&handles),
                    None,
                    None,
                )?;
            }
            let mut info = STARTUPINFOEXW::default();
            info.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
            info.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            info.StartupInfo.hStdInput = input;
            info.StartupInfo.hStdOutput = output;
            info.StartupInfo.hStdError = output;
            info.lpAttributeList = list;
            let line: Vec<String> = std::iter::once(program.to_string_lossy().into_owned())
                .chain(args.iter().map(|a| a.to_string()))
                .map(|word| quoted(&word))
                .collect();
            let apart =
                EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP | CREATE_UNICODE_ENVIRONMENT;
            let mut last = None;
            // Out of the caller's job when the job lets processes leave it; within it otherwise.
            for flags in [apart | CREATE_BREAKAWAY_FROM_JOB, apart] {
                let mut command: Vec<u16> = line.join(" ").encode_utf16().chain(std::iter::once(0)).collect();
                let mut process = PROCESS_INFORMATION::default();
                let made = unsafe {
                    CreateProcessW(
                        None,
                        Some(PWSTR(command.as_mut_ptr())),
                        None,
                        None,
                        true,
                        PROCESS_CREATION_FLAGS(flags.0),
                        None,
                        None,
                        &info.StartupInfo,
                        &mut process,
                    )
                };
                match made {
                    Ok(()) => {
                        unsafe {
                            let _ = CloseHandle(process.hThread);
                            DeleteProcThreadAttributeList(list);
                        }
                        return Ok(Apart { process: process.hProcess });
                    }
                    Err(e) => last = Some(e),
                }
            }
            unsafe { DeleteProcThreadAttributeList(list) };
            Err(anyhow!(
                "the machine's process could not be started: {}",
                last.map(|e| e.message()).unwrap_or_default()
            ))
        })();
        for handle in handles {
            let _ = unsafe { CloseHandle(handle) };
        }
        started
    }

    impl Apart {
        /// How it ended, once it has.
        pub fn ended(&mut self) -> Result<Option<String>> {
            if unsafe { WaitForSingleObject(self.process, 0) } != WAIT_OBJECT_0 {
                return Ok(None);
            }
            let mut code = STILL_ACTIVE.0 as u32;
            unsafe { GetExitCodeProcess(self.process, &mut code)? };
            Ok(Some(format!("exit code: {}", code as i32)))
        }

        pub fn kill(&mut self) {
            let _ = unsafe { TerminateProcess(self.process, 1) };
        }
    }

    impl Drop for Apart {
        fn drop(&mut self) {
            let _ = unsafe { CloseHandle(self.process) };
        }
    }
}
