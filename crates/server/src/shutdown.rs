//! main.go's `signal.Notify(done, os.Interrupt, syscall.SIGTERM)`: what
//! starts the graceful shutdown.
//!
//! On Unix that is SIGINT and SIGTERM. On Windows the Go runtime delivers
//! CTRL_C_EVENT and CTRL_BREAK_EVENT as os.Interrupt and the close, logoff
//! and shutdown events as SIGTERM, so all five end the server the same way.

/// Resolves when one of the signals Go's main waits for arrives.
#[cfg(unix)]
pub async fn signal() {
    use tokio::signal::unix::{SignalKind, signal};
    let (Ok(mut interrupt), Ok(mut terminate)) = (
        signal(SignalKind::interrupt()),
        signal(SignalKind::terminate()),
    ) else {
        let _ = tokio::signal::ctrl_c().await;
        return;
    };
    tokio::select! {
        _ = interrupt.recv() => {}
        _ = terminate.recv() => {}
    }
}

/// Resolves when one of the signals Go's main waits for arrives.
#[cfg(windows)]
pub async fn signal() {
    use tokio::signal::windows::{ctrl_break, ctrl_c, ctrl_close, ctrl_logoff, ctrl_shutdown};
    let (Ok(mut c), Ok(mut brk), Ok(mut close), Ok(mut logoff), Ok(mut shutdown)) = (
        ctrl_c(),
        ctrl_break(),
        ctrl_close(),
        ctrl_logoff(),
        ctrl_shutdown(),
    ) else {
        let _ = tokio::signal::ctrl_c().await;
        return;
    };
    tokio::select! {
        _ = c.recv() => {}
        _ = brk.recv() => {}
        _ = close.recv() => {}
        _ = logoff.recv() => {}
        _ = shutdown.recv() => {}
    }
}
