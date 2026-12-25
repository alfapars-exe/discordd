//! All sound of this computer but our own, through WASAPI process loopback.
//! Port of native/audio-capture.cpp, on a thread of this process.
//!
//! What it leaves out is the WebView2 *browser* process and its children: they
//! play the voices, and they are not children of the shell. Leaving out the
//! shell itself would send the call back to its other members.
use serde_json::{Value, json};
use std::mem::{ManuallyDrop, size_of};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};
use windows::Win32::Foundation::{E_FAIL, ERROR_TIMEOUT};
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::KernelStreaming::{KSDATAFORMAT_SUBTYPE_PCM, WAVE_FORMAT_EXTENSIBLE};
use windows::Win32::Media::Multimedia::{KSDATAFORMAT_SUBTYPE_IEEE_FLOAT, WAVE_FORMAT_IEEE_FLOAT};
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
};
use windows::Win32::System::Com::{BLOB, CoTaskMemFree};
use windows::Win32::System::Variant::VT_BLOB;
use windows_core::{IUnknown, Interface, Ref, Result, implement};

use super::audio::{Audio, Header, MAX_BUFFER, Native, Pcm};
use super::native::{Alive, Event, Mta};
use super::transport::{self, Ring};
use crate::Shell;

const ACTIVATION_LIMIT_MS: u32 = 5_000;
const FLUSH: Duration = Duration::from_millis(20);
const IDLE_WAIT: Duration = Duration::from_millis(100);
/// 160 ms at 20 ms each; a page further behind than that loses sound.
const SLOTS: usize = 8;
const REPORT_DROPPED: usize = 1024 * 1024;

#[derive(Default)]
pub struct System {
    stop: Mutex<Arc<AtomicBool>>,
    threads: Arc<AtomicUsize>,
}

impl Native for System {
    type Context = AppHandle;

    fn launch(
        &self,
        audio: &Arc<Audio<Self>>,
        app: &AppHandle,
        generation: u64,
        publish: bool,
    ) -> std::result::Result<(), &'static str> {
        let stop = Arc::new(AtomicBool::new(false));
        *self.stop.lock().unwrap_or_else(PoisonError::into_inner) = Arc::clone(&stop);
        let (audio, app) = (Arc::clone(audio), app.clone());
        let alive = Alive::new(&self.threads);
        let run = move || {
            let _alive = alive;
            let done = prepare(&app, publish).and_then(|(pid, ring)| {
                let mut output = Output {
                    audio: &audio,
                    generation,
                    ring,
                    pcm: Pcm::default(),
                    flushed: Instant::now(),
                };
                capture(pid, &stop, &mut output).map_err(|e| e.to_string())
            });
            app.state::<Shell>().identity.note("audio ended");
            if stop.load(Ordering::Relaxed) {
                return;
            }
            if let Err(error) = &done {
                eprintln!("[audio-capture] {error}");
            }
            audio.ended(generation, i32::from(done.is_err()));
        };
        std::thread::Builder::new()
            .name("audio-capture".into())
            .spawn(run)
            .map(drop)
            .map_err(|_| "spawn_failed")
    }

    fn stop(&self) {
        self.stop
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .store(true, Ordering::Relaxed);
    }

    fn busy(&self) -> bool {
        self.threads.load(Ordering::SeqCst) > 0
    }

    fn send(&self, app: &AppHandle, event: Value) {
        super::tell(app, "audio", event);
    }
}

fn prepare(app: &AppHandle, publish: bool) -> std::result::Result<(u32, Option<Ring>), String> {
    let pid = match app.state::<Shell>().identity.silenced_process() {
        Some(pid) => pid,
        None => transport::browser_process(app)?,
    };
    app.state::<Shell>()
        .identity
        .note(&format!("audio without {pid}"));
    let ring = publish
        .then(|| Ring::new(app, SLOTS, MAX_BUFFER))
        .transpose()?;
    Ok((pid, ring))
}

struct Output<'a> {
    audio: &'a Audio<System>,
    generation: u64,
    /// None in a diagnostic run: its sound goes nowhere.
    ring: Option<Ring>,
    pcm: Pcm,
    flushed: Instant,
}

impl Output<'_> {
    fn flush(&mut self) {
        self.flushed = Instant::now();
        let Some(ring) = &mut self.ring else {
            self.pcm.waiting.clear();
            return;
        };
        if self.pcm.dropped >= REPORT_DROPPED {
            eprintln!(
                "[audio-capture] the page is behind, dropped {} bytes",
                self.pcm.dropped
            );
            self.pcm.dropped = 0;
        }
        if self.pcm.waiting.is_empty() {
            return;
        }
        let waiting = &mut self.pcm.waiting;
        self.audio.deliver(self.generation, || {
            let slot = ring.write(|space| {
                space[..waiting.len()].copy_from_slice(waiting);
                Ok::<_, ()>(())
            });
            let place = json!({ "id": ring.id, "slot": slot.ok()??, "length": waiting.len() });
            waiting.clear();
            Some(place)
        });
    }
}

/// Called by Windows on one of its own threads; `implement` makes it agile.
#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Activated(Arc<Event>);

impl IActivateAudioInterfaceCompletionHandler_Impl for Activated_Impl {
    fn ActivateCompleted(&self, _: Ref<IActivateAudioInterfaceAsyncOperation>) -> Result<()> {
        self.0.set()
    }
}

fn activate(exclude: u32) -> Result<IAudioClient> {
    let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: exclude,
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
            },
        },
    };
    // Dropping a PROPVARIANT frees its blob, and this one is on the stack.
    let blob = ManuallyDrop::new(PROPVARIANT {
        Anonymous: PROPVARIANT_0 {
            Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                vt: VT_BLOB,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: PROPVARIANT_0_0_0 {
                    blob: BLOB {
                        cbSize: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                        pBlobData: (&raw mut params).cast(),
                    },
                },
            }),
        },
    });
    let done = Arc::new(Event::new()?);
    let handler: IActivateAudioInterfaceCompletionHandler = Activated(Arc::clone(&done)).into();
    // SAFETY: the parameters outlive the call, which copies them; the result
    // is read only after the operation said it is there.
    unsafe {
        let operation = ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&raw const *blob),
            &handler,
        )?;
        if !done.wait(ACTIVATION_LIMIT_MS)? {
            return Err(ERROR_TIMEOUT.into());
        }
        let mut outcome = E_FAIL;
        let mut client: Option<IUnknown> = None;
        operation.GetActivateResult(&mut outcome, &mut client)?;
        outcome.ok()?;
        client.ok_or(E_FAIL)?.cast()
    }
}

/// What is asked of Windows when the device does not name a usable format,
/// and it usually does not: 48 kHz, stereo, float.
fn fallback() -> WAVEFORMATEXTENSIBLE {
    WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_EXTENSIBLE as u16,
            nChannels: 2,
            nSamplesPerSec: 48_000,
            nAvgBytesPerSec: 48_000 * 8,
            nBlockAlign: 8,
            wBitsPerSample: 32,
            cbSize: EXTRA,
        },
        Samples: WAVEFORMATEXTENSIBLE_0 {
            wValidBitsPerSample: 32,
        },
        dwChannelMask: 3,
        SubFormat: KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
    }
}

const EXTRA: u16 = (size_of::<WAVEFORMATEXTENSIBLE>() - size_of::<WAVEFORMATEX>()) as u16;

/// The header of a format the page can play, or None.
///
/// # Safety
/// `format` points at a WAVEFORMATEX followed by `cbSize` bytes.
unsafe fn describe(format: *const WAVEFORMATEX) -> Option<Header> {
    // SAFETY: the caller's promise; the structs are packed, so read whole.
    let (plain, sub) = unsafe {
        let plain = format.read_unaligned();
        let extended = u32::from(plain.wFormatTag) == WAVE_FORMAT_EXTENSIBLE;
        let sub = (extended && plain.cbSize >= EXTRA).then(|| {
            format
                .cast::<WAVEFORMATEXTENSIBLE>()
                .read_unaligned()
                .SubFormat
        });
        (plain, sub)
    };
    let tag = match (u32::from(plain.wFormatTag), sub) {
        (_, Some(sub)) if sub == KSDATAFORMAT_SUBTYPE_PCM => WAVE_FORMAT_PCM,
        (_, Some(sub)) if sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT => WAVE_FORMAT_IEEE_FLOAT,
        (WAVE_FORMAT_EXTENSIBLE, _) => return None,
        (tag, _) => tag,
    };
    let header = Header {
        sample_rate: plain.nSamplesPerSec,
        channels: plain.nChannels,
        bits_per_sample: plain.wBitsPerSample,
        format_tag: tag,
    };
    let aligned = usize::from(plain.nBlockAlign) == header.frame_len();
    (header.valid() && aligned).then_some(header)
}

fn capture(exclude: u32, stop: &AtomicBool, output: &mut Output) -> Result<()> {
    let _mta = Mta::enter()?;
    // Before the client: WASAPI may set it until the client is released.
    let ready = Event::new()?;
    let client = activate(exclude)?;
    // SAFETY: calls on this thread's own client; the format returned by
    // GetMixFormat is freed once, after its last use.
    let header = unsafe {
        let own = client
            .GetMixFormat()
            .ok()
            .filter(|format| !format.is_null());
        let other = fallback();
        let named = own.and_then(|format| Some((format.cast_const(), describe(format)?)));
        let (format, header) = match named {
            Some(named) => named,
            None => {
                let format = (&raw const other).cast();
                (format, describe(format).ok_or(E_FAIL)?)
            }
        };
        let done = client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK
                | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            0,
            0,
            format,
            None,
        );
        CoTaskMemFree(own.map(|format| format.cast_const().cast()));
        done?;
        client.SetEventHandle(ready.handle())?;
        header
    };
    // SAFETY: as above.
    let packets: IAudioCaptureClient = unsafe {
        let packets = client.GetService()?;
        client.Start()?;
        packets
    };
    let result = if output.audio.started(output.generation, header) {
        drain(&packets, &ready, header.frame_len(), stop, output)
    } else {
        Ok(())
    };
    // SAFETY: as above.
    let _ = unsafe { client.Stop() };
    result
}

fn drain(
    packets: &IAudioCaptureClient,
    ready: &Event,
    frame: usize,
    stop: &AtomicBool,
    output: &mut Output,
) -> Result<()> {
    while !stop.load(Ordering::Relaxed) {
        let wait = if output.pcm.waiting.is_empty() {
            IDLE_WAIT
        } else {
            FLUSH.saturating_sub(output.flushed.elapsed())
        };
        if ready.wait(wait.as_millis() as u32)? {
            read_all(packets, frame, stop, output).inspect_err(|_| output.flush())?;
        }
        if output.flushed.elapsed() >= FLUSH {
            output.flush();
        }
    }
    Ok(())
}

fn read_all(
    packets: &IAudioCaptureClient,
    frame: usize,
    stop: &AtomicBool,
    output: &mut Output,
) -> Result<()> {
    while !stop.load(Ordering::Relaxed) {
        let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0, 0);
        // SAFETY: the packet is `frames` frames until ReleaseBuffer.
        unsafe {
            packets.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
            // Also the answer AUDCLNT_S_BUFFER_EMPTY, which is no error.
            if frames == 0 {
                return Ok(());
            }
            let len = frames as usize * frame;
            if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                output.pcm.push_silence(len);
            } else {
                output.pcm.push(std::slice::from_raw_parts(data, len));
            }
            packets.ReleaseBuffer(frames)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn about(format: &WAVEFORMATEXTENSIBLE) -> Option<Header> {
        // SAFETY: a whole WAVEFORMATEXTENSIBLE.
        unsafe { describe((&raw const *format).cast()) }
    }

    #[test]
    fn formats_the_page_can_play() {
        let float = fallback();
        let header = about(&float).expect("float");
        assert_eq!((header.sample_rate, header.channels), (48_000, 2));
        assert_eq!((header.bits_per_sample, header.format_tag), (32, 3));

        let mut pcm = float;
        pcm.SubFormat = KSDATAFORMAT_SUBTYPE_PCM;
        assert_eq!(about(&pcm), None, "32-bit integers");
        pcm.Format.wBitsPerSample = 16;
        assert_eq!(about(&pcm), None, "block alignment of 32 bits");
        pcm.Format.nBlockAlign = 4;
        assert_eq!(about(&pcm).map(|h| h.format_tag), Some(1));

        let mut short = float;
        short.Format.cbSize = 0;
        assert_eq!(about(&short), None, "no sub-format");
        let mut plain = float;
        plain.Format.wFormatTag = 3;
        plain.Format.cbSize = 0;
        assert_eq!(about(&plain).map(|h| h.format_tag), Some(3));
        let mut unknown = float;
        unknown.SubFormat = IAudioClient::IID;
        assert_eq!(about(&unknown), None);
    }
}
