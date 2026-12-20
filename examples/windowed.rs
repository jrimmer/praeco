//! The app the Windows tests install and update: a window, and nothing else. At each
//! start it adds a line to `starts.log` beside it: the version in `version.txt`, its
//! process id, and its arguments.
//!
//! With `--tray` its close button only hides it, and it quits when told that an update
//! needs it to. With `--busy` it also says no to that.

#[cfg(windows)]
fn main() {
    use std::io::Write as _;
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    static TRAY: AtomicBool = AtomicBool::new(false);
    static BUSY: AtomicBool = AtomicBool::new(false);

    unsafe extern "system" fn proc(w: windows_sys::Win32::Foundation::HWND, m: u32, a: usize, b: isize) -> isize {
        // SAFETY: plain window messages, as Windows passes them.
        unsafe {
            match m {
                WM_DESTROY => PostQuitMessage(0),
                WM_CLOSE if TRAY.load(SeqCst) => {
                    ShowWindow(w, SW_HIDE);
                }
                WM_QUERYENDSESSION => return isize::from(!BUSY.load(SeqCst)),
                WM_ENDSESSION if TRAY.load(SeqCst) && a != 0 && b as u32 == ENDSESSION_CLOSEAPP => {
                    DestroyWindow(w);
                }
                _ => return DefWindowProcW(w, m, a, b),
            }
            0
        }
    }
    let has = |flag: &str| std::env::args().any(|a| a == flag);
    BUSY.store(has("--busy"), SeqCst);
    TRAY.store(has("--tray") || has("--busy"), SeqCst);
    let dir = std::env::current_exe().unwrap().parent().unwrap().to_path_buf();
    let version = std::fs::read_to_string(dir.join("version.txt")).unwrap_or_default();
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (class, title) = (wide("praeco-test"), wide("praeco test app"));
    // SAFETY: the strings outlive the calls, and the message loop is the usual one.
    unsafe {
        let instance = GetModuleHandleW(std::ptr::null());
        let wc = WNDCLASSW { lpfnWndProc: Some(proc), hInstance: instance, lpszClassName: class.as_ptr(), ..std::mem::zeroed() };
        RegisterClassW(&wc);
        let w = CreateWindowExW(0, class.as_ptr(), title.as_ptr(), WS_OVERLAPPEDWINDOW | WS_VISIBLE, 50, 50, 300, 200, std::ptr::null_mut(), std::ptr::null_mut(), instance, std::ptr::null());
        assert!(!w.is_null(), "no window");
        let args: Vec<String> = std::env::args().skip(1).collect();
        let mut log = std::fs::OpenOptions::new().append(true).create(true).open(dir.join("starts.log")).unwrap();
        writeln!(log, "{} {} {}", version.trim(), std::process::id(), args.join(" ")).unwrap();
        drop(log);
        let mut msg = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            DispatchMessageW(&msg);
        }
    }
}

#[cfg(not(windows))]
fn main() {}
