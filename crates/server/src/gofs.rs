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

/// `mkdir_all` on the blocking pool, for request handlers: on a slow or hung
/// volume the call must not hold a worker of the async runtime.
pub(crate) async fn mkdir_all_async(path: &Path, mode: u32) -> io::Result<()> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || mkdir_all(&path, mode))
        .await
        .map_err(io::Error::other)?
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

#[cfg(test)]
mod tests {
    use super::*;

    /// With the blocking pool's only thread taken, the directory is not made
    /// and the caller waits: the call runs there, not on the runtime's
    /// worker.
    #[test]
    fn a_handlers_mkdir_runs_on_the_blocking_pool() {
        let dir = std::env::temp_dir().join(format!("hichat-gofs-pool-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .build()
            .expect("runtime");
        runtime.block_on(async {
            let (release, held) = std::sync::mpsc::channel::<()>();
            let holder = tokio::task::spawn_blocking(move || held.recv());
            let path = dir.join("a");
            let mut made = std::pin::pin!(mkdir_all_async(&path, 0o750));
            let first =
                std::future::poll_fn(|cx| std::task::Poll::Ready(made.as_mut().poll(cx))).await;
            assert!(first.is_pending());
            assert!(!dir.exists());
            release.send(()).expect("release");
            holder.await.expect("holder").expect("released");
            made.await.expect("mkdir");
            assert!(path.is_dir());
            #[cfg(unix)]
            assert_eq!(mode_of(&path), 0o750);
        });
        std::fs::remove_dir_all(&dir).expect("clean");
    }

    /// The upload handlers that make their directory per request use the
    /// form above, not the blocking `mkdir_all`.
    #[test]
    fn upload_handlers_do_not_make_directories_on_the_worker() {
        for (name, source) in [
            ("admin/badge_icon.rs", include_str!("admin/badge_icon.rs")),
            ("media/entrance.rs", include_str!("media/entrance.rs")),
            (
                "uploads/expressions.rs",
                include_str!("uploads/expressions.rs"),
            ),
        ] {
            assert!(!source.contains("gofs::mkdir_all("), "{name}");
            assert!(source.contains("gofs::mkdir_all_async("), "{name}");
        }
    }

    #[cfg(unix)]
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
