//! handlers/data_export.go.

use super::CreateError;
use crate::goresp::{self, GoError, Sentinel};
use crate::web::{App, Ctx, HandlerFuture};
use axum::body::Body;
use axum::http::{HeaderValue, Response, StatusCode, header};
use std::io::Read;
use std::sync::Arc;

fn no_store(mut res: Response<Body>) -> Response<Body> {
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

fn fail(e: CreateError, ctx: &Ctx) -> Response<Body> {
    match e {
        CreateError::Go(g) => goresp::error(&g, &ctx.request_id),
        CreateError::Internal(msg) => {
            eprintln!("ERROR server error status=500 err={msg}");
            crate::logx::diagnostic_error(500, "HTTP_INTERNAL", "internal", &msg);
            goresp::error(&GoError::bare(Sentinel::Internal), &ctx.request_id)
        }
    }
}

/// DataExport.Create.
pub fn create(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        if let Err(res) = crate::auth::handlers::session_actor(&ctx) {
            return no_store(res);
        }
        let Some(user) = ctx.user.as_ref() else {
            return no_store(goresp::error(
                &GoError::bare(Sentinel::Unauthorized),
                &ctx.request_id,
            ));
        };
        no_store(match app.exports.create(user).await {
            Ok(job) => goresp::success(StatusCode::CREATED, &job),
            Err(e) => fail(e, &ctx),
        })
    })
}

/// DataExport.Get.
pub fn get(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match crate::auth::handlers::session_actor(&ctx) {
            Ok(u) => u,
            Err(res) => return no_store(res),
        };
        let id = ctx.path_value("id").to_string();
        no_store(match app.exports.get(&user, &id).await {
            Ok(job) => goresp::success(StatusCode::OK, &job),
            Err(e) => fail(e, &ctx),
        })
    })
}

fn attachment(res: &mut Response<Body>, content_type: &'static str, name: String) {
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{name}\"")) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
}

/// DataExport.Download.
pub fn download(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match crate::auth::handlers::session_actor(&ctx) {
            Ok(u) => u,
            Err(res) => return no_store(res),
        };
        let id = ctx.path_value("id").to_string();
        match app.exports.download(&user, &id).await {
            Ok(payload) => {
                let mut res = Response::new(Body::from(payload));
                attachment(
                    &mut res,
                    "application/json; charset=utf-8",
                    format!("hichat-data-{}.json", &id[..12.min(id.len())]),
                );
                no_store(res)
            }
            Err(e) => no_store(fail(e, &ctx)),
        }
    })
}

/// DataExport.DownloadAttachments: the archive a Go instance built.
pub fn download_attachments(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match crate::auth::handlers::session_actor(&ctx) {
            Ok(u) => u,
            Err(res) => return no_store(res),
        };
        let id = ctx.path_value("id").to_string();
        let path = match app.exports.attachments(&user, &id).await {
            Ok(p) => p,
            Err(e) => return no_store(fail(e, &ctx)),
        };
        let opened = match tokio::fs::File::open(&path).await {
            Ok(f) => f.metadata().await.map(|m| (f, m)),
            Err(e) => Err(e),
        };
        let file = match opened {
            Ok((f, m)) if m.is_file() => (f.into_std().await, m.len()),
            _ => {
                return no_store(goresp::error(
                    &GoError::bare(Sentinel::NotFound),
                    &ctx.request_id,
                ));
            }
        };
        let (file, size) = file;
        // Go copies the archive to a HEAD request too; hyper never reads
        // the stream for one.
        if ctx.request.method() == "HEAD" {
            crate::logx::handler_wrote(size as usize);
        }
        let stream = futures_util::stream::unfold(Some(file), |state| async move {
            let mut f = state?;
            let read = tokio::task::spawn_blocking(move || {
                let mut buf = vec![0u8; 64 << 10];
                let n = f.read(&mut buf)?;
                buf.truncate(n);
                Ok::<_, std::io::Error>((f, buf))
            })
            .await;
            match read {
                Ok(Ok((_, buf))) if buf.is_empty() => None,
                Ok(Ok((f, buf))) => Some((
                    Ok::<_, std::io::Error>(axum::body::Bytes::from(buf)),
                    Some(f),
                )),
                Ok(Err(e)) => Some((Err(e), None)),
                Err(e) => Some((Err(std::io::Error::other(e)), None)),
            }
        });
        let mut res = Response::new(Body::from_stream(stream));
        attachment(
            &mut res,
            "application/zip",
            format!("hichat-data-{}-attachments.zip", &id[..12.min(id.len())]),
        );
        if let Ok(v) = HeaderValue::from_str(&size.to_string()) {
            res.headers_mut().insert(header::CONTENT_LENGTH, v);
        }
        no_store(res)
    })
}
