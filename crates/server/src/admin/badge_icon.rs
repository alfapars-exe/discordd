//! Badge.UploadBadgeIcon (handlers/badge.go): a platform admin's badge
//! image, stored as sent under uploads/badges with a random name. The type
//! is sniffed from the bytes (PNG, JPEG, GIF or WEBP); the file is written
//! to a temporary name and renamed into place.

use crate::goresp::{self, Obj, error_message};
use crate::uploads::multipart::parse_limited;
use crate::uploads::sniff::detect_content_type;
use crate::web::{App, Ctx, HandlerFuture};
use axum::http::StatusCode;
use std::sync::Arc;
use tokio::io::AsyncWriteExt;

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
        if let Err(e) = tokio::fs::create_dir_all(&dir).await {
            return server_error(&ctx, "failed to create badges directory", e);
        }
        let dest = dir.join(&filename);
        let tmp = dir.join(format!(".upload-{}", random_hex(8)));
        let written = async {
            let mut f = tokio::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp)
                .await?;
            f.write_all(&file.data).await?;
            f.sync_all().await
        }
        .await;
        if let Err(e) = written {
            let _ = tokio::fs::remove_file(&tmp).await;
            return server_error(&ctx, "failed to write icon", e);
        }
        if let Err(e) = tokio::fs::rename(&tmp, &dest).await {
            let _ = tokio::fs::remove_file(&tmp).await;
            return server_error(&ctx, "failed to publish icon", e);
        }
        let url = format!("/api/uploads/badges/{filename}");
        goresp::success(StatusCode::CREATED, &Obj::new().str("url", &url).finish())
    })
}
