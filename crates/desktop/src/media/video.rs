//! Windows Graphics Capture and the graphics processor's part of it. All of
//! it lives on one thread and is dropped there.
use std::mem::ManuallyDrop;
use windows::Foundation::Metadata::ApiInformation;
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{E_FAIL, HMODULE, RECT};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows_core::{HSTRING, Interface, Result};

use super::convert::{Bgra, nv12_len, scale, to_nv12};
use super::sources::Target;

/// The one last shown, the newest, and two for Windows to draw into.
const POOL: i32 = 4;

/// How the pictures are made. Tests force the later two.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Path {
    Gpu,
    /// Windows' own software renderer.
    Warp,
    /// Conversion by our own code.
    Cpu,
}

pub struct Device {
    d3d: ID3D11Device,
    context: ID3D11DeviceContext,
    winrt: IDirect3DDevice,
}

impl Device {
    pub fn new(path: Path) -> Result<Self> {
        let make = |driver, flags| -> Result<ID3D11Device> {
            let mut device = None;
            // SAFETY: the out parameter is a local.
            unsafe {
                D3D11CreateDevice(
                    None,
                    driver,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT | flags,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    None,
                )?;
            }
            device.ok_or_else(|| E_FAIL.into())
        };
        let warp = || make(D3D_DRIVER_TYPE_WARP, Default::default());
        let d3d: ID3D11Device = if path == Path::Warp {
            warp()?
        } else {
            make(D3D_DRIVER_TYPE_HARDWARE, D3D11_CREATE_DEVICE_VIDEO_SUPPORT)
                .or_else(|_| make(D3D_DRIVER_TYPE_HARDWARE, Default::default()))
                .or_else(|_| warp())?
        };
        // SAFETY: plain calls on the new device.
        unsafe {
            let context = d3d.GetImmediateContext()?;
            // The capture draws into the same device from its own thread.
            let _ = context
                .cast::<ID3D11Multithread>()?
                .SetMultithreadProtected(true);
            let winrt = CreateDirect3D11DeviceFromDXGIDevice(&d3d.cast::<IDXGIDevice>()?)?;
            Ok(Self {
                winrt: winrt.cast()?,
                d3d,
                context,
            })
        }
    }

    pub fn lost(&self) -> bool {
        // SAFETY: a plain call.
        unsafe { self.d3d.GetDeviceRemovedReason() }.is_err()
    }

    fn texture(
        &self,
        format: DXGI_FORMAT,
        size: (u32, u32),
        staging: bool,
    ) -> Result<ID3D11Texture2D> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: size.0,
            Height: size.1,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: if staging {
                D3D11_USAGE_STAGING
            } else {
                D3D11_USAGE_DEFAULT
            },
            BindFlags: if staging {
                0
            } else {
                D3D11_BIND_RENDER_TARGET.0 as u32
            },
            CPUAccessFlags: if staging {
                D3D11_CPU_ACCESS_READ.0 as u32
            } else {
                0
            },
            MiscFlags: 0,
        };
        let mut texture = None;
        // SAFETY: the description and the out parameter are locals.
        unsafe { self.d3d.CreateTexture2D(&desc, None, Some(&mut texture))? };
        texture.ok_or_else(|| E_FAIL.into())
    }

    /// Gives `read` the rows of a staging texture, with their stride.
    fn mapped<T>(
        &self,
        staging: &ID3D11Texture2D,
        rows: u32,
        read: impl FnOnce(&[u8], usize) -> T,
    ) -> Result<T> {
        let mut map = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: the mapping is `rows` rows of RowPitch bytes until Unmap,
        // and `read` cannot keep the slice.
        unsafe {
            self.context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut map))?;
            let len = map.RowPitch as usize * rows as usize;
            let bytes = std::slice::from_raw_parts(map.pData.cast::<u8>(), len);
            let done = read(bytes, map.RowPitch as usize);
            self.context.Unmap(staging, 0);
            Ok(done)
        }
    }

    /// The upper left `content` of a frame, scaled, as BGR0.
    pub fn picture(
        &self,
        frame: &Frame,
        size: impl Fn((u32, u32)) -> (u32, u32),
    ) -> Result<((u32, u32), Vec<u8>)> {
        let staging = self.texture(DXGI_FORMAT_B8G8R8A8_UNORM, frame.texture_size, true)?;
        let size = size(frame.content);
        // SAFETY: both textures have the same size and format.
        unsafe { self.context.CopyResource(&staging, &frame.texture) };
        let pixels = self.mapped(&staging, frame.texture_size.1, |data, stride| {
            let from = Bgra {
                data,
                stride,
                width: frame.content.0 as usize,
                height: frame.content.1 as usize,
            };
            scale(from, size)
        })?;
        Ok((size, pixels))
    }
}

/// False before Windows 11: every capture then draws a yellow frame.
pub fn borderless() -> bool {
    ApiInformation::IsPropertyPresent(
        &HSTRING::from("Windows.Graphics.Capture.GraphicsCaptureSession"),
        &HSTRING::from("IsBorderRequired"),
    )
    .unwrap_or(false)
}

pub fn item(target: Target) -> Result<GraphicsCaptureItem> {
    let interop = windows_core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    // SAFETY: a handle that is no longer valid is an error, not a crash.
    unsafe {
        match target {
            Target::Screen { .. } => interop.CreateForMonitor(target.monitor()),
            Target::Window { .. } => interop.CreateForWindow(target.window()),
        }
    }
}

pub struct Frame {
    /// Windows draws into the texture again as soon as this is closed.
    frame: Direct3D11CaptureFrame,
    texture: ID3D11Texture2D,
    texture_size: (u32, u32),
    /// The part of the texture with the picture in it.
    pub content: (u32, u32),
    /// What the source measures now, which the next frames should have.
    pub source: (u32, u32),
}

impl Drop for Frame {
    fn drop(&mut self) {
        let _ = self.frame.Close();
    }
}

/// One running Windows capture.
pub struct Session {
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    size: SizeInt32,
    device: IDirect3DDevice,
}

impl Session {
    /// `arrived` is called by Windows on a thread of its own.
    pub fn start(
        device: &Device,
        item: &GraphicsCaptureItem,
        cursor: bool,
        arrived: Option<Box<dyn Fn() + Send + Sync>>,
    ) -> Result<Self> {
        let mut size = item.Size()?;
        size.Width = size.Width.max(1);
        size.Height = size.Height.max(1);
        // Eight bits, also from an HDR screen: Windows converts.
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &device.winrt,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            POOL,
            size,
        )?;
        let session = pool.CreateCaptureSession(item)?;
        // From here on Drop closes both.
        let this = Self {
            pool,
            session,
            size,
            device: device.winrt.clone(),
        };
        // Older versions of Windows lack one or the other.
        let _ = this.session.SetIsBorderRequired(false);
        // The default of 16.6 ms beats against a 240 Hz screen: 60 wanted
        // frames become 51. The pace is kept by the caller.
        let _ = this
            .session
            .SetMinUpdateInterval(windows::Foundation::TimeSpan { Duration: 40_000 });
        this.show_cursor(cursor);
        if let Some(arrived) = arrived {
            this.pool
                .FrameArrived(&windows::Foundation::TypedEventHandler::new(move |_, _| {
                    arrived();
                    Ok(())
                }))?;
        }
        this.session.StartCapture()?;
        Ok(this)
    }

    pub fn show_cursor(&self, shown: bool) {
        if let Err(error) = self.session.SetIsCursorCaptureEnabled(shown) {
            eprintln!("[capture] the cursor setting was refused: {error}");
        }
    }

    /// The newest frame; older ones go back to Windows.
    pub fn newest(&self) -> Result<Option<Frame>> {
        let mut newest: Option<Direct3D11CaptureFrame> = None;
        // "No frame" is an error to the bindings.
        while let Ok(frame) = self.pool.TryGetNextFrame() {
            if let Some(older) = newest.replace(frame) {
                let _ = older.Close();
            }
        }
        let Some(frame) = newest else {
            return Ok(None);
        };
        let source = frame.ContentSize()?;
        let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: the surface of a frame is a texture; `desc` is a local.
        let texture: ID3D11Texture2D = unsafe { access.GetInterface()? };
        // SAFETY: as above.
        unsafe { texture.GetDesc(&mut desc) };
        let source = (source.Width.max(0) as u32, source.Height.max(0) as u32);
        Ok(Some(Frame {
            frame,
            texture,
            texture_size: (desc.Width, desc.Height),
            content: (source.0.min(desc.Width), source.1.min(desc.Height)),
            source,
        }))
    }

    /// Makes room for a source that has another size now.
    pub fn follow(&mut self, source: (u32, u32)) -> Result<()> {
        let size = SizeInt32 {
            Width: source.0 as i32,
            Height: source.1 as i32,
        };
        if size != self.size && source.0 > 0 && source.1 > 0 {
            self.pool.Recreate(
                &self.device,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                POOL,
                size,
            )?;
            self.size = size;
        }
        Ok(())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

/// Scales and converts on the graphics processor.
struct Processor {
    video: ID3D11VideoContext,
    device: ID3D11VideoDevice,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    target: ID3D11Texture2D,
    output: ID3D11VideoProcessorOutputView,
    staging: ID3D11Texture2D,
}

impl Processor {
    fn new(device: &Device, from: (u32, u32), to: (u32, u32)) -> Result<Self> {
        let rate = DXGI_RATIONAL {
            Numerator: 60,
            Denominator: 1,
        };
        let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: from.0,
            InputHeight: from.1,
            OutputFrameRate: rate,
            OutputWidth: to.0,
            OutputHeight: to.1,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };
        let target = device.texture(DXGI_FORMAT_NV12, to, false)?;
        let staging = device.texture(DXGI_FORMAT_NV12, to, true)?;
        // SAFETY: objects of one device, descriptions that outlive the calls.
        unsafe {
            let video_device: ID3D11VideoDevice = device.d3d.cast()?;
            let video: ID3D11VideoContext1 = device.context.cast()?;
            let enumerator = video_device.CreateVideoProcessorEnumerator(&content)?;
            let processor = video_device.CreateVideoProcessor(&enumerator, 0)?;
            // The driver's own idea of either is not the page's, and it must
            // not "improve" the picture.
            video.VideoProcessorSetStreamColorSpace1(
                &processor,
                0,
                DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
            );
            video.VideoProcessorSetOutputColorSpace1(
                &processor,
                DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
            );
            video.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            let mut output = None;
            video_device.CreateVideoProcessorOutputView(
                &target,
                &enumerator,
                &D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                    ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                    ..Default::default()
                },
                Some(&mut output),
            )?;
            Ok(Self {
                video: video.cast()?,
                device: video_device,
                enumerator,
                processor,
                target,
                output: output.ok_or(E_FAIL)?,
                staging,
            })
        }
    }

    fn convert(&self, context: &ID3D11DeviceContext, frame: &Frame) -> Result<()> {
        // SAFETY: objects of one device; the input view is released once,
        // after the only call that uses it.
        unsafe {
            let mut input = None;
            self.device.CreateVideoProcessorInputView(
                &frame.texture,
                &self.enumerator,
                &D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                    ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                    ..Default::default()
                },
                Some(&mut input),
            )?;
            let part = RECT {
                left: 0,
                top: 0,
                right: frame.content.0 as i32,
                bottom: frame.content.1 as i32,
            };
            self.video
                .VideoProcessorSetStreamSourceRect(&self.processor, 0, true, Some(&part));
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: ManuallyDrop::new(input),
                ..Default::default()
            };
            let done = self.video.VideoProcessorBlt(
                &self.processor,
                &self.output,
                0,
                std::slice::from_ref(&stream),
            );
            ManuallyDrop::drop(&mut stream.pInputSurface);
            done?;
            context.CopyResource(&self.staging, &self.target);
        }
        Ok(())
    }
}

enum Work {
    Gpu(Processor),
    /// The last picture, for sending it again.
    Cpu(Vec<u8>),
}

pub struct Converter {
    work: Work,
    from: (u32, u32),
    pub to: (u32, u32),
}

impl Converter {
    pub fn new(device: &Device, path: Path, frame: &Frame, to: (u32, u32)) -> Self {
        let own = || Work::Cpu(vec![0; nv12_len(to)]);
        let work = if path == Path::Cpu {
            own()
        } else {
            Processor::new(device, frame.texture_size, to).map_or_else(
                |error| {
                    eprintln!("[capture] no video processor, converting on the CPU: {error}");
                    own()
                },
                Work::Gpu,
            )
        };
        Self {
            work,
            from: frame.texture_size,
            to,
        }
    }

    pub fn fits(&self, frame: &Frame, to: (u32, u32)) -> bool {
        self.from == frame.texture_size && self.to == to
    }

    pub fn convert(&mut self, device: &Device, frame: &Frame) -> Result<()> {
        if let Work::Gpu(processor) = &self.work {
            match processor.convert(&device.context, frame) {
                Err(error) if !device.lost() => {
                    eprintln!("[capture] the video processor failed: {error}");
                    self.work = Work::Cpu(vec![0; nv12_len(self.to)]);
                }
                done => return done,
            }
        }
        if let Work::Cpu(last) = &mut self.work {
            let (size, picture) = device.picture(frame, |_| self.to)?;
            to_nv12(&picture, size, last);
        }
        Ok(())
    }

    /// Writes the last converted picture as packed NV12.
    pub fn read(&self, device: &Device, out: &mut [u8]) -> Result<()> {
        let (width, rows) = (self.to.0 as usize, self.to.1 * 3 / 2);
        match &self.work {
            Work::Cpu(last) => out[..last.len()].copy_from_slice(last),
            Work::Gpu(processor) => {
                device.mapped(&processor.staging, rows, |bytes, stride| {
                    let to = out.chunks_exact_mut(width);
                    for (from, to) in bytes.chunks_exact(stride).zip(to) {
                        to.copy_from_slice(&from[..width]);
                    }
                })?;
            }
        }
        Ok(())
    }
}
