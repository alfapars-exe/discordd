//! Which programs run, and from which file. Nothing here opens a process with
//! more than PROCESS_QUERY_LIMITED_INFORMATION, which gives its name, times
//! and exit code but no access to its memory.
use windows::Win32::Foundation::{ERROR_INVALID_PARAMETER, ERROR_NO_MORE_FILES, STILL_ACTIVE};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    GetExitCodeProcess, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows_core::{HRESULT, Owned, PWSTR, Result};

/// The longest path Windows gives.
const MAX_PATH_UNITS: usize = 32_768;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Process {
    /// File name, in lower case.
    pub name: String,
    /// None when Windows does not let us see it.
    pub path: Option<String>,
}

/// The program file of a running process.
pub fn image_path(pid: u32) -> Result<String> {
    let mut path = vec![0_u16; MAX_PATH_UNITS];
    let mut length = u32::try_from(path.len()).unwrap_or(0);
    let mut code = 0;
    // SAFETY: the handle is closed by its owner; `length` says how much
    // `path` holds.
    unsafe {
        let process = Owned::new(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)?);
        QueryFullProcessImageNameW(
            *process,
            PROCESS_NAME_WIN32,
            PWSTR(path.as_mut_ptr()),
            &mut length,
        )?;
        GetExitCodeProcess(*process, &mut code)?;
    }
    if code != STILL_ACTIVE.0.cast_unsigned() {
        return Err(ended());
    }
    String::from_utf16(&path[..length as usize]).map_err(|_| ended())
}

fn ended() -> windows_core::Error {
    HRESULT::from(ERROR_INVALID_PARAMETER).into()
}

/// The running programs with one of these file names, given in lower case.
/// Names come from Windows' own list; only the matches are opened.
pub fn running(names: &[String]) -> Result<Vec<Process>> {
    let mut found = Vec::new();
    if names.is_empty() {
        return Ok(found);
    }
    let mut entry = PROCESSENTRY32W {
        dwSize: u32::try_from(size_of::<PROCESSENTRY32W>()).unwrap_or(0),
        ..Default::default()
    };
    // SAFETY: `entry` has its size set; the snapshot is closed by its owner.
    unsafe {
        let list = Owned::new(CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)?);
        let mut next = Process32FirstW(*list, &mut entry);
        while next.is_ok() {
            let units = entry.szExeFile;
            let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
            let name = String::from_utf16_lossy(&units[..end]).to_lowercase();
            if names.contains(&name) {
                match image_path(entry.th32ProcessID) {
                    Ok(path) => found.push(Process {
                        name,
                        path: Some(path),
                    }),
                    // Ended since the list was made.
                    Err(error) if error.code() == ERROR_INVALID_PARAMETER.into() => {}
                    Err(_) => found.push(Process { name, path: None }),
                }
            }
            next = Process32NextW(*list, &mut entry);
        }
        match next {
            Err(error) if error.code() != ERROR_NO_MORE_FILES.into() => Err(error),
            _ => Ok(found),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_program_is_found_by_name_and_no_other_is_opened() {
        let own = std::env::current_exe().expect("exe");
        let name = own
            .file_name()
            .expect("name")
            .to_string_lossy()
            .to_lowercase();
        let found = running(std::slice::from_ref(&name)).expect("scan");
        assert!(found.iter().all(|p| p.name == name));
        let path = own.to_string_lossy().to_lowercase();
        assert!(
            found
                .iter()
                .any(|p| p.path.as_ref().is_some_and(|p| p.to_lowercase() == path))
        );
        assert_eq!(running(&[]).expect("none"), []);
        assert_eq!(running(&["no-such-game.exe".into()]).expect("none"), []);
        // 0 is the idle process, which cannot be opened.
        assert!(image_path(0).is_err());
    }
}
