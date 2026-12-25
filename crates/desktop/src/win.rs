//! The few Win32 calls the shell makes itself.
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_CANCELLED, ERROR_FILE_NOT_FOUND, GetLastError, HANDLE,
    HWND, POINT, WAIT_OBJECT_0,
};
use windows::Win32::Graphics::Gdi::{DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW};
use windows::Win32::Security::Cryptography::{CRYPT_STRING_BASE64, CryptStringToBinaryW};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
    CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
};
use windows::Win32::System::Threading::{
    CreateEventW, CreateMutexW, GetCurrentProcess, INFINITE, OpenProcess, PROCESS_SYNCHRONIZE,
    SetEvent, TerminateProcess, WaitForSingleObject,
};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FOS_DONTADDTORECENT, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR, FileOpenDialog,
    IFileOpenDialog, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, SIGDN_FILESYSPATH,
    SetCurrentProcessExplicitAppUserModelID, ShellExecuteExW, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, GetWindowPlacement, HWND_BOTTOM, MB_ICONERROR,
    MB_SETFOREGROUND, MessageBoxW, SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SetWindowPos, WINDOWPLACEMENT,
};
use windows_core::{HRESULT, HSTRING, PCWSTR, Result, w};

/// The main thread's apartment, which WebView2, the tray and the taskbar need.
/// Tauri makes one only with its first window, after the shell's own calls.
pub fn init_com() -> Result<()> {
    // SAFETY: once, at the start of the main thread; it lasts as long as the
    // process, so nothing closes it.
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).ok() }
}

pub fn set_app_id(id: &str) -> Result<()> {
    // SAFETY: the string outlives the call.
    unsafe { SetCurrentProcessExplicitAppUserModelID(&HSTRING::from(id)) }
}

pub fn error_box(title: &str, text: &str) {
    // SAFETY: both strings outlive the call, which returns when it is closed.
    unsafe {
        MessageBoxW(
            None,
            &HSTRING::from(text),
            &HSTRING::from(title),
            MB_ICONERROR | MB_SETFOREGROUND,
        );
    }
}

/// Test runs only: no cleanup of any kind, as if killed from outside.
pub fn end_at_once(code: u32) {
    // SAFETY: the pseudo handle is always valid; nothing runs after this.
    let _ = unsafe { TerminateProcess(GetCurrentProcess(), code) };
}

/// Waits for the process that asked for a restart, so that its lock and
/// browser profile are free.
pub fn wait_for_exit(pid: u32, limit: Duration) {
    // SAFETY: the handle is ours and closed once.
    unsafe {
        // An error means that it is gone already.
        if let Ok(process) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            WaitForSingleObject(
                process,
                u32::try_from(limit.as_millis()).unwrap_or(INFINITE),
            );
            let _ = CloseHandle(process);
        }
    }
}

/// The signal a second start sends to the first.
pub struct Wake(HANDLE);

// SAFETY: an event handle may be used from any thread.
unsafe impl Send for Wake {}

impl Wake {
    pub fn wait(&self) -> bool {
        // SAFETY: the handle stays open for the life of the process.
        unsafe { WaitForSingleObject(self.0, INFINITE) == WAIT_OBJECT_0 }
    }
}

/// None when another process with this name runs; it has been told to come
/// forward. The handles are kept until the process ends.
pub fn single_instance(id: &str) -> Result<Option<Wake>> {
    // SAFETY: names outlive the calls. The event exists before the lock, so
    // whoever finds the lock taken can signal its owner.
    unsafe {
        let name = HSTRING::from(format!(r"Local\{id}.wake"));
        let wake = CreateEventW(None, false, false, &name)?;
        CreateMutexW(None, false, &HSTRING::from(format!(r"Local\{id}.instance")))?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            // Windows lets only the process the user just started hand over
            // the foreground.
            let _ = AllowSetForegroundWindow(ASFW_ANY);
            SetEvent(wake)?;
            return Ok(None);
        }
        Ok(Some(Wake(wake)))
    }
}

/// Opens a web address in the default browser. The caller has checked the
/// scheme. On its own thread: this can wait for the browser.
pub fn open_url(url: String) {
    std::thread::spawn(move || {
        // SAFETY: COM is balanced on this thread and the strings outlive the
        // call.
        unsafe {
            let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
            ShellExecuteW(
                None,
                &HSTRING::from("open"),
                &HSTRING::from(url),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            );
            if com.is_ok() {
                CoUninitialize();
            }
        }
    });
}

/// Runs on a thread with an apartment of its own, as the shell's dialogs and
/// address handlers need.
fn in_apartment<T>(run: impl FnOnce() -> Result<T>) -> Result<T> {
    // SAFETY: balanced on this thread, after everything `run` made is gone.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).ok()?;
        let result = run();
        CoUninitialize();
        result
    }
}

/// Hands an address to the program that is registered for it, and says
/// whether there was one. The caller has made the address itself.
pub fn open_program_url(url: String) -> impl Future<Output = Result<()>> + Send + use<> {
    let (answer, opened) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let url = HSTRING::from(url);
        let mut call = SHELLEXECUTEINFOW {
            cbSize: u32::try_from(size_of::<SHELLEXECUTEINFOW>()).unwrap_or(0),
            // This thread ends at once, so nothing may be left to it.
            fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
            lpVerb: w!("open"),
            lpFile: PCWSTR(url.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        // SAFETY: `call` has its size set and its strings outlive the call.
        let _ = answer.send(in_apartment(|| unsafe { ShellExecuteExW(&mut call) }));
    });
    async {
        let ended = || HRESULT::from(ERROR_CANCELLED).into();
        opened.await.unwrap_or_else(|_| Err(ended()))
    }
}

/// Lets the person pick a program; None when they do not, or when the dialog
/// is open already.
pub fn pick_program(
    owner: HWND,
    title: &'static str,
) -> impl Future<Output = Result<Option<String>>> + Send + use<> {
    static OPEN: AtomicBool = AtomicBool::new(false);
    let (answer, picked) = tokio::sync::oneshot::channel();
    let owner = owner.0 as usize;
    if !OPEN.swap(true, Ordering::AcqRel) {
        std::thread::spawn(move || {
            let result = in_apartment(|| show_open_dialog(HWND(owner as *mut _), title));
            OPEN.store(false, Ordering::Release);
            let _ = answer.send(result);
        });
    }
    async { picked.await.unwrap_or(Ok(None)) }
}

fn show_open_dialog(owner: HWND, title: &str) -> Result<Option<String>> {
    let types = [COMDLG_FILTERSPEC {
        pszName: w!("Windows applications"),
        pszSpec: w!("*.exe"),
    }];
    // SAFETY: on a thread with an apartment; the strings outlive the calls,
    // and the path is copied before it is freed.
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetTitle(&HSTRING::from(title))?;
        dialog.SetFileTypes(&types)?;
        dialog.SetOptions(
            dialog.GetOptions()?
                | FOS_FORCEFILESYSTEM
                | FOS_FILEMUSTEXIST
                | FOS_NOCHANGEDIR
                | FOS_DONTADDTORECENT,
        )?;
        match dialog.Show(Some(owner)) {
            Err(error) if error.code() == HRESULT::from(ERROR_CANCELLED) => return Ok(None),
            shown => shown?,
        }
        let path = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let text = path.to_string();
        CoTaskMemFree(Some(path.0.cast()));
        Ok(text.ok())
    }
}

struct OpenedClipboard;

impl Drop for OpenedClipboard {
    fn drop(&mut self) {
        // SAFETY: made only after OpenClipboard succeeded on this thread.
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

pub fn write_clipboard(owner: HWND, text: &str) -> Result<()> {
    let units: Vec<u16> = text.encode_utf16().chain([0]).collect();
    // SAFETY: `units` is copied into a block of its size; Windows owns the
    // block once SetClipboardData succeeds.
    unsafe {
        // Another program can hold it for a moment.
        let mut attempt = 0;
        while let Err(error) = OpenClipboard(Some(owner)) {
            attempt += 1;
            if attempt == 10 {
                return Err(error);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let _open = OpenedClipboard;
        EmptyClipboard()?;
        let block = GlobalAlloc(GMEM_MOVEABLE, units.len() * 2)?;
        let target = GlobalLock(block).cast::<u16>();
        if target.is_null() {
            return Err(windows_core::Error::from_thread());
        }
        std::ptr::copy_nonoverlapping(units.as_ptr(), target, units.len());
        // Reports an error when the lock count reaches zero, as it should.
        let _ = GlobalUnlock(block);
        SetClipboardData(u32::from(CF_UNICODETEXT.0), Some(HANDLE(block.0)))?;
    }
    Ok(())
}

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

pub fn starts_at_login(name: &str) -> bool {
    // SAFETY: asks only whether the value exists.
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(RUN_KEY),
            &HSTRING::from(name),
            RRF_RT_REG_SZ,
            None,
            None,
            None,
        )
    }
    .is_ok()
}

pub fn set_start_at_login(name: &str, on: bool) -> Result<()> {
    let (key, name) = (HSTRING::from(RUN_KEY), HSTRING::from(name));
    if !on {
        // SAFETY: the strings outlive the call.
        let result = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, &key, &name) };
        return if result == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            result.ok()
        };
    }
    let exe = std::env::current_exe().map_err(windows_core::Error::from)?;
    let command: Vec<u16> = format!("\"{}\"", exe.display())
        .encode_utf16()
        .chain([0])
        .collect();
    let bytes = u32::try_from(command.len() * 2).unwrap_or(u32::MAX);
    // SAFETY: `command` holds `bytes` readable bytes.
    unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            &key,
            &name,
            REG_SZ.0,
            Some(command.as_ptr().cast()),
            bytes,
        )
    }
    .ok()
}

/// In hertz; 0 when Windows does not say, which the client understands.
pub fn refresh_rate(display: &str) -> u32 {
    let mut mode = DEVMODEW {
        dmSize: u16::try_from(size_of::<DEVMODEW>()).unwrap_or(0),
        ..Default::default()
    };
    // SAFETY: `mode` has its size set and is writable.
    let known =
        unsafe { EnumDisplaySettingsW(&HSTRING::from(display), ENUM_CURRENT_SETTINGS, &mut mode) };
    // 1 stands for "the hardware's default".
    if known.as_bool() && mode.dmDisplayFrequency > 1 {
        mode.dmDisplayFrequency
    } else {
        0
    }
}

/// Behind every other window, without a change of focus.
pub fn send_to_back(window: HWND) -> Result<()> {
    let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
    // SAFETY: changes only the order of a window of this process.
    unsafe { SetWindowPos(window, Some(HWND_BOTTOM), 0, 0, 0, 0, flags) }
}

/// Left, top, width and height the window returns to from maximised, relative
/// to the main screen's work area.
pub fn normal_bounds(window: HWND) -> Result<(i32, i32, i32, i32)> {
    let mut placement = WINDOWPLACEMENT {
        length: u32::try_from(size_of::<WINDOWPLACEMENT>()).unwrap_or(0),
        ptMinPosition: POINT::default(),
        ..Default::default()
    };
    // SAFETY: `placement` has its size set and is writable.
    unsafe { GetWindowPlacement(window, &mut placement)? };
    let r = placement.rcNormalPosition;
    Ok((r.left, r.top, r.right - r.left, r.bottom - r.top))
}

pub fn decode_base64(text: &str) -> Result<Vec<u8>> {
    let units: Vec<u16> = text.encode_utf16().collect();
    let mut length = 0;
    // SAFETY: the first call reports the size the second one fills.
    unsafe {
        CryptStringToBinaryW(&units, CRYPT_STRING_BASE64, None, &mut length, None, None)?;
        let mut bytes = vec![0; length as usize];
        CryptStringToBinaryW(
            &units,
            CRYPT_STRING_BASE64,
            Some(bytes.as_mut_ptr()),
            &mut length,
            None,
            None,
        )?;
        bytes.truncate(length as usize);
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64() {
        assert_eq!(decode_base64("aGk=").expect("valid"), b"hi");
        assert!(decode_base64("***").is_err());
    }

    #[test]
    fn the_second_instance_wakes_the_first() {
        let id = format!("net.hichat.app.test.{}", uuid::Uuid::new_v4());
        let first = single_instance(&id).expect("lock").expect("first");
        assert!(single_instance(&id).expect("lock").is_none());
        assert!(first.wait());
    }
}
