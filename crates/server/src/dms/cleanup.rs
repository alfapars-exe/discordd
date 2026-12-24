//! services/dm_upload_cleanup.go: staged DM uploads ("dmstage_<16 hex>_…")
//! that no attachment references are removed a day after they were written.
//! Runs at startup and then hourly, 30 seconds at most per run.
use crate::logx::err_text;

use super::repo;
use sqlx::PgPool;
use std::time::{Duration, SystemTime};

/// dmStageName: `^dmstage_[a-f0-9]{16}_`.
fn staged_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("dmstage_") else {
        return false;
    };
    let b = rest.as_bytes();
    b.len() > 16
        && b[..16]
            .iter()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(c))
        && b[16] == b'_'
}

pub fn start(pool: PgPool, upload_dir: String) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(3600));
        loop {
            ticker.tick().await;
            let before = SystemTime::now() - Duration::from_secs(24 * 3600);
            let run = cleanup(&pool, &upload_dir, before);
            match tokio::time::timeout(Duration::from_secs(30), run).await {
                Ok(Ok(())) => {}
                Ok(Err(_)) | Err(_) => {
                    eprintln!("ERROR service.dm DM staging cleanup failed");
                    crate::logx::Rec::error("service.dm", "DM staging cleanup failed").forward();
                }
            }
        }
    })
}

async fn cleanup(pool: &PgPool, dir: &str, before: SystemTime) -> Result<(), String> {
    let mut entries = match tokio::fs::read_dir(dir).await {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(err_text(&e)),
    };
    while let Some(entry) = entries.next_entry().await.map_err(|e| err_text(&e))? {
        let name = entry.file_name().to_string_lossy().into_owned();
        let kind = entry.file_type().await.map_err(|e| err_text(&e))?;
        if !staged_name(&name) || kind.is_dir() || kind.is_symlink() {
            continue;
        }
        let modified = entry
            .metadata()
            .await
            .and_then(|m| m.modified())
            .map_err(|e| err_text(&e))?;
        if modified >= before {
            continue;
        }
        let url = format!("/api/uploads/{name}");
        let mut conn = pool.acquire().await.map_err(|e| err_text(&e))?;
        if repo::attachment_exists(&mut conn, &url)
            .await
            .map_err(|e| err_text(&e))?
        {
            continue;
        }
        // discardUnreferenced: re-check, then remove the file.
        if let Ok(false) = repo::attachment_exists(&mut conn, &url).await
            && let Some(path) = crate::uploads::safe_join(dir, &name)
        {
            let _ = tokio::fs::remove_file(path).await;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn staged_names() {
        assert!(staged_name("dmstage_0123456789abcdef_x.png"));
        assert!(staged_name("dmstage_0123456789abcdef_"));
        assert!(!staged_name("dmstage_0123456789ABCDEF_x"));
        assert!(!staged_name("dmstage_0123456789abcde_x"));
        assert!(!staged_name("upload_0123456789abcdef_x"));
    }
}
