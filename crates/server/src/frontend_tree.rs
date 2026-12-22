//! Which files of a client build directory `//go:embed all:dist` puts in
//! the Go binary (cmd/go load.resolveEmbed, Go 1.27).
//!
//! This file is compiled twice and uses the standard library only: by the
//! crate (frontend.rs reads `HICHAT_FRONTEND_DIR` through it at startup) and
//! by build.rs (which embeds `HICHAT_EMBED_FRONTEND_DIR` through it at
//! compile time). One walk, so a directory gives the same set of files
//! whichever way it reaches the server.
//!
//! What `all:dist` leaves out:
//! - anything that is not a regular file (a symlink, a device);
//! - directories named `.git`, `.hg`, `.svn` or `.bzr`, and directories
//!   whose name module.CheckFilePath refuses;
//! - directories holding a `go.mod` (a nested module);
//! - files whose name is refused and that are hidden (`.x`, `_x`).
//!
//! A file with a refused name that is not hidden stops the Go build
//! ("cannot embed file ...: invalid name"). It is reported in `refused`:
//! build.rs stops the build on it as Go does, the startup loader leaves the
//! file out and logs it.
//!
//! A directory with nothing embeddable in it does not exist in the result:
//! only files are listed, and a directory exists through the files below it.

use std::path::{Path, PathBuf};

/// The files `all:<root>` embeds.
pub struct Walked {
    /// Slash-separated name relative to the root, and where the file is.
    /// Sorted by name (byte order).
    pub files: Vec<(String, PathBuf)>,
    /// Names the Go build would have stopped on, sorted.
    pub refused: Vec<String>,
}

/// module.CheckFilePath for one path element, then isBadEmbedName's own
/// names. unicode.IsLetter is approximated by `char::is_alphabetic`, which
/// also takes letter-like marks and numerals (no client build has them).
pub fn is_bad_embed_name(name: &str) -> bool {
    if name.is_empty() || name.bytes().all(|b| b == b'.') || name.ends_with('.') {
        return true;
    }
    let ok = |c: char| {
        if c.is_ascii() {
            c.is_ascii_alphanumeric() || "!#$%&()+,-.=@[]^_{}~ ".contains(c)
        } else {
            c.is_alphabetic()
        }
    };
    if !name.chars().all(ok) {
        return true;
    }
    let short = name.split('.').next().unwrap_or(name);
    const BAD_WINDOWS: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    if BAD_WINDOWS.iter().any(|b| b.eq_ignore_ascii_case(short)) {
        return true;
    }
    matches!(name, ".bzr" | ".hg" | ".git" | ".svn")
}

/// The walk `//go:embed all:<root>` does.
pub fn walk(root: &Path) -> std::io::Result<Walked> {
    let mut walked = Walked {
        files: Vec::new(),
        refused: Vec::new(),
    };
    walk_dir(root, "", &mut walked)?;
    walked
        .files
        .sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    walked.refused.sort();
    Ok(walked)
}

/// `rel` is the directory's name relative to the root, with a trailing
/// slash unless it is the root itself.
fn walk_dir(dir: &Path, rel: &str, walked: &mut Walked) -> std::io::Result<()> {
    for item in std::fs::read_dir(dir)? {
        let item = item?;
        let kind = item.file_type()?;
        let Ok(name) = item.file_name().into_string() else {
            // Not UTF-8: CheckFilePath refuses it.
            walked
                .refused
                .push(format!("{rel}{}", item.file_name().to_string_lossy()));
            continue;
        };
        let child = format!("{rel}{name}");
        if is_bad_embed_name(&name) {
            // Go skips such a directory and fails the build on such a
            // file, unless the file is hidden, which it skips too.
            if !kind.is_dir() && !name.starts_with(['.', '_']) {
                walked.refused.push(child);
            }
            continue;
        }
        if kind.is_dir() {
            // A nested module is not part of the package.
            if std::fs::metadata(item.path().join("go.mod")).is_ok() {
                continue;
            }
            walk_dir(&item.path(), &format!("{child}/"), walked)?;
        } else if kind.is_file() {
            walked.files.push((child, item.path()));
        }
        // Anything else (a symlink, a device) is not embedded.
    }
    Ok(())
}
