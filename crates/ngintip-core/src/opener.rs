//! Handing a URL to the system browser, and refusing to hand it anything else.
//!
//! GHSA-8gjv-9rx3-7232 came in through here: a link in an Organizer note reached a
//! command interpreter. The validation and the interpreter-free call live together so
//! neither can be used without the other, and so a second front end cannot reintroduce
//! the hole by writing its own version.

use crate::session::CmdResult;

/// What this is willing to hand to the system opener.
///
/// http(s) only, so a link can never reach `file:`, `smb:` or whichever scheme some
/// installed application has registered for itself. No whitespace and no control
/// characters either: neither is legal in a URL (RFC 3986), and both are exactly what
/// a command line splitter keys on, so refusing them costs nothing real and keeps the
/// surprise away from whatever this calls next.
pub fn check_openable_url(url: &str) -> CmdResult<()> {
    let lower = url.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Err("Only http(s) URLs can be opened".into());
    }
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("A URL cannot contain spaces or control characters".into());
    }
    // A scheme with nothing behind it is not a URL anyone meant to open.
    let after_scheme = url.splitn(2, "//").nth(1).unwrap_or("");
    if after_scheme.is_empty() || after_scheme.starts_with('/') {
        return Err("That URL has no host".into());
    }
    Ok(())
}

/// Hand a checked URL to whatever the system opens http(s) with.
///
/// ShellExecuteW is the call the shell itself uses to open a document: the URL goes to
/// the registered handler as one argument and is never a command line that anything
/// parses. That is the whole point of using it here rather than spawning a program.
#[cfg(target_os = "windows")]
pub fn hand_to_system_opener(url: &str) -> CmdResult<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    // Wide and NUL terminated, which is what the W suffix means.
    fn wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    }
    let verb = wide("open");
    let file = wide(url);
    // SAFETY: both pointers are to NUL terminated buffers that outlive the call, and
    // the three nulls are the documented "no parameters, no working directory, no
    // parent window" case.
    let rc = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    // Documented contract: anything above 32 is success, anything else is the error.
    if rc as isize > 32 {
        Ok(())
    } else {
        Err(format!("Failed to open browser (ShellExecute returned {})", rc as isize))
    }
}

#[cfg(not(target_os = "windows"))]
pub fn hand_to_system_opener(url: &str) -> CmdResult<()> {
    #[cfg(target_os = "macos")]
    let opener = "open";
    #[cfg(all(unix, not(target_os = "macos")))]
    let opener = "xdg-open";
    // One argument, no shell: `open` and `xdg-open` both take the URL as argv[1].
    std::process::Command::new(opener)
        .arg(url)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Failed to open browser: {e}"))
}
