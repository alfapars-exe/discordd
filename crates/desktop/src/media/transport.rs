//! Memory shared with the page, and the messages that go with it.
//!
//! PCM and video frames do not fit Tauri's channels: a channel keeps every
//! payload until the page fetches it, without a limit. Here the producer
//! writes into one of a few slots and posts its number. A slot is free again
//! when the page has set its state word back to zero; with no free slot the
//! producer drops, so a slow page costs frames and never memory.
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};
use std::sync::mpsc;
use std::time::Duration;
use tauri::AppHandle;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use windows::Win32::Foundation::ERROR_INVALID_STATE;
use windows_core::{HSTRING, Interface, Result};

/// One i32 per slot at the start of the buffer, then the slots.
pub const HEADER: usize = 4096;
const FREE: i32 = 0;
const TAKEN: i32 = 1;
const MAIN_THREAD_LIMIT: Duration = Duration::from_secs(5);

#[derive(Clone)]
struct Page {
    webview: ICoreWebView2,
    env: ICoreWebView2Environment,
}

thread_local! {
    /// Main thread only; the COM objects never leave it.
    static PAGE: RefCell<Option<Page>> = const { RefCell::new(None) };
    static BUFFERS: RefCell<HashMap<u32, ICoreWebView2SharedBuffer>> = RefCell::default();
}

/// Main thread, when the webview is made.
pub fn attach(webview: &ICoreWebView2, env: &ICoreWebView2Environment) {
    PAGE.set(Some(Page {
        webview: webview.clone(),
        env: env.clone(),
    }));
}

/// Main thread, at the very end. Not released: a producer that did not stop
/// in time may still write, and the process is ending anyway.
pub fn forget() {
    std::mem::forget((PAGE.take(), BUFFERS.take()));
}

fn on_page<T: Send + 'static>(
    app: &AppHandle,
    run: impl FnOnce(&Page) -> Result<T> + Send + 'static,
) -> std::result::Result<T, String> {
    let (tx, rx) = mpsc::channel();
    app.run_on_main_thread(move || {
        // Not borrowed during the call: WebView2 may run other handlers.
        let done = PAGE.with_borrow(Clone::clone).as_ref().map(run);
        let _ = tx.send(done);
    })
    .map_err(|e| e.to_string())?;
    match rx.recv_timeout(MAIN_THREAD_LIMIT) {
        Ok(Some(done)) => done.map_err(|e| e.to_string()),
        Ok(None) => Err("the page is not there".into()),
        Err(_) => Err("the window did not answer".into()),
    }
}

/// The browser process of now: WebView2 may have replaced it since the last
/// call. Not for the main thread's own use while it holds a lock.
pub fn browser_process(app: &AppHandle) -> std::result::Result<u32, String> {
    on_page(app, |page| {
        let mut pid = 0;
        // SAFETY: main thread; the out parameter is a local.
        unsafe { page.webview.BrowserProcessId(&mut pid)? };
        Ok(pid)
    })
}

pub fn post(app: &AppHandle, json: String) {
    // Fails only when the event loop has ended.
    let _ = app.run_on_main_thread(move || {
        let Some(page) = PAGE.with_borrow(Clone::clone) else {
            return;
        };
        // SAFETY: main thread; the string is copied.
        let sent = unsafe { page.webview.PostWebMessageAsJson(&HSTRING::from(json)) };
        // While the shell ends there is nobody left to tell.
        if let Err(error) = sent
            && error.code() != ERROR_INVALID_STATE.to_hresult()
        {
            eprintln!("[media] a message was not delivered: {error}");
        }
    });
}

/// The state words, apart from the shared memory for the tests.
///
/// The page can write anything here. The worst it can do is get torn frames
/// of its own: sizes and addresses never come from the buffer.
struct Slots {
    words: *const AtomicI32,
    count: usize,
    next: usize,
}

impl Slots {
    fn take(&mut self) -> Option<usize> {
        for step in 0..self.count {
            let slot = (self.next + step) % self.count;
            // SAFETY: `words` points at `count` aligned words that live as
            // long as the owner of this value.
            let word = unsafe { &*self.words.add(slot) };
            let taken = word.compare_exchange(FREE, TAKEN, Ordering::Acquire, Ordering::Relaxed);
            if taken.is_ok() {
                self.next = (slot + 1) % self.count;
                return Some(slot);
            }
        }
        None
    }

    fn free(&self, slot: usize) {
        assert!(slot < self.count);
        // SAFETY: as in `take`.
        unsafe { &*self.words.add(slot) }.store(FREE, Ordering::Release);
    }
}

pub struct Ring {
    pub id: u32,
    pub slot_len: usize,
    view: *mut u8,
    slots: Slots,
    app: AppHandle,
}

// SAFETY: the view is plain shared memory, mapped until the buffer is closed,
// which only Drop asks for; one thread at a time owns the Ring.
unsafe impl Send for Ring {}

impl Ring {
    /// Makes the buffer and hands it to the page. Waits for the main thread.
    pub fn new(
        app: &AppHandle,
        count: usize,
        slot_len: usize,
    ) -> std::result::Result<Self, String> {
        static IDS: AtomicU32 = AtomicU32::new(1);
        assert!(count * 4 <= HEADER);
        let id = IDS.fetch_add(1, Ordering::Relaxed);
        let size = HEADER + count * slot_len;
        let view = on_page(app, move |page| {
            // SAFETY: main thread; the view stays valid while the buffer is
            // in the map, and new shared memory is zeroed.
            unsafe {
                let env = page.env.cast::<ICoreWebView2Environment12>()?;
                let buffer = env.CreateSharedBuffer(size as u64)?;
                let mut view = std::ptr::null_mut();
                buffer.Buffer(&mut view)?;
                let about = serde_json::json!({
                    "hichat": "media", "id": id, "header": HEADER, "slotLength": slot_len,
                });
                page.webview
                    .cast::<ICoreWebView2_17>()?
                    .PostSharedBufferToScript(
                        &buffer,
                        COREWEBVIEW2_SHARED_BUFFER_ACCESS_READ_WRITE,
                        &HSTRING::from(about.to_string()),
                    )?;
                BUFFERS.with_borrow_mut(|all| all.insert(id, buffer));
                Ok(view as usize)
            }
        })? as *mut u8;
        Ok(Self {
            id,
            slot_len,
            view,
            slots: Slots {
                words: view.cast(),
                count,
                next: 0,
            },
            app: app.clone(),
        })
    }

    /// Lets `fill` write a free slot and gives its number. None when the page
    /// has not returned one, or when `fill` failed.
    pub fn write<E>(
        &mut self,
        fill: impl FnOnce(&mut [u8]) -> std::result::Result<(), E>,
    ) -> std::result::Result<Option<usize>, E> {
        let Some(slot) = self.slots.take() else {
            return Ok(None);
        };
        // SAFETY: inside the mapping made by `new`. The page may look at a
        // slot it does not hold; it then reads a torn frame, nothing else.
        let space = unsafe {
            std::slice::from_raw_parts_mut(
                self.view.add(HEADER + slot * self.slot_len),
                self.slot_len,
            )
        };
        match fill(space) {
            Ok(()) => Ok(Some(slot)),
            Err(error) => {
                self.slots.free(slot);
                Err(error)
            }
        }
    }
}

impl Drop for Ring {
    fn drop(&mut self) {
        let id = self.id;
        // After the last message about a slot, so the page can let go too.
        super::tell(&self.app, "buffer-end", serde_json::json!({ "id": id }));
        let _ = self.app.run_on_main_thread(move || {
            if let Some(buffer) = BUFFERS.with_borrow_mut(|all| all.remove(&id)) {
                // SAFETY: main thread; the only writer has just gone.
                let _ = unsafe { buffer.Close() };
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slot_is_used_again_only_after_the_page_returned_it() {
        let words: [AtomicI32; 3] = Default::default();
        let mut slots = Slots {
            words: words.as_ptr(),
            count: 3,
            next: 0,
        };
        assert_eq!([slots.take(), slots.take()], [Some(0), Some(1)]);
        assert_eq!([slots.take(), slots.take()], [Some(2), None]);
        words[1].store(FREE, Ordering::Release);
        assert_eq!([slots.take(), slots.take()], [Some(1), None]);
        slots.free(0);
        words[2].store(FREE, Ordering::Release);
        assert_eq!([slots.take(), slots.take()], [Some(2), Some(0)]);
        // Nonsense from the page is not a free slot.
        words[0].store(-7, Ordering::Release);
        assert_eq!(slots.take(), None);
    }
}
