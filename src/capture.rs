//! Per-window live capture via Windows.Graphics.Capture.
use windows::core::{w, Error, Interface, Result};
use windows::Graphics::Capture::{
    Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{E_FAIL, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11ShaderResourceView, ID3D11Texture2D,
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BOX,
    D3D11_CPU_ACCESS_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_USAGE_STAGING,
    D3D11_RESOURCE_MISC_GENERATE_MIPS, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DwmQueryThumbnailSourceSize, DwmRegisterThumbnail, DwmUnregisterThumbnail,
    DwmUpdateThumbnailProperties, DWMWA_EXTENDED_FRAME_BOUNDS, DWM_THUMBNAIL_PROPERTIES,
    DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_VISIBLE,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::Com::CoIncrementMTAUsage;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowRect, RegisterClassExW, SetWindowPos, ShowWindow, SWP_NOACTIVATE, SWP_NOZORDER,
    SW_HIDE, SW_SHOWNOACTIVATE, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
};

#[derive(Clone)]
pub struct Capturer {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
}

pub struct WindowCapture {
    hwnd: usize, // a plain number so it can cross threads
    _item: GraphicsCaptureItem,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    pool_size: SizeInt32,
    tex: ID3D11Texture2D,
    srv: ID3D11ShaderResourceView,
    tex_size: (u32, u32),
    used_size: (u32, u32),
    has_frame: bool,
    painted: bool,
}

impl Drop for WindowCapture {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

impl Capturer {
    /// The WinRT face of the device; made on demand because it cannot cross threads.
    fn winrt(&self) -> Result<IDirect3DDevice> {
        unsafe { CreateDirect3D11DeviceFromDXGIDevice(&self.device.cast::<IDXGIDevice>()?)?.cast() }
    }

    pub fn new(device: &ID3D11Device, ctx: &ID3D11DeviceContext) -> Result<Self> {
        unsafe {
            // Capture frames arrive on worker threads that share this device.
            let _ = ctx.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
            // Lets the short threads that start captures use WinRT without their own setup.
            let _ = CoIncrementMTAUsage();
            Ok(Self {
                device: device.clone(),
                ctx: ctx.clone(),
            })
        }
    }

    pub fn start(&self, hwnd: HWND) -> Result<WindowCapture> {
        unsafe {
            let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
            let item: GraphicsCaptureItem = interop.CreateForWindow(hwnd)?;
            let size = item.Size()?;
            if size.Width <= 0 || size.Height <= 0 {
                return Err(Error::new(E_FAIL, "Capture item has empty size"));
            }
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                &self.winrt()?,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                1, // frames are copied at once, and each buffer is a whole window
                size,
            )?;
            let session = pool.CreateCaptureSession(&item)?;
            let _ = session.SetIsCursorCaptureEnabled(false);
            let _ = session.SetIsBorderRequired(false);
            session.StartCapture()?;

            let (w, h) = (size.Width as u32, size.Height as u32);
            let (tex, srv) = make_mip_tex(&self.device, w, h)?;

            Ok(WindowCapture {
                hwnd: hwnd.0 as usize,
                _item: item,
                pool,
                session,
                pool_size: size,
                tex,
                srv,
                tex_size: (w, h),
                used_size: (w, h),
                has_frame: false,
                painted: false,
            })
        }
    }
}

impl WindowCapture {
    /// Polls pending capture frames, keeping only the newest, and updates the mipmapped texture.
    pub fn poll(&mut self, cap: &Capturer) -> bool {
        let mut latest = None;
        while let Ok(frame) = self.pool.TryGetNextFrame() {
            if let Some(prev) = latest.replace(frame) {
                let _ = prev.Close();
            }
        }
        let Some(frame) = latest else {
            return false;
        };

        let mut updated = false;
        unsafe {
            if let (Ok(content), Ok(surface)) = (frame.ContentSize(), frame.Surface()) {
                if let Ok(access) = surface.cast::<IDirect3DDxgiInterfaceAccess>() {
                    if let Ok(src_tex) = access.GetInterface::<ID3D11Texture2D>() {
                        let mut src_desc = D3D11_TEXTURE2D_DESC::default();
                        src_tex.GetDesc(&mut src_desc);

                        let cw = (content.Width.max(0) as u32).min(src_desc.Width);
                        let ch = (content.Height.max(0) as u32).min(src_desc.Height);
                        let (x0, y0, x1, y1) = visible_crop(HWND(self.hwnd as *mut _), cw, ch);
                        let used_w = x1.saturating_sub(x0);
                        let used_h = y1.saturating_sub(y0);

                        if used_w > 0 && used_h > 0 {
                            let resize_ok = if self.tex_size != (used_w, used_h) {
                                if let Ok((tex, srv)) = make_mip_tex(&cap.device, used_w, used_h) {
                                    self.tex = tex;
                                    self.srv = srv;
                                    self.tex_size = (used_w, used_h);
                                    true
                                } else {
                                    false
                                }
                            } else {
                                true
                            };

                            if resize_ok {
                                let copy_w = used_w.min(self.tex_size.0);
                                let copy_h = used_h.min(self.tex_size.1);
                                let region = D3D11_BOX {
                                    left: x0,
                                    top: y0,
                                    front: 0,
                                    right: x0 + copy_w,
                                    bottom: y0 + copy_h,
                                    back: 1,
                                };
                                cap.ctx.CopySubresourceRegion(
                                    &self.tex,
                                    0,
                                    0,
                                    0,
                                    0,
                                    &src_tex,
                                    0,
                                    Some(&region),
                                );
                                cap.ctx.GenerateMips(&self.srv);
                                self.used_size = (copy_w, copy_h);
                                self.has_frame = true;
                                if !self.painted {
                                    self.painted = has_paint(cap, &self.tex).unwrap_or(true);
                                }
                                updated = true;
                            }
                        }
                    }
                }

                if content.Width > 0
                    && content.Height > 0
                    && (content.Width != self.pool_size.Width
                        || content.Height != self.pool_size.Height)
                {
                    if let Ok(device) = cap.winrt() {
                        let format = DirectXPixelFormat::B8G8R8A8UIntNormalized;
                        let _ = self.pool.Recreate(&device, format, 1, content);
                    }
                    self.pool_size = content;
                }
            }
        }

        let _ = frame.Close();
        updated
    }

    /// False while the app has not painted its content (browsers drop it when covered).
    pub fn has_picture(&self) -> bool {
        self.has_frame && self.painted
    }

    pub fn srv(&self) -> Option<&ID3D11ShaderResourceView> {
        self.has_frame.then_some(&self.srv)
    }

    pub fn used_uv(&self) -> [f32; 2] {
        [
            self.used_size.0 as f32 / self.tex_size.0.max(1) as f32,
            self.used_size.1 as f32 / self.tex_size.1.max(1) as f32,
        ]
    }
}

/// Reads a tiny mip back: a picture that is mostly pure black has not been painted yet.
unsafe fn has_paint(cap: &Capturer, tex: &ID3D11Texture2D) -> Result<bool> {
    let mut d = D3D11_TEXTURE2D_DESC::default();
    tex.GetDesc(&mut d);
    let level = 5.min(d.MipLevels - 1);
    let (w, h) = ((d.Width >> level).max(1), (d.Height >> level).max(1));
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w, Height: h, MipLevels: 1, Usage: D3D11_USAGE_STAGING, BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32, MiscFlags: 0, ..d
    };
    let mut small = None;
    cap.device.CreateTexture2D(&desc, None, Some(&mut small))?;
    let small = small.ok_or_else(|| Error::new(E_FAIL, "staging texture"))?;
    cap.ctx.CopySubresourceRegion(&small, 0, 0, 0, 0, tex, level, None);
    let mut m = D3D11_MAPPED_SUBRESOURCE::default();
    cap.ctx.Map(&small, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
    let mut black = 0;
    for y in 0..h as usize {
        let row = std::slice::from_raw_parts((m.pData as *const u8).add(y * m.RowPitch as usize), w as usize * 4);
        black += row.chunks(4).filter(|p| p[0].max(p[1]).max(p[2]) < 3).count();
    }
    cap.ctx.Unmap(&small, 0);
    Ok(black * 10 < (w * h) as usize * 6)
}

/// Browsers stop painting windows that are covered, except while Windows shows thumbnails, which
/// they notice by this window class appearing. Loft shows thumbnails too, so it says so.
pub struct ThumbnailSignal(HWND);

impl ThumbnailSignal {
    pub fn show() -> Result<Self> {
        unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
            DefWindowProcW(h, m, w, l)
        }
        unsafe {
            let class = w!("TaskListThumbnailWnd");
            let hinst = HINSTANCE(GetModuleHandleW(None)?.0);
            // Registering twice fails harmlessly: the class already exists.
            RegisterClassExW(&WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(proc), hInstance: hinst, lpszClassName: class, ..Default::default()
            });
            let ex = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
            let hwnd = CreateWindowExW(ex, class, w!(""), WS_POPUP, -9, -9, 1, 1, None, None, Some(hinst), None)?;
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            Ok(Self(hwnd))
        }
    }
}

impl Drop for ThumbnailSignal {
    fn drop(&mut self) {
        unsafe {
            let _ = ShowWindow(self.0, SW_HIDE);
            let _ = DestroyWindow(self.0);
        }
    }
}

/// A minimized window cannot be captured, but DWM keeps its last picture for Alt+Tab. This is an
/// off-screen window that shows that picture, so that it can be captured instead.
pub struct StandIn {
    pub hwnd: HWND,
    thumb: isize,
}

impl StandIn {
    /// Must be called on a thread that outlives it, after `ThumbnailSignal::show`.
    pub fn new(source: HWND) -> Result<Self> {
        unsafe {
            let hinst = HINSTANCE(GetModuleHandleW(None)?.0);
            let ex = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
            let class = w!("TaskListThumbnailWnd");
            let hwnd = CreateWindowExW(ex, class, w!(""), WS_POPUP, 0, 0, 1, 1, None, None, Some(hinst), None)?;
            let mut s = Self { hwnd, thumb: 0 };
            s.thumb = DwmRegisterThumbnail(hwnd, source)?;
            let size = DwmQueryThumbnailSourceSize(s.thumb)?;
            if size.cx < 200 || size.cy < 120 {
                return Err(Error::new(E_FAIL, "no remembered picture"));
            }
            SetWindowPos(hwnd, None, -size.cx - 20000, 0, size.cx, size.cy, SWP_NOACTIVATE | SWP_NOZORDER)?;
            let props = DWM_THUMBNAIL_PROPERTIES {
                dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_OPACITY,
                rcDestination: RECT { left: 0, top: 0, right: size.cx, bottom: size.cy },
                opacity: 255,
                fVisible: true.into(),
                ..Default::default()
            };
            DwmUpdateThumbnailProperties(s.thumb, &props)?;
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            Ok(s)
        }
    }
}

impl Drop for StandIn {
    fn drop(&mut self) {
        unsafe {
            if self.thumb != 0 {
                let _ = DwmUnregisterThumbnail(self.thumb);
            }
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// Crops away the invisible DWM resize border when WGC includes GetWindowRect margins.
unsafe fn visible_crop(hwnd: HWND, cw: u32, ch: u32) -> (u32, u32, u32, u32) {
    let mut wr = RECT::default();
    let mut ef = RECT::default();
    let got_wr = GetWindowRect(hwnd, &mut wr).is_ok();
    let got_ef = DwmGetWindowAttribute(
        hwnd,
        DWMWA_EXTENDED_FRAME_BOUNDS,
        &mut ef as *mut RECT as *mut std::ffi::c_void,
        std::mem::size_of::<RECT>() as u32,
    )
    .is_ok();

    if !got_wr || !got_ef {
        return (0, 0, cw, ch);
    }

    let wr_w = (wr.right - wr.left).max(0);
    let wr_h = (wr.bottom - wr.top).max(0);
    let ef_w = (ef.right - ef.left).max(0);
    let ef_h = (ef.bottom - ef.top).max(0);
    let lp = (ef.left - wr.left).max(0) as u32;
    let tp = (ef.top - wr.top).max(0) as u32;
    let rp = (wr.right - ef.right).max(0) as u32;
    let bp = (wr.bottom - ef.bottom).max(0) as u32;

    let (x0, x1) = if lp + rp > 0
        && (cw as i32 - wr_w).abs() < (cw as i32 - ef_w).abs()
        && cw > lp + rp
    {
        (lp, cw - rp)
    } else {
        (0, cw)
    };
    let (y0, y1) = if tp + bp > 0
        && (ch as i32 - wr_h).abs() < (ch as i32 - ef_h).abs()
        && ch > tp + bp
    {
        (tp, ch - bp)
    } else {
        (0, ch)
    };
    (x0, y0, x1, y1)
}

pub unsafe fn make_mip_tex(
    device: &ID3D11Device,
    width: u32,
    height: u32,
) -> Result<(ID3D11Texture2D, ID3D11ShaderResourceView)> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width.max(1),
        Height: height.max(1),
        MipLevels: 0,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET).0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: D3D11_RESOURCE_MISC_GENERATE_MIPS.0 as u32,
    };
    let mut tex = None;
    device.CreateTexture2D(&desc, None, Some(&mut tex))?;
    let tex = tex.ok_or_else(|| Error::new(E_FAIL, "capture texture creation failed"))?;
    let mut srv = None;
    device.CreateShaderResourceView(&tex, None, Some(&mut srv))?;
    let srv = srv.ok_or_else(|| Error::new(E_FAIL, "capture SRV creation failed"))?;
    Ok((tex, srv))
}
