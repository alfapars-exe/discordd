//! What the two capture threads have in common.
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use windows::Win32::Foundation::{
    CloseHandle, E_FAIL, HANDLE, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};
use windows_core::{Error, Result};

/// Counts a thread until it has released everything.
pub struct Alive(Arc<AtomicUsize>);

impl Alive {
    pub fn new(count: &Arc<AtomicUsize>) -> Self {
        count.fetch_add(1, SeqCst);
        Self(Arc::clone(count))
    }
}

impl Drop for Alive {
    fn drop(&mut self) {
        self.0.fetch_sub(1, SeqCst);
    }
}

pub struct Event(HANDLE);

// SAFETY: a kernel handle, usable from any thread.
unsafe impl Send for Event {}
// SAFETY: as above.
unsafe impl Sync for Event {}

impl Event {
    pub fn new() -> Result<Self> {
        // SAFETY: an unnamed auto-reset event.
        unsafe { CreateEventW(None, false, false, None).map(Self) }
    }

    pub fn set(&self) -> Result<()> {
        // SAFETY: the handle lives as long as self.
        unsafe { SetEvent(self.0) }
    }

    /// For Windows to set; valid as long as self.
    pub fn handle(&self) -> HANDLE {
        self.0
    }

    /// False when the time is up.
    pub fn wait(&self, ms: u32) -> Result<bool> {
        // SAFETY: the handle lives as long as self.
        match unsafe { WaitForSingleObject(self.0, ms) } {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            WAIT_FAILED => Err(Error::from_thread()),
            _ => Err(E_FAIL.into()),
        }
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: owned, closed once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// COM on a thread of our own.
pub struct Mta;

impl Mta {
    pub fn enter() -> Result<Self> {
        // SAFETY: this thread is ours and has no apartment yet.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
        Ok(Self)
    }
}

impl Drop for Mta {
    fn drop(&mut self) {
        // SAFETY: matches `enter`; every COM object of the thread is gone.
        unsafe { CoUninitialize() };
    }
}
