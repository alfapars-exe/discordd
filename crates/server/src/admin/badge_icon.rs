//! Badge.UploadBadgeIcon (handlers/badge.go): a platform admin's badge
//! image, stored as sent under uploads/badges with a random name. The type
//! is sniffed from the bytes (PNG, JPEG, GIF or WEBP); the file is written
//! to a temporary name and renamed into place.

use crate::goresp::{self, Obj, error_message};
use crate::uploads::expressions::{PublishStep, publish_atomic};
use crate::uploads::multipart::parse_limited;
use crate::uploads::sniff::detect_content_type;
use crate::web::{App, Ctx, HandlerFuture};
use axum::http::StatusCode;
use std::sync::Arc;

/// badgeIconMaxSize.
const MAX_SIZE: i64 = 2 << 20;

/// mimeToExt.
fn mime_to_ext(mime: &str) -> &'static str {
    if mime.contains("png") {
        ".png"
    } else if mime.contains("jpeg") {
        ".jpg"
    } else if mime.contains("gif") {
        ".gif"
    } else if mime.contains("webp") {
        ".webp"
    } else {
        ".png"
    }
}

fn random_hex(n: usize) -> String {
    let mut b = vec![0u8; n];
    getrandom::fill(&mut b).expect("random");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn server_error(ctx: &Ctx, msg: &str, e: impl std::fmt::Display) -> axum::response::Response {
    eprintln!(
        "ERROR handler.badge {msg}: {e} request_id={}",
        ctx.request_id
    );
    crate::logx::diagnostic_error(500, "HTTP_INTERNAL", "internal", &e.to_string());
    // pkg.ErrorCtx with a 5xx: the caller's message, code INTERNAL.
    goresp::write_error(
        StatusCode::INTERNAL_SERVER_ERROR,
        msg,
        "INTERNAL",
        &ctx.request_id,
    )
}

/// POST /api/badges/icon.
pub fn upload_badge_icon(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let Ok(form) = parse_limited(&mut ctx, MAX_SIZE).await else {
            return error_message(StatusCode::BAD_REQUEST, "failed to parse multipart form");
        };
        let Some(file) = form.file("icon") else {
            return error_message(StatusCode::BAD_REQUEST, "icon file is required");
        };
        let sniffed = detect_content_type(&file.data);
        if !matches!(
            sniffed,
            "image/jpeg" | "image/png" | "image/gif" | "image/webp"
        ) {
            return error_message(
                StatusCode::BAD_REQUEST,
                "only PNG, JPEG, GIF, and WEBP are allowed",
            );
        }
        let filename = format!("badge_{}{}", random_hex(8), mime_to_ext(sniffed));
        let dir = std::path::Path::new(&app.uploads.upload_dir).join("badges");
        if let Err(e) = crate::gofs::mkdir_all_async(&dir, 0o750).await {
            return server_error(&ctx, "failed to create badges directory", e);
        }
        if let Err((msg, e)) = store_icon(&dir, &filename, file.data.clone()).await {
            return server_error(&ctx, msg, e);
        }
        let url = format!("/api/uploads/badges/{filename}");
        goresp::success(StatusCode::CREATED, &Obj::new().str("url", &url).finish())
    })
}

/// Go's text for each step of the icon write that can fail: os.CreateTemp,
/// io.Copy and os.Rename.
fn step_text(step: PublishStep) -> &'static str {
    match step {
        PublishStep::Create => "failed to save icon",
        PublishStep::Write => "failed to write icon",
        PublishStep::Rename => "failed to publish icon",
    }
}

/// The icon's temp file (`.upload-*` in the badges directory), written,
/// synced and renamed to `filename` as one blocking unit. A failed step
/// comes back with its text and leaves no temp file, as Go's deferred
/// os.Remove does.
async fn store_icon(
    dir: &std::path::Path,
    filename: &str,
    data: Vec<u8>,
) -> Result<(), (&'static str, std::io::Error)> {
    let dest = dir.join(filename);
    let tmp = dir.join(format!(".upload-{}", random_hex(8)));
    publish_atomic(tmp, dest, data, true)
        .await
        .map_err(|(step, e)| (step_text(step), e))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(dir: &std::path::Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn each_failed_step_has_its_text() {
        assert_eq!(step_text(PublishStep::Create), "failed to save icon");
        assert_eq!(step_text(PublishStep::Write), "failed to write icon");
        assert_eq!(step_text(PublishStep::Rename), "failed to publish icon");
    }

    #[tokio::test]
    async fn icon_write_failures_are_reported_and_leave_no_temp_file() {
        let dir = std::env::temp_dir().join(format!("hichat-badge-{}", random_hex(8)));
        std::fs::create_dir_all(&dir).unwrap();

        store_icon(&dir, "badge_a.png", b"png".to_vec())
            .await
            .unwrap();
        assert_eq!(names(&dir), ["badge_a.png"]);
        assert_eq!(std::fs::read(dir.join("badge_a.png")).unwrap(), b"png");

        // The badges directory is gone: the temp file cannot be created.
        let missing = dir.join("gone");
        let (msg, e) = store_icon(&missing, "badge_b.png", b"png".to_vec())
            .await
            .unwrap_err();
        assert_eq!(msg, "failed to save icon");
        assert_eq!(e.kind(), std::io::ErrorKind::NotFound);
        assert!(!missing.exists());

        // The rename fails (the name is a directory that is not empty): the
        // error is reported and the temp file is removed.
        std::fs::create_dir_all(dir.join("badge_c.png").join("x")).unwrap();
        let (msg, _) = store_icon(&dir, "badge_c.png", b"png".to_vec())
            .await
            .unwrap_err();
        assert_eq!(msg, "failed to publish icon");
        assert_eq!(names(&dir), ["badge_a.png", "badge_c.png"]);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
