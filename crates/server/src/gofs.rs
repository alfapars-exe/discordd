//! The permission bits Go gives the files and directories it makes. They
//! matter on Unix only (Go ignores all but the write bit on Windows), where
//! Rust's std defaults are 0777 and 0666 less the umask: an upload tree and
//! export archives any local account could read.
//!
//! What Go makes with os.Create (0666) is made with std's defaults here
//! too: message, group, soundboard, entrance, report and feedback uploads
//! (services/upload_service.go:97, group_dm_upload_service.go:51,
//! upload_file_writer.go:22).

use std::fs::{DirBuilder, OpenOptions};
use std::io::{self, Write as _};
use std::path::Path;

/// os.MkdirAll(path, mode): every directory it has to make gets `mode`
/// (less the umask); one that exists is left as it is.
pub(crate) fn mkdir_all(path: &Path, mode: u32) -> io::Result<()> {
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, mode);
    #[cfg(not(unix))]
    let _ = mode;
    builder.create(path)
}

/// Options for writing a file only its owner may read (0600), as
/// os.CreateTemp makes them. The caller adds create or create_new.
pub(crate) fn private_file() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
}

/// os.WriteFile(path, data, 0o600), on the blocking pool.
pub(crate) async fn write_private(path: &Path, data: &[u8]) -> io::Result<()> {
    let (path, data) = (path.to_path_buf(), data.to_vec());
    tokio::task::spawn_blocking(move || {
        private_file()
            .create(true)
            .truncate(true)
            .open(path)?
            .write_all(&data)
    })
    .await
    .map_err(io::Error::other)?
}

/// The permission bits of `path`, for tests.
#[cfg(all(test, unix))]
pub(crate) fn mode_of(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path).expect("stat").permissions().mode() & 0o777
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn modes_are_gos() {
        let base = std::env::temp_dir().join(format!("hichat-gofs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        mkdir_all(&base.join("a").join("b"), 0o700).expect("mkdir");
        // Every directory made, not only the last.
        assert_eq!(mode_of(&base), 0o700);
        assert_eq!(mode_of(&base.join("a")), 0o700);
        assert_eq!(mode_of(&base.join("a").join("b")), 0o700);
        // One that exists keeps its mode.
        mkdir_all(&base.join("a"), 0o750).expect("again");
        assert_eq!(mode_of(&base.join("a")), 0o700);
        let file = base.join("f");
        write_private(&file, b"longer").await.expect("write");
        write_private(&file, b"x").await.expect("rewrite");
        assert_eq!(mode_of(&file), 0o600);
        assert_eq!(std::fs::read(&file).expect("read"), b"x");
        std::fs::remove_dir_all(&base).expect("clean");
    }
}
