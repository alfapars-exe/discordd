//! voice_state_fanout.go: voice_state_update and screen_share_viewer_update
//! events go, in order, to the server's online members who can view the
//! channel. One queue of 256; a full queue drops the event.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use tokio::sync::mpsc;

pub struct Item {
    server: String,
    channel: String,
    op: &'static str,
    data: String,
    revision: u64,
}

static QUEUE: OnceLock<mpsc::Sender<Item>> = OnceLock::new();
/// voiceStateFanout.stopping: submit refuses from here on.
static STOPPING: AtomicBool = AtomicBool::new(false);
static WORKER: Mutex<Option<tokio::task::JoinHandle<()>>> = Mutex::new(None);

/// voiceStateFanout.shutdown: no further events are taken, what is queued
/// is dropped, the delivery in flight is cancelled and the worker is waited
/// for. Later calls return once it has ended.
pub async fn shutdown() {
    STOPPING.store(true, Ordering::SeqCst);
    let worker = WORKER.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(worker) = worker {
        worker.abort();
        let _ = worker.await;
    }
}

const QUEUE_LIMIT: usize = 256;
const MAX_ONLINE: usize = 4096;
const BATCH: usize = 16;

/// voiceStateFanout.submit, with the epoch and revision already chosen.
pub fn submit(server: &str, channel: &str, op: &'static str, data: String, revision: u64) {
    if server.is_empty() {
        return;
    }
    if channel.is_empty() {
        crate::logx::Rec::warn("voice", "voice state fanout rejected event without channel")
            .str("server_id", server)
            .str("op", op)
            .log();
        return;
    }
    let Some(tx) = QUEUE.get() else { return };
    // submit after shutdown: `if f.stopping { return }`, without a line.
    if STOPPING.load(Ordering::SeqCst) {
        return;
    }
    if tx
        .try_send(Item {
            server: server.to_string(),
            channel: channel.to_string(),
            op,
            data,
            revision,
        })
        .is_err()
    {
        eprintln!(
            "WARN service.voice voice state fanout queue full; event dropped server_id={server} channel_id={channel} op={op}"
        );
        crate::logx::Rec::warn("voice", "voice state fanout queue full; event dropped")
            .str("server_id", server)
            .str("channel_id", channel)
            .str("op", op)
            .forward();
    }
}

/// Starts the delivery worker.
pub fn start(pool: sqlx::PgPool) {
    let (tx, mut rx) = mpsc::channel::<Item>(QUEUE_LIMIT);
    if QUEUE.set(tx).is_err() {
        return;
    }
    let worker = tokio::spawn(async move {
        while let Some(first) = rx.recv().await {
            let mut batch = vec![first];
            while batch.len() < BATCH {
                match rx.try_recv() {
                    Ok(item) => batch.push(item),
                    Err(_) => break,
                }
            }
            // Runs of one server, then runs of one channel, as Go groups them.
            let mut i = 0;
            while i < batch.len() {
                let mut end = i + 1;
                while end < batch.len() && batch[end].server == batch[i].server {
                    end += 1;
                }
                deliver_server(&pool, &batch[i..end]).await;
                i = end;
            }
        }
    });
    *WORKER.lock().unwrap_or_else(|e| e.into_inner()) = Some(worker);
}

async fn deliver_server(pool: &sqlx::PgPool, run: &[Item]) {
    let server = &run[0].server;
    let mut channels: Vec<String> = Vec::new();
    for item in run {
        if !channels.contains(&item.channel) {
            channels.push(item.channel.clone());
        }
    }
    let mut visible: Option<HashMap<String, Vec<String>>> = None;
    let mut i = 0;
    while i < run.len() {
        let mut end = i + 1;
        while end < run.len() && run[end].channel == run[i].channel {
            end += 1;
        }
        let online = crate::hub::publish::online_user_ids_for_server(server);
        if online.len() > MAX_ONLINE {
            crate::logx::Rec::warn(
                "voice",
                "voice state fanout online recipient limit exceeded; event dropped",
            )
            .str("server_id", server)
            .raw("count", online.len())
            .log();
        }
        if online.len() > MAX_ONLINE || online.is_empty() {
            i = end;
            continue;
        }
        if visible.is_none() {
            let read = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                super::repo::visible_users_by_channel(pool, server, &channels, &online),
            )
            .await;
            match read {
                Ok(Ok(v)) => visible = Some(v),
                other => {
                    eprintln!("WARN service.voice voice visibility query failed");
                    let err = match &other {
                        Ok(Err(e)) => crate::logx::db_err_text(e),
                        _ => "context deadline exceeded".to_string(),
                    };
                    crate::logx::Rec::warn("voice", "voice visibility query failed")
                        .err("err", &err)
                        .forward();
                    i = end;
                    continue;
                }
            }
        }
        let users = visible
            .as_ref()
            .and_then(|v| v.get(&run[i].channel))
            .cloned()
            .unwrap_or_default();
        if !users.is_empty() {
            for item in &run[i..end] {
                crate::hub::publish::to_users(
                    &users,
                    crate::hub::Frame {
                        op: item.op,
                        data: &item.data,
                        server_id: &item.server,
                        voice_epoch: crate::hub::voice_epoch(),
                        voice_revision: item.revision,
                        ..crate::hub::Frame::default()
                    },
                );
            }
        }
        i = end;
    }
}
