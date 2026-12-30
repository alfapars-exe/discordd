//! Windows' own save dialog, and the Explorer window of a folder.
use std::path::{Path, PathBuf};
use tauri::{Manager, WebviewWindow};
use windows::Win32::Foundation::{ERROR_CANCELLED, HWND};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
    CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FileSaveDialog, IFileSaveDialog, IShellItem, SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
    ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows_core::{HRESULT, HSTRING, PCWSTR, Result};

use crate::Shell;

pub struct Save {
    pub title: Option<&'static str>,
    pub name: String,
    /// None is the folder Windows remembers.
    pub folder: Option<PathBuf>,
    pub kind: &'static str,
    /// Without the dot.
    pub extension: &'static str,
}

struct Com;

impl Com {
    fn new() -> Result<Self> {
        // SAFETY: balanced by Drop on the same thread.
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).ok()? };
        Ok(Self)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: made only after CoInitializeEx succeeded on this thread.
        unsafe { CoUninitialize() }
    }
}

/// COM must run on this thread.
fn prepare(save: &Save) -> Result<IFileSaveDialog> {
    let (kind, pattern) = (
        HSTRING::from(save.kind),
        HSTRING::from(format!("*.{}", save.extension)),
    );
    let types = [COMDLG_FILTERSPEC {
        pszName: PCWSTR(kind.as_ptr()),
        pszSpec: PCWSTR(pattern.as_ptr()),
    }];
    // SAFETY: every string outlives its call, and the dialog copies them.
    unsafe {
        let dialog: IFileSaveDialog =
            CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetFileTypes(&types)?;
        dialog.SetDefaultExtension(&HSTRING::from(save.extension))?;
        dialog.SetFileName(&HSTRING::from(&save.name))?;
        if let Some(title) = save.title {
            dialog.SetTitle(&HSTRING::from(title))?;
        }
        if let Some(folder) = &save.folder
            && let Ok(folder) =
                SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(&**folder), None)
        {
            dialog.SetFolder(&folder)?;
        }
        Ok(dialog)
    }
}

fn show(owner: HWND, save: &Save) -> Result<Option<PathBuf>> {
    let _com = Com::new()?;
    let dialog = prepare(save)?;
    // SAFETY: COM runs on this thread. The path is copied, then freed once.
    unsafe {
        match dialog.Show(Some(owner)) {
            Err(error) if error.code() == HRESULT::from_win32(ERROR_CANCELLED.0) => {
                return Ok(None);
            }
            shown => shown?,
        }
        let path = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let text = String::from_utf16_lossy(path.as_wide());
        CoTaskMemFree(Some(path.as_ptr().cast()));
        Ok(Some(text.into()))
    }
}

/// None when the user changed their mind. The dialog runs on a thread of its
/// own: the main one must go on serving the page.
pub async fn ask(
    window: &WebviewWindow,
    save: Save,
) -> std::result::Result<Option<PathBuf>, String> {
    let identity = &window.state::<Shell>().inner().identity;
    if identity.hooked(&format!("save-dialog {}", save.name)) {
        return Ok(identity.answered_path());
    }
    let owner = window.hwnd().map_err(|e| e.to_string())?.0 as usize;
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let _ = tx.send(show(HWND(owner as *mut _), &save));
    });
    let answer = rx.await.map_err(|_| "the dialog ended early")?;
    answer.map_err(|e| e.to_string())
}

pub fn open_folder(folder: &Path) -> std::result::Result<(), String> {
    std::fs::create_dir_all(folder).map_err(|e| e.to_string())?;
    let _com = Com::new().map_err(|e| e.to_string())?;
    // SAFETY: the strings outlive the call.
    let code = unsafe {
        ShellExecuteW(
            None,
            &HSTRING::from("open"),
            &HSTRING::from(folder),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    // Not a handle: values up to 32 are errors.
    if code.0 as usize > 32 {
        Ok(())
    } else {
        Err(windows_core::Error::from_thread().message())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::test_dir;

    /// Never shown.
    #[test]
    fn windows_accepts_the_dialogs_details() {
        let folder = test_dir("dialog");
        let _com = Com::new().expect("COM");
        for (title, folder) in [
            (Some("Title"), Some(folder.clone())),
            (None, None),
            // A folder that is gone only loses the suggestion.
            (None, Some(folder.join("gone"))),
        ] {
            let save = Save {
                title,
                name: "a-ğ.json.gz".into(),
                folder,
                kind: "Diagnostics",
                extension: "gz",
            };
            let dialog = prepare(&save).expect("dialog");
            // SAFETY: COM runs here; the text is copied, then freed once.
            unsafe {
                let name = dialog.GetFileName().expect("name");
                assert_eq!(String::from_utf16_lossy(name.as_wide()), "a-ğ.json.gz");
                CoTaskMemFree(Some(name.as_ptr().cast()));
            }
        }
        std::fs::remove_dir_all(folder).expect("cleanup");
    }
}
