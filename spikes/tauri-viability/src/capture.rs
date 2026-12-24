//! Windows Graphics Capture -> GPU scale and NV12 -> WebView2 shared buffer.
//! The page turns each slot into a VideoFrame; nothing is sent as JSON but the
//! slot number.
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use windows::core::{Interface, Result, HSTRING};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::*;
use windows::Graphics::DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat};
use windows::Win32::Foundation::{HMODULE, POINT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::{Common::*, IDXGIDevice};
use windows::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTOPRIMARY};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;

const SLOTS: usize = 4;

struct Shared {
    view: *mut u8,
    webview: ICoreWebView2,
    buffer: ICoreWebView2SharedBuffer,
}
// The view is only written from the frame callback, the COM pointers are only
// used on the UI thread.
unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

#[derive(Default)]
struct Counters {
    arrived: AtomicU64,
    sent: AtomicU64,
    skipped: AtomicU64,
    micros: AtomicU64,
}

pub struct Capture {
    session: GraphicsCaptureSession,
    pool: Direct3D11CaptureFramePool,
    stopped: Arc<AtomicBool>,
    counters: Arc<Counters>,
    window: tauri::WebviewWindow,
    shared: Arc<Shared>,
    source: (i32, i32),
}

struct Converter {
    context: ID3D11DeviceContext,
    video: ID3D11VideoContext,
    device: ID3D11VideoDevice,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    target: ID3D11Texture2D,
    output: ID3D11VideoProcessorOutputView,
    staging: ID3D11Texture2D,
}
unsafe impl Send for Converter {}

impl Converter {
    unsafe fn new(d3d: &ID3D11Device, from: (u32, u32), to: (u32, u32)) -> Result<Self> {
        let context = d3d.GetImmediateContext()?;
        let _ = context.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
        let device: ID3D11VideoDevice = d3d.cast()?;
        let rate = DXGI_RATIONAL { Numerator: 60, Denominator: 1 };
        let enumerator = device.CreateVideoProcessorEnumerator(&D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: from.0,
            InputHeight: from.1,
            OutputFrameRate: rate,
            OutputWidth: to.0,
            OutputHeight: to.1,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        })?;
        let processor = device.CreateVideoProcessor(&enumerator, 0)?;
        let mut desc = D3D11_TEXTURE2D_DESC {
            Width: to.0,
            Height: to.1,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            ..Default::default()
        };
        let mut target = None;
        d3d.CreateTexture2D(&desc, None, Some(&mut target))?;
        let target = target.unwrap();
        desc.Usage = D3D11_USAGE_STAGING;
        desc.BindFlags = 0;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        let mut staging = None;
        d3d.CreateTexture2D(&desc, None, Some(&mut staging))?;
        let mut output = None;
        device.CreateVideoProcessorOutputView(
            &target,
            &enumerator,
            &D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                ..Default::default()
            },
            Some(&mut output),
        )?;
        Ok(Self {
            video: context.cast()?,
            context,
            device,
            enumerator,
            processor,
            target,
            output: output.unwrap(),
            staging: staging.unwrap(),
        })
    }

    unsafe fn write(&self, frame: &ID3D11Texture2D, to: (u32, u32), out: *mut u8) -> Result<()> {
        let mut input = None;
        self.device.CreateVideoProcessorInputView(
            frame,
            &self.enumerator,
            &D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                ..Default::default()
            },
            Some(&mut input),
        )?;
        let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: std::mem::ManuallyDrop::new(input),
            ..Default::default()
        };
        let done = self.video.VideoProcessorBlt(
            &self.processor,
            &self.output,
            0,
            std::slice::from_ref(&stream),
        );
        std::mem::ManuallyDrop::drop(&mut stream.pInputSurface);
        done?;
        self.context.CopyResource(&self.staging, &self.target);
        let mut map = D3D11_MAPPED_SUBRESOURCE::default();
        self.context.Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut map))?;
        let (width, height) = (to.0 as usize, to.1 as usize);
        for row in 0..height * 3 / 2 {
            std::ptr::copy_nonoverlapping(
                (map.pData as *const u8).add(row * map.RowPitch as usize),
                out.add(row * width),
                width,
            );
        }
        self.context.Unmap(&self.staging, 0);
        Ok(())
    }
}

impl Capture {
    pub fn start(window: tauri::WebviewWindow, width: u32, height: u32, fps: u32) -> std::result::Result<Self, Box<dyn std::error::Error>> {
        let size = (width * height * 3 / 2) as usize;
        let (tx, rx) = std::sync::mpsc::channel();
        window.with_webview(move |webview| {
            let made = (|| unsafe {
                let core = webview.controller().CoreWebView2()?;
                let buffer = webview
                    .environment()
                    .cast::<ICoreWebView2Environment12>()?
                    .CreateSharedBuffer((size * SLOTS) as u64)?;
                let mut view = std::ptr::null_mut();
                buffer.Buffer(&mut view)?;
                core.cast::<ICoreWebView2_17>()?.PostSharedBufferToScript(
                    &buffer,
                    COREWEBVIEW2_SHARED_BUFFER_ACCESS_READ_ONLY,
                    &HSTRING::from(format!(
                        r#"{{"kind":"capture","width":{width},"height":{height},"slots":{SLOTS}}}"#
                    )),
                )?;
                Ok::<_, windows::core::Error>(Shared { view, webview: core, buffer })
            })();
            let _ = tx.send(made);
        })?;
        let shared = Arc::new(rx.recv()??);

        unsafe {
            let mut d3d = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut d3d),
                None,
                None,
            )?;
            let d3d = d3d.unwrap();
            let device: IDirect3DDevice =
                CreateDirect3D11DeviceFromDXGIDevice(&d3d.cast::<IDXGIDevice>()?)?.cast()?;
            let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
            let monitor = MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY);
            let item: GraphicsCaptureItem = interop.CreateForMonitor(monitor)?;
            let from = item.Size()?;
            let to = (width, height);
            let converter = Converter::new(&d3d, (from.Width as u32, from.Height as u32), to)?;
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                &device,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                2,
                from,
            )?;
            let session = pool.CreateCaptureSession(&item)?;
            let _ = session.SetIsBorderRequired(false);
            // The default interval (16.6 ms) beats against a 240 Hz screen and
            // gives about 51 fps for a wanted 60, so ask faster and pace here.
            let interval = session.SetMinUpdateInterval(windows::Foundation::TimeSpan { Duration: 40_000 });
            eprintln!("min update interval: {interval:?}");

            let stopped = Arc::new(AtomicBool::new(false));
            let counters = Arc::new(Counters::default());
            let state = Mutex::new((converter, 0usize, Instant::now(), 0u64));
            let started = Instant::now();
            let handler = {
                let (stopped, counters, shared, window) =
                    (stopped.clone(), counters.clone(), shared.clone(), window.clone());
                TypedEventHandler::<Direct3D11CaptureFramePool, windows::core::IInspectable>::new(
                    move |pool, _| {
                        let Some(pool) = pool.as_ref() else { return Ok(()) };
                        let frame = pool.TryGetNextFrame()?;
                        if stopped.load(Relaxed) {
                            return Ok(());
                        }
                        counters.arrived.fetch_add(1, Relaxed);
                        let mut state = state.lock().unwrap();
                        // Pace against a fixed grid, so 240 Hz does not become 48 fps.
                        let due = state.3 * 1_000_000 / fps as u64;
                        let now = started.elapsed().as_micros() as u64;
                        if now < due {
                            counters.skipped.fetch_add(1, Relaxed);
                            return Ok(());
                        }
                        state.3 = now * fps as u64 / 1_000_000 + 1;
                        let begun = Instant::now();
                        let slot = state.1;
                        state.1 = (slot + 1) % SLOTS;
                        let texture: ID3D11Texture2D =
                            frame.Surface()?.cast::<IDirect3DDxgiInterfaceAccess>()?.GetInterface()?;
                        state.0.write(&texture, to, shared.view.add(slot * size))?;
                        counters.micros.fetch_add(begun.elapsed().as_micros() as u64, Relaxed);
                        counters.sent.fetch_add(1, Relaxed);
                        let shared = shared.clone();
                        let _ = tauri::Manager::app_handle(&window).run_on_main_thread(move || {
                            let _ = shared.webview.PostWebMessageAsJson(&HSTRING::from(format!(
                                r#"{{"kind":"frame","slot":{slot},"at":{now}}}"#
                            )));
                        });
                        Ok(())
                    },
                )
            };
            pool.FrameArrived(&handler)?;
            session.StartCapture()?;
            Ok(Self { session, pool, stopped, counters, window, shared, source: (from.Width, from.Height) })
        }
    }

    pub fn stop(self) -> serde_json::Value {
        self.stopped.store(true, Relaxed);
        let _ = self.session.Close();
        let _ = self.pool.Close();
        let shared = self.shared.clone();
        let _ = tauri::Manager::app_handle(&self.window).run_on_main_thread(move || unsafe {
            let _ = shared.buffer.Close();
        });
        let sent = self.counters.sent.load(Relaxed);
        serde_json::json!({
            "source": [self.source.0, self.source.1],
            "arrived": self.counters.arrived.load(Relaxed),
            "paced_out": self.counters.skipped.load(Relaxed),
            "sent": sent,
            "native_ms_per_frame": self.counters.micros.load(Relaxed) as f64 / 1000.0 / sent.max(1) as f64,
        })
    }
}
