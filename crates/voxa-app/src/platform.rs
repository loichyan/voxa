#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::fs::OpenOptions;
    use std::io::Write;
    use std::panic::PanicHookInfo;
    use std::path::PathBuf;
    use std::ptr;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
    const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
    const STD_ERROR_HANDLE: u32 = -12i32 as u32;
    const INVALID_HANDLE_VALUE: *mut c_void = -1isize as *mut c_void;
    const FILE_TYPE_UNKNOWN: u32 = 0;
    const MB_OK: u32 = 0x0000_0000;
    const MB_ICONERROR: u32 = 0x0000_0010;

    static DIALOG_SHOWN: AtomicBool = AtomicBool::new(false);

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn AttachConsole(dw_process_id: u32) -> i32;
        fn GetConsoleWindow() -> *mut c_void;
        fn GetFileType(h_file: *mut c_void) -> u32;
        fn GetStdHandle(n_std_handle: u32) -> *mut c_void;
        fn SetStdHandle(n_std_handle: u32, h_handle: *mut c_void) -> i32;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn MessageBoxW(
            h_wnd: *mut c_void,
            lp_text: *const u16,
            lp_caption: *const u16,
            u_type: u32,
        ) -> i32;
    }

    fn is_valid_handle(handle: *mut c_void) -> bool {
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return false;
        }
        // SAFETY: `handle` is non-null and not INVALID_HANDLE_VALUE.
        unsafe { GetFileType(handle) != FILE_TYPE_UNKNOWN }
    }

    fn has_console_or_stderr() -> bool {
        // SAFETY: Querying standard handles and console window has no preconditions.
        unsafe {
            is_valid_handle(GetStdHandle(STD_ERROR_HANDLE))
                || is_valid_handle(GetStdHandle(STD_OUTPUT_HANDLE))
                || !GetConsoleWindow().is_null()
        }
    }

    pub(crate) fn attach_parent_console() {
        // SAFETY: Querying standard handles and conditionally attaching to the parent console.
        unsafe {
            let prev_stdout = GetStdHandle(STD_OUTPUT_HANDLE);
            let prev_stderr = GetStdHandle(STD_ERROR_HANDLE);
            let stdout_valid = is_valid_handle(prev_stdout);
            let stderr_valid = is_valid_handle(prev_stderr);

            if stdout_valid && stderr_valid {
                return;
            }
            if AttachConsole(ATTACH_PARENT_PROCESS) == 0 {
                return;
            }
            if stdout_valid {
                SetStdHandle(STD_OUTPUT_HANDLE, prev_stdout);
            }
            if stderr_valid {
                SetStdHandle(STD_ERROR_HANDLE, prev_stderr);
            }
        }
    }

    pub(crate) fn install_panic_hook() {
        let default_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            default_hook(info);
            if has_console_or_stderr() {
                return;
            }
            let message = format_panic(info);
            notify_gui_fatal_error("Voxa crashed", &message);
        }));
    }

    pub(crate) fn notify_gui_fatal_error(title: &str, message: &str) {
        if has_console_or_stderr() {
            return;
        }

        let log_path = write_error_log(title, message);
        if DIALOG_SHOWN.swap(true, Ordering::AcqRel) {
            return;
        }

        let body = match log_path {
            Some(path) => format!("{message}\n\nDetails written to:\n{}", path.display()),
            None => message.to_string(),
        };
        let wide_title = to_wide_null(title);
        let wide_body = to_wide_null(&body);

        // SAFETY: Both pointers reference valid null-terminated UTF-16 buffers for the call.
        unsafe {
            MessageBoxW(
                ptr::null_mut(),
                wide_body.as_ptr(),
                wide_title.as_ptr(),
                MB_OK | MB_ICONERROR,
            );
        }
    }

    fn format_panic(info: &PanicHookInfo<'_>) -> String {
        let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
            *s
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.as_str()
        } else {
            "unknown panic payload"
        };
        match info.location() {
            Some(location) => format!(
                "Panic at {}:{}:{}: {payload}",
                location.file(),
                location.line(),
                location.column()
            ),
            None => format!("Panic: {payload}"),
        }
    }

    fn write_error_log(title: &str, message: &str) -> Option<PathBuf> {
        let path = std::env::temp_dir().join("voxa-error.log");
        let epoch_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .ok()?;
        writeln!(file, "[{epoch_secs}] {title}: {message}").ok()?;
        Some(path)
    }

    fn to_wide_null(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }
}

#[cfg(not(windows))]
mod imp {
    pub(crate) fn attach_parent_console() {}
    pub(crate) fn install_panic_hook() {}
    pub(crate) fn notify_gui_fatal_error(_title: &str, _message: &str) {}
}

pub(crate) use imp::{attach_parent_console, install_panic_hook, notify_gui_fatal_error};
