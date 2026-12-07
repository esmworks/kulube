//! The caller's terminal, for `-t`: its size, and raw mode while a container's process has it, so that every key goes to
//! the process as it is typed and the process's terminal does the echo and the line editing.

use std::io::IsTerminal;

/// Whether this process's input is a terminal.
pub fn input_is_terminal() -> bool {
    std::io::stdin().is_terminal()
}

/// The terminal's rows and columns, when the output is a terminal.
#[cfg(unix)]
pub fn size() -> Option<(u16, u16)> {
    let mut size: libc::winsize = unsafe { std::mem::zeroed() };
    let got = unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut size) };
    (got == 0 && size.ws_row > 0).then_some((size.ws_row, size.ws_col))
}

#[cfg(windows)]
pub fn size() -> Option<(u16, u16)> {
    use windows::Win32::System::Console::{
        CONSOLE_SCREEN_BUFFER_INFO, GetConsoleScreenBufferInfo, GetStdHandle, STD_OUTPUT_HANDLE,
    };
    let mut info = CONSOLE_SCREEN_BUFFER_INFO::default();
    unsafe { GetConsoleScreenBufferInfo(GetStdHandle(STD_OUTPUT_HANDLE).ok()?, &mut info).ok()? };
    let rows = info.srWindow.Bottom - info.srWindow.Top + 1;
    let cols = info.srWindow.Right - info.srWindow.Left + 1;
    (rows > 0 && cols > 0).then_some((rows as u16, cols as u16))
}

/// Raw mode on the input terminal until dropped.
pub struct Raw {
    #[cfg(unix)]
    saved: libc::termios,
    #[cfg(windows)]
    saved: (u32, u32),
}

#[cfg(unix)]
impl Raw {
    pub fn enter() -> Option<Raw> {
        let mut saved: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(libc::STDIN_FILENO, &mut saved) } != 0 {
            return None;
        }
        let mut raw = saved;
        unsafe { libc::cfmakeraw(&mut raw) };
        if unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &raw) } != 0 {
            return None;
        }
        Some(Raw { saved })
    }
}

#[cfg(unix)]
impl Drop for Raw {
    fn drop(&mut self) {
        unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &self.saved) };
    }
}

#[cfg(windows)]
impl Raw {
    pub fn enter() -> Option<Raw> {
        use windows::Win32::System::Console::{
            CONSOLE_MODE, ENABLE_ECHO_INPUT, ENABLE_LINE_INPUT, ENABLE_PROCESSED_INPUT, ENABLE_VIRTUAL_TERMINAL_INPUT,
            ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, GetStdHandle, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
            SetConsoleMode,
        };
        unsafe {
            let input = GetStdHandle(STD_INPUT_HANDLE).ok()?;
            let output = GetStdHandle(STD_OUTPUT_HANDLE).ok()?;
            let (mut in_mode, mut out_mode) = (CONSOLE_MODE::default(), CONSOLE_MODE::default());
            GetConsoleMode(input, &mut in_mode).ok()?;
            GetConsoleMode(output, &mut out_mode).ok()?;
            let raw_in = (in_mode & !(ENABLE_ECHO_INPUT | ENABLE_LINE_INPUT | ENABLE_PROCESSED_INPUT))
                | ENABLE_VIRTUAL_TERMINAL_INPUT;
            SetConsoleMode(input, raw_in).ok()?;
            let _ = SetConsoleMode(output, out_mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING);
            Some(Raw { saved: (in_mode.0, out_mode.0) })
        }
    }
}

#[cfg(windows)]
impl Drop for Raw {
    fn drop(&mut self) {
        use windows::Win32::System::Console::{
            CONSOLE_MODE, GetStdHandle, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetConsoleMode,
        };
        unsafe {
            if let Ok(input) = GetStdHandle(STD_INPUT_HANDLE) {
                let _ = SetConsoleMode(input, CONSOLE_MODE(self.saved.0));
            }
            if let Ok(output) = GetStdHandle(STD_OUTPUT_HANDLE) {
                let _ = SetConsoleMode(output, CONSOLE_MODE(self.saved.1));
            }
        }
    }
}
