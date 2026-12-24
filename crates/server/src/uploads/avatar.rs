//! handlers/avatar.go: the account avatar, banner and wallpaper, and the
//! server icon. Each upload goes through processUpload (the multipart rules
//! and the image pipeline), is written as `{16 hex}_{name}` in the flat
//! upload directory, and replaces the old file only once the row update has
//! worked.
use crate::logx::err_text;

use super::expressions::{busy, rate_limited};
use super::image::{self, ImageError};
use super::sniff::sanitize_filename;
use crate::auth::handlers::query_get;
use crate::goresp::{self, GoError, Sentinel, error_code, error_message};
use crate::users::profile::ProfilePatch;
use crate::web::{App, Ctx, HandlerFuture};
use axum::body::Body;
use axum::http::{Response, StatusCode};
use std::sync::Arc;

/// avatarMaxSize: 8 MiB.
const AVATAR_MAX_SIZE: i64 = 8 << 20;

#[derive(Clone, Copy, PartialEq, Eq)]
enum UploadKind {
    Avatar,
    Banner,
    Wallpaper,
    Icon,
}

/// uploadResult.
struct Uploaded {
    url: String,
    animated_url: Option<String>,
}

/// processUpload's error: ErrImageBusy, or one for pkg.Error.
enum UploadError {
    Busy,
    Go(GoError),
}

fn bad(text: &str) -> UploadError {
    UploadError::Go(GoError::new(Sentinel::BadRequest, text))
}

/// writeUploadError.
fn write_upload_error(err: &UploadError, request_id: &str) -> Response<Body> {
    match err {
        UploadError::Busy => busy(),
        UploadError::Go(e) => goresp::error(e, request_id),
    }
}

/// imagePipelineError.
fn pipeline_error(err: ImageError) -> UploadError {
    match err {
        ImageError::Busy => UploadError::Busy,
        ImageError::TooLarge(_)
        | ImageError::TooManyFrames(_)
        | ImageError::AnimatedWebP
        | ImageError::AnimatedTooLarge(_) => bad(&err.text()),
        ImageError::Invalid => bad("only image files are allowed (jpeg, png, gif, webp)"),
    }
}

/// SwapExtension: the name up to its last dot, then the new extension.
fn swap_extension(name: &str, ext: &str) -> String {
    match name.rfind('.') {
        Some(dot) => format!("{}{ext}", &name[..dot]),
        None => format!("{name}{ext}"),
    }
}

/// os.Remove: a file, or an empty directory.
async fn go_remove(path: &std::path::Path) {
    if tokio::fs::remove_file(path).await.is_err() {
        let _ = tokio::fs::remove_dir(path).await;
    }
}

/// deleteOldFile: filepath.Base of the URL (Windows rules: both
/// separators), joined to the upload directory, removed; errors ignored.
async fn delete_old_file(upload_dir: &str, file_url: Option<&str>) {
    let Some(url) = file_url.filter(|u| !u.is_empty()) else {
        return;
    };
    let is_sep = |c: char| c == '/' || c == '\\';
    let trimmed = url.trim_end_matches(is_sep);
    let base = if trimmed.is_empty() {
        // A path of separators only: Base is one separator, and
        // Join(dir, "\\") is the directory itself.
        go_remove(std::path::Path::new(upload_dir)).await;
        return;
    } else {
        trimmed.rsplit(is_sep).next().unwrap_or(trimmed)
    };
    if base == "." || base == "/" {
        return;
    }
    go_remove(&std::path::Path::new(upload_dir).join(base)).await;
}

/// writeUpload: `{16 hex}_{name}` in the upload directory.
async fn write_upload(upload_dir: &str, name: &str, data: &[u8]) -> Result<String, UploadError> {
    let mut raw = [0u8; 8];
    getrandom::fill(&mut raw).map_err(|e| {
        UploadError::Go(GoError::chain(
            Sentinel::Internal,
            format!("failed to generate random filename: {e}", e = err_text(&e)),
        ))
    })?;
    let hex: String = raw.iter().map(|b| format!("{b:02x}")).collect();
    let disk = format!("{hex}_{name}");
    let Some(dest) = super::safe_join(upload_dir, &disk) else {
        return Err(bad("invalid upload destination"));
    };
    crate::gofs::write_private(&dest, data).await.map_err(|e| {
        UploadError::Go(GoError::chain(
            Sentinel::Internal,
            format!("failed to save file: {e}", e = err_text(&e)),
        ))
    })?;
    Ok(format!("/api/uploads/{disk}"))
}

/// processUpload.
async fn process_upload(
    app: &App,
    ctx: &mut Ctx,
    kind: UploadKind,
) -> Result<Uploaded, UploadError> {
    let Ok(form) = super::multipart::parse_limited(ctx, AVATAR_MAX_SIZE).await else {
        return Err(bad("failed to parse multipart form"));
    };
    let Some(file) = form.file("file") else {
        return Err(bad("file field is required"));
    };
    if file.size() > AVATAR_MAX_SIZE {
        return Err(bad("file too large (max 8MB)"));
    }
    let data = file.data.clone();
    let (bytes, ext, animated) = match kind {
        UploadKind::Avatar => {
            let r = image::process_avatar(data).await.map_err(pipeline_error)?;
            (r.static_bytes, r.static_ext, r.animated)
        }
        UploadKind::Banner => {
            let r = image::process_banner(data).await.map_err(pipeline_error)?;
            (r.static_bytes, r.static_ext, r.animated)
        }
        UploadKind::Wallpaper | UploadKind::Icon => {
            let (b, ext) = image::resize_avatar_bytes(data)
                .await
                .map_err(pipeline_error)?;
            (b, ext, None)
        }
    };
    let name = match kind {
        UploadKind::Avatar => format!("avatar{ext}"),
        UploadKind::Banner => format!("banner{ext}"),
        _ => swap_extension(&sanitize_filename(&file.filename), ext),
    };
    let dir = &app.uploads.upload_dir;
    let url = write_upload(dir, &name, &bytes).await?;
    let mut out = Uploaded {
        url,
        animated_url: None,
    };
    if let Some(anim) = animated {
        let anim_name = if kind == UploadKind::Banner {
            "banner.gif"
        } else {
            "avatar.gif"
        };
        match write_upload(dir, anim_name, &anim).await {
            Ok(u) => out.animated_url = Some(u),
            Err(e) => {
                delete_old_file(dir, Some(&out.url)).await;
                return Err(e);
            }
        }
    }
    Ok(out)
}

/// profileAccountUser: the auth user, and the client's expected account.
fn profile_account_user(ctx: &Ctx) -> Result<String, Response<Body>> {
    let Some(user) = ctx.user.as_ref().filter(|u| !u.id.is_empty()) else {
        return Err(error_message(
            StatusCode::UNAUTHORIZED,
            "user not found in context",
        ));
    };
    let expected = query_get(ctx.request.uri().query(), "expected_user_id");
    if !expected.is_empty() && expected != user.id {
        return Err(error_code(
            StatusCode::CONFLICT,
            "profile account changed",
            "PROFILE_ACCOUNT_MISMATCH",
        ));
    }
    Ok(user.id.clone())
}

/// freshUser: the caller's row as it is now (the context copy may be up to
/// 30 s old).
async fn fresh_user(app: &App, id: &str) -> Result<crate::auth::user::User, GoError> {
    let mut conn = app
        .state
        .pool
        .acquire()
        .await
        .map_err(|e| GoError::chain(Sentinel::Internal, err_text(&e)))?;
    crate::auth::repo::user_by_id(&mut conn, id)
        .await
        .map_err(|e| {
            GoError::chain(
                Sentinel::Internal,
                format!("failed to get user: {e}", e = err_text(&e)),
            )
        })?
        .ok_or_else(|| GoError::bare(Sentinel::NotFound))
}

macro_rules! tri {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(res) => return res,
        }
    };
}

/// UploadUserAvatar and UploadUserBanner.
fn upload_profile_image(kind: UploadKind, app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let rid = ctx.request_id.clone();
        let user = tri!(profile_account_user(&ctx));
        if let Some(res) = rate_limited(&app, &user) {
            return res;
        }
        let fresh = match fresh_user(&app, &user).await {
            Ok(u) => u,
            Err(e) => return goresp::error(&e, &rid),
        };
        let res = match process_upload(&app, &mut ctx, kind).await {
            Ok(r) => r,
            Err(e) => return write_upload_error(&e, &rid),
        };
        let mut req = ProfilePatch::default();
        if kind == UploadKind::Avatar {
            req.avatar_url = Some(res.url.clone());
            req.avatar_animated_url = res.animated_url.clone();
        } else {
            req.banner_url = Some(res.url.clone());
            req.banner_animated_url = res.animated_url.clone();
        }
        let dir = &app.uploads.upload_dir;
        match app.users.update_profile(&user, req).await {
            Ok(member) => {
                let (old, old_animated) = if kind == UploadKind::Avatar {
                    (fresh.avatar_url, fresh.avatar_animated_url)
                } else {
                    (fresh.banner_url, fresh.banner_animated_url)
                };
                delete_old_file(dir, old.as_deref()).await;
                delete_old_file(dir, old_animated.as_deref()).await;
                goresp::success(StatusCode::OK, &member)
            }
            Err(e) => {
                delete_old_file(dir, Some(&res.url)).await;
                delete_old_file(dir, res.animated_url.as_deref()).await;
                goresp::error(&e, &rid)
            }
        }
    })
}

pub fn upload_user_avatar(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    upload_profile_image(UploadKind::Avatar, app, ctx)
}

pub fn upload_user_banner(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    upload_profile_image(UploadKind::Banner, app, ctx)
}

pub fn delete_user_banner(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let rid = ctx.request_id.clone();
        let user = tri!(profile_account_user(&ctx));
        if let Some(res) = rate_limited(&app, &user) {
            return res;
        }
        let fresh = match fresh_user(&app, &user).await {
            Ok(u) => u,
            Err(e) => return goresp::error(&e, &rid),
        };
        let req = ProfilePatch {
            clear_banner: true,
            ..ProfilePatch::default()
        };
        match app.users.update_profile(&user, req).await {
            Ok(member) => {
                let dir = &app.uploads.upload_dir;
                delete_old_file(dir, fresh.banner_url.as_deref()).await;
                delete_old_file(dir, fresh.banner_animated_url.as_deref()).await;
                goresp::success(StatusCode::OK, &member)
            }
            Err(e) => goresp::error(&e, &rid),
        }
    })
}

/// userRepo.UpdateWallpaper.
async fn update_wallpaper(app: &App, user: &str, url: Option<&str>) -> Result<(), GoError> {
    let wrap = |e: sqlx::Error| {
        GoError::chain(
            Sentinel::Internal,
            format!("failed to update wallpaper: {e}", e = err_text(&e)),
        )
    };
    let mut conn = app.state.pool.acquire().await.map_err(wrap)?;
    sqlx::query("UPDATE users SET wallpaper_url = $1 WHERE id = $2")
        .bind(url)
        .bind(user)
        .execute(&mut *conn)
        .await
        .map_err(wrap)?;
    Ok(())
}

pub fn upload_user_wallpaper(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let rid = ctx.request_id.clone();
        let Some(user) = ctx.user.clone() else {
            return error_message(StatusCode::UNAUTHORIZED, "user not found in context");
        };
        if let Some(res) = rate_limited(&app, &user.id) {
            return res;
        }
        let res = match process_upload(&app, &mut ctx, UploadKind::Wallpaper).await {
            Ok(r) => r,
            Err(e) => return write_upload_error(&e, &rid),
        };
        delete_old_file(&app.uploads.upload_dir, user.wallpaper_url.as_deref()).await;
        if let Err(e) = update_wallpaper(&app, &user.id, Some(&res.url)).await {
            return goresp::error(&e, &rid);
        }
        let data = goresp::Obj::new().str("wallpaper_url", &res.url).finish();
        goresp::success(StatusCode::OK, &data)
    })
}

pub fn delete_user_wallpaper(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let Some(user) = ctx.user.clone() else {
            return error_message(StatusCode::UNAUTHORIZED, "user not found in context");
        };
        delete_old_file(&app.uploads.upload_dir, user.wallpaper_url.as_deref()).await;
        if let Err(e) = update_wallpaper(&app, &user.id, None).await {
            return goresp::error(&e, &ctx.request_id);
        }
        let mut res = Response::new(Body::empty());
        *res.status_mut() = StatusCode::NO_CONTENT;
        res
    })
}

/// serverRepo.GetByID as the server service returns it.
async fn get_server(
    conn: &mut sqlx::PgConnection,
    id: &str,
) -> Result<crate::servers::repo::Server, GoError> {
    crate::servers::repo::server_by_id(conn, id)
        .await
        .map_err(|e| {
            GoError::chain(
                Sentinel::Internal,
                format!("failed to get server: {e}", e = err_text(&e)),
            )
        })?
        .ok_or_else(|| GoError::bare(Sentinel::NotFound))
}

/// ServerService.UpdateIcon: the server JSON after the update.
async fn update_icon(
    conn: &mut sqlx::PgConnection,
    server_id: &str,
    icon_url: &str,
) -> Result<String, GoError> {
    let mut row = get_server(conn, server_id).await?;
    row.icon_url = Some(icon_url.to_string());
    let done = sqlx::query(
        "UPDATE servers SET name = $1, icon_url = $2, invite_required = $3, e2ee_enabled = $4, \
         livekit_instance_id = $5, afk_timeout_minutes = $6, is_community = $7 WHERE id = $8",
    )
    .bind(&row.name)
    .bind(&row.icon_url)
    .bind(i64::from(row.invite_required))
    .bind(i64::from(row.e2ee_enabled))
    .bind(&row.livekit_instance_id)
    .bind(row.afk_timeout_minutes)
    .bind(i32::from(row.is_community))
    .bind(&row.id)
    .execute(&mut *conn)
    .await
    .map_err(|e| {
        GoError::chain(
            Sentinel::Internal,
            format!(
                "failed to update server icon: failed to update server: {e}",
                e = err_text(&e)
            ),
        )
    })?;
    if done.rows_affected() == 0 {
        return Err(GoError::chain(
            Sentinel::NotFound,
            "failed to update server icon: not found",
        ));
    }
    let json = row.to_json();
    let data = json.clone();
    crate::hub::Hub.to_server(server_id, "server_update", || data);
    Ok(json)
}

pub fn upload_server_icon(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let rid = ctx.request_id.clone();
        let server = ctx.server_id.clone();
        if server.is_empty() {
            return error_message(StatusCode::BAD_REQUEST, "server context required");
        }
        if let Some(user) = &ctx.user
            && let Some(res) = rate_limited(&app, &user.id)
        {
            return res;
        }
        let res = match process_upload(&app, &mut ctx, UploadKind::Icon).await {
            Ok(r) => r,
            Err(e) => return write_upload_error(&e, &rid),
        };
        let mut conn = match app.state.pool.acquire().await {
            Ok(c) => c,
            Err(e) => {
                return goresp::error(&GoError::chain(Sentinel::Internal, err_text(&e)), &rid);
            }
        };
        let current = match get_server(&mut conn, &server).await {
            Ok(s) => s,
            Err(e) => return goresp::error(&e, &rid),
        };
        delete_old_file(&app.uploads.upload_dir, current.icon_url.as_deref()).await;
        match update_icon(&mut conn, &server, &res.url).await {
            Ok(json) => goresp::success(StatusCode::OK, &json),
            Err(e) => goresp::error(&e, &rid),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swaps_extensions() {
        assert_eq!(swap_extension("a.b.png", ".jpg"), "a.b.jpg");
        assert_eq!(swap_extension("noext", ".png"), "noext.png");
        assert_eq!(swap_extension(".hidden", ".png"), ".png");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_avatar_is_its_owners_file_only() {
        let dir = std::env::temp_dir().join(format!("hichat-avatar-mode-{}", std::process::id()));
        let base = dir.to_string_lossy().into_owned();
        crate::gofs::mkdir_all(&dir, 0o750).unwrap();
        assert_eq!(crate::gofs::mode_of(&dir), 0o750);
        let url = write_upload(&base, "a.png", b"png")
            .await
            .unwrap_or_else(|_| panic!("write"));
        let name = url.strip_prefix("/api/uploads/").unwrap();
        assert_eq!(crate::gofs::mode_of(&dir.join(name)), 0o600);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn deletes_by_base_name() {
        let dir = std::env::temp_dir().join(format!("hichat-avatar-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let base = dir.to_string_lossy().into_owned();
        std::fs::write(dir.join("x_a.png"), b"1").unwrap();
        std::fs::write(dir.join("y_b.png"), b"1").unwrap();
        delete_old_file(&base, Some("/api/uploads/x_a.png")).await;
        delete_old_file(&base, Some("C:\\other\\y_b.png/")).await;
        delete_old_file(&base, Some(".")).await;
        delete_old_file(&base, None).await;
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        let _ = std::fs::remove_dir(&dir);
    }
}
