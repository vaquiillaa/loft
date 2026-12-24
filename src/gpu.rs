//! D3D11 + DirectComposition renderer, frozen desktop capture, and WIC wallpaper loader.
use std::ffi::c_void;
use std::time::{Duration, Instant};

use std::ffi::CStr;
use windows::core::{s, BOOL, Error, Interface, PCSTR, PCWSTR, Result};
use windows::Win32::Foundation::{E_FAIL, GENERIC_READ, HMODULE, HWND, RECT};
use windows::Win32::Graphics::Direct3D::Fxc::{D3DCompile, D3DCOMPILE_OPTIMIZATION_LEVEL3};
use windows::Win32::Graphics::Direct3D::{
    ID3DBlob, D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
    D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11BlendState, ID3D11Buffer, ID3D11Device, ID3D11DeviceContext,
    ID3D11PixelShader, ID3D11Query, ID3D11RasterizerState, ID3D11RenderTargetView,
    ID3D11SamplerState, ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader,
    D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE,
    D3D11_BLEND_DESC, D3D11_BLEND_INV_SRC_ALPHA, D3D11_BLEND_ONE, D3D11_BLEND_OP_ADD,
    D3D11_BOX, D3D11_BUFFER_DESC, D3D11_COLOR_WRITE_ENABLE_ALL, D3D11_COMPARISON_NEVER,
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CULL_NONE, D3D11_FILL_SOLID,
    D3D11_FILTER_ANISOTROPIC, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_QUERY_DESC,
    D3D11_QUERY_EVENT, D3D11_RASTERIZER_DESC, D3D11_RENDER_TARGET_BLEND_DESC,
    D3D11_RESOURCE_MISC_GENERATE_MIPS, D3D11_SAMPLER_DESC, D3D11_SDK_VERSION,
    D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC, D3D11_TEXTURE_ADDRESS_CLAMP,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_IMMUTABLE, D3D11_USAGE_STAGING, D3D11_VIEWPORT,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_MODE_ROTATION_IDENTITY,
    DXGI_MODE_ROTATION_UNSPECIFIED, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, IDXGIAdapter, IDXGIAdapter1, IDXGIDevice, IDXGIFactory2, IDXGIOutput1,
    IDXGIOutputDuplication, IDXGIResource, IDXGISwapChain1, DXGI_CREATE_FACTORY_FLAGS,
    DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_NOT_FOUND, DXGI_ERROR_WAIT_TIMEOUT,
    DXGI_OUTDUPL_FRAME_INFO, DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
    DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGRA, IWICBitmapSource, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapInterpolationModeHighQualityCubic,
    WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::WindowsAndMessaging::{
    SystemParametersInfoW, SPI_GETDESKWALLPAPER, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
};

const HLSL: &str = include_str!("scene.hlsl");

/// Matches `cbuffer F : register(b0)` in scene.hlsl (32 bytes).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct FrameCB {
    pub res: [f32; 2],
    pub look: [f32; 2],
    pub open: f32,
    pub t: f32,
    pub mouse: [f32; 2],
}

/// Matches `cbuffer C : register(b1)` in scene.hlsl (64 bytes).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct CardCB {
    pub at: [f32; 3],
    pub yaw: f32,
    pub size: [f32; 2],
    pub alpha: f32,
    pub hover: f32,
    pub src_uv: [f32; 2],
    pub radius: f32,
    pub live: f32,
    pub tint: [f32; 3],
    pub closing: f32,
}

pub struct DrawCard<'a> {
    pub cb: CardCB,
    pub srv: Option<&'a ID3D11ShaderResourceView>,
}

pub struct Gpu {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    output1: IDXGIOutput1,
    dup: Option<IDXGIOutputDuplication>,
    swapchain: Option<IDXGISwapChain1>,
    offscreen: Option<ID3D11Texture2D>,
    _dcomp: Option<IDCompositionDevice>,
    _target: Option<IDCompositionTarget>,
    _visual: Option<IDCompositionVisual>,
    backbuffer_rtv: ID3D11RenderTargetView,
    back_rtv: ID3D11RenderTargetView,
    back_srv: ID3D11ShaderResourceView,
    ui_tex: ID3D11Texture2D,
    ui_srv: ID3D11ShaderResourceView,
    frozen_tex: ID3D11Texture2D,
    frozen_srv: ID3D11ShaderResourceView,
    has_frozen: bool,
    wall_srv: ID3D11ShaderResourceView,
    fallback_wall_srv: ID3D11ShaderResourceView,
    wall_path: String,
    white_srv: ID3D11ShaderResourceView,
    vs_full: ID3D11VertexShader,
    vs_card: ID3D11VertexShader,
    ps_sky: ID3D11PixelShader,
    ps_card: ID3D11PixelShader,
    ps_compose: ID3D11PixelShader,
    cb_f: ID3D11Buffer,
    cb_c: ID3D11Buffer,
    smp: ID3D11SamplerState,
    rs: ID3D11RasterizerState,
    blend_card: ID3D11BlendState,
    event_query: ID3D11Query,
    w: u32,
    h: u32,
}

impl Gpu {
    /// Creates the D3D11 renderer. If `hwnd` is None, renders offscreen (using `offscreen_size` or the size of the monitor at `screen`).
    pub fn new(hwnd: Option<HWND>, screen: RECT, offscreen_size: Option<(u32, u32)>) -> Result<Self> {
        unsafe {
            let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
            let (adapter, output1, mut w, mut h) = find_output(&factory, screen)?;
            if let Some((ow, oh)) = offscreen_size {
                w = ow;
                h = oh;
            }

            let base_adapter: IDXGIAdapter = adapter.cast()?;
            let mut device = None;
            let mut ctx = None;
            D3D11CreateDevice(
                Some(&base_adapter),
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut ctx),
            )?;
            let device = device.ok_or_else(|| Error::new(E_FAIL, "D3D11 device missing"))?;
            let ctx = ctx.ok_or_else(|| Error::new(E_FAIL, "D3D11 context missing"))?;

            let (swapchain, offscreen, _dcomp, _target, _visual, backbuffer_rtv) = match hwnd {
                Some(hwnd) => {
                    let sc_desc = DXGI_SWAP_CHAIN_DESC1 {
                        Width: w,
                        Height: h,
                        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        Stereo: BOOL(0),
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                        BufferCount: 2,
                        Scaling: DXGI_SCALING_STRETCH,
                        SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                        AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                        Flags: 0,
                    };
                    let sc = factory.CreateSwapChainForComposition(&device, &sc_desc, None)?;
                    let dxgi_dev: IDXGIDevice = device.cast()?;
                    let dcomp: IDCompositionDevice = DCompositionCreateDevice(&dxgi_dev)?;
                    let target = dcomp.CreateTargetForHwnd(hwnd, true)?;
                    let visual = dcomp.CreateVisual()?;
                    visual.SetContent(&sc)?;
                    target.SetRoot(&visual)?;
                    dcomp.Commit()?;
                    let bb: ID3D11Texture2D = sc.GetBuffer(0)?;
                    let rtv = make_rtv(&device, &bb)?;
                    (Some(sc), None, Some(dcomp), Some(target), Some(visual), rtv)
                }
                None => {
                    let tex = make_tex(
                        &device,
                        w,
                        h,
                        1,
                        DXGI_FORMAT_B8G8R8A8_UNORM,
                        D3D11_USAGE_DEFAULT,
                        D3D11_BIND_RENDER_TARGET.0 as u32,
                        0,
                        None,
                    )?;
                    let rtv = make_rtv(&device, &tex)?;
                    (None, Some(tex), None, None, None, rtv)
                }
            };

            let back_tex = make_tex(
                &device,
                w,
                h,
                0,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                D3D11_USAGE_DEFAULT,
                (D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE).0 as u32,
                D3D11_RESOURCE_MISC_GENERATE_MIPS.0 as u32,
                None,
            )?;
            let back_rtv = make_rtv(&device, &back_tex)?;
            let back_srv = make_srv(&device, &back_tex)?;

            let ui_tex = make_tex(
                &device,
                w,
                h,
                1,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                D3D11_USAGE_DEFAULT,
                (D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE).0 as u32,
                0,
                None,
            )?;
            let ui_srv = make_srv(&device, &ui_tex)?;

            let frozen_tex = make_tex(
                &device,
                w,
                h,
                1,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                D3D11_USAGE_DEFAULT,
                D3D11_BIND_SHADER_RESOURCE.0 as u32,
                0,
                None,
            )?;
            let frozen_srv = make_srv(&device, &frozen_tex)?;

            // Fallback 1x1 wallpaper of RGB (0.6, 0.75, 0.95) in BGRA.
            let fallback_px: [u8; 4] = [242, 191, 153, 255];
            let fallback_wall_srv = make_1x1_srv(&device, fallback_px)?;
            let white_srv = make_1x1_srv(&device, [255, 255, 255, 255])?;

            // Compiled side by side: this is most of what opening from cold costs.
            let [vs_full_b, vs_card_b, ps_sky_b, ps_card_b, ps_comp_b] = std::thread::scope(|t| {
                [(c"full", c"vs_5_0"), (c"card", c"vs_5_0"), (c"sky", c"ps_5_0"), (c"card_ps", c"ps_5_0"), (c"compose", c"ps_5_0")]
                    .map(|(entry, target)| t.spawn(move || compile_shader(entry, target)))
                    .map(|job| job.join().unwrap_or_else(|_| Err(Error::new(E_FAIL, "shader thread"))))
            });
            let (vs_full_b, vs_card_b) = (vs_full_b?, vs_card_b?);
            let (ps_sky_b, ps_card_b, ps_comp_b) = (ps_sky_b?, ps_card_b?, ps_comp_b?);

            let vs_full = make_vs(&device, &vs_full_b)?;
            let vs_card = make_vs(&device, &vs_card_b)?;
            let ps_sky = make_ps(&device, &ps_sky_b)?;
            let ps_card = make_ps(&device, &ps_card_b)?;
            let ps_compose = make_ps(&device, &ps_comp_b)?;

            let cb_f = make_cb(&device, std::mem::size_of::<FrameCB>() as u32)?;
            let cb_c = make_cb(&device, std::mem::size_of::<CardCB>() as u32)?;

            let smp_desc = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_ANISOTROPIC,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                MipLODBias: 0.0,
                MaxAnisotropy: 8,
                ComparisonFunc: D3D11_COMPARISON_NEVER,
                BorderColor: [0.0; 4],
                MinLOD: 0.0,
                MaxLOD: f32::MAX,
            };
            let mut smp = None;
            device.CreateSamplerState(&smp_desc, Some(&mut smp))?;
            let smp = smp.ok_or_else(|| Error::new(E_FAIL, "Sampler creation failed"))?;

            let rs_desc = D3D11_RASTERIZER_DESC {
                FillMode: D3D11_FILL_SOLID,
                CullMode: D3D11_CULL_NONE,
                FrontCounterClockwise: BOOL(0),
                DepthBias: 0,
                DepthBiasClamp: 0.0,
                SlopeScaledDepthBias: 0.0,
                DepthClipEnable: BOOL(1),
                ScissorEnable: BOOL(0),
                MultisampleEnable: BOOL(0),
                AntialiasedLineEnable: BOOL(0),
            };
            let mut rs = None;
            device.CreateRasterizerState(&rs_desc, Some(&mut rs))?;
            let rs = rs.ok_or_else(|| Error::new(E_FAIL, "Rasterizer creation failed"))?;

            let mut bd = D3D11_BLEND_DESC::default();
            bd.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
                BlendEnable: BOOL(1),
                SrcBlend: D3D11_BLEND_ONE,
                DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
                BlendOp: D3D11_BLEND_OP_ADD,
                SrcBlendAlpha: D3D11_BLEND_ONE,
                DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA,
                BlendOpAlpha: D3D11_BLEND_OP_ADD,
                RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
            };
            let mut blend_card = None;
            device.CreateBlendState(&bd, Some(&mut blend_card))?;
            let blend_card = blend_card.ok_or_else(|| Error::new(E_FAIL, "Blend state failed"))?;

            let q_desc = D3D11_QUERY_DESC {
                Query: D3D11_QUERY_EVENT,
                MiscFlags: 0,
            };
            let mut event_query = None;
            device.CreateQuery(&q_desc, Some(&mut event_query))?;
            let event_query = event_query.ok_or_else(|| Error::new(E_FAIL, "Event query failed"))?;

            Ok(Self {
                device,
                ctx,
                output1,
                dup: None,
                swapchain,
                offscreen,
                _dcomp,
                _target,
                _visual,
                backbuffer_rtv,
                back_rtv,
                back_srv,
                ui_tex,
                ui_srv,
                frozen_tex,
                frozen_srv,
                has_frozen: false,
                wall_srv: fallback_wall_srv.clone(),
                fallback_wall_srv,
                wall_path: String::new(),
                white_srv,
                vs_full,
                vs_card,
                ps_sky,
                ps_card,
                ps_compose,
                cb_f,
                cb_c,
                smp,
                rs,
                blend_card,
                event_query,
                w,
                h,
            })
        }
    }

    pub fn size(&self) -> [f32; 2] {
        [self.w as f32, self.h as f32]
    }

    pub fn device(&self) -> &ID3D11Device {
        &self.device
    }

    pub fn context(&self) -> &ID3D11DeviceContext {
        &self.ctx
    }

    pub fn ui_texture(&self) -> &ID3D11Texture2D {
        &self.ui_tex
    }

    /// Captures one frozen desktop frame via DXGI duplication; keeps duplication alive until released.
    pub fn capture_frozen_desktop(&mut self) {
        self.has_frozen = false;
        unsafe {
            // A turned monitor is duplicated lying down: better no picture than a sideways one.
            let upright = self.output1.GetDesc().is_ok_and(|d| matches!(d.Rotation, DXGI_MODE_ROTATION_IDENTITY | DXGI_MODE_ROTATION_UNSPECIFIED));
            if self.dup.is_none() && upright {
                self.dup = self.output1.DuplicateOutput(&self.device).ok();
            }
            let Some(dup) = self.dup.as_ref() else {
                return;
            };

            let start = Instant::now();
            while start.elapsed() < Duration::from_millis(120) {
                let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
                let mut res: Option<IDXGIResource> = None;
                match dup.AcquireNextFrame(30, &mut info, &mut res) {
                    Ok(()) => {
                        if let Some(res) = res {
                            if let Ok(tex) = res.cast::<ID3D11Texture2D>() {
                                let mut desc = D3D11_TEXTURE2D_DESC::default();
                                tex.GetDesc(&mut desc);
                                let cw = desc.Width.min(self.w);
                                let ch = desc.Height.min(self.h);
                                if cw > 0 && ch > 0 {
                                    let region = D3D11_BOX {
                                        left: 0,
                                        top: 0,
                                        front: 0,
                                        right: cw,
                                        bottom: ch,
                                        back: 1,
                                    };
                                    self.ctx.CopySubresourceRegion(
                                        &self.frozen_tex,
                                        0,
                                        0,
                                        0,
                                        0,
                                        &tex,
                                        0,
                                        Some(&region),
                                    );
                                    self.has_frozen = true;
                                }
                            }
                        }
                        let _ = dup.ReleaseFrame();
                        if self.has_frozen && info.LastPresentTime != 0 {
                            return;
                        }
                    }
                    Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => continue,
                    Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                        self.dup = None;
                        return;
                    }
                    Err(_) => return,
                }
            }
        }
    }

    /// Copy of one window as it looks on the frozen desktop; None if it is partly off screen.
    pub fn snapshot(&self, p: &crate::layout::Pose) -> Option<ID3D11ShaderResourceView> {
        let (l, t) = ((p.x - p.w / 2.0).round(), (p.y - p.h / 2.0).round());
        if !self.has_frozen || l < 0.0 || t < 0.0 || l + p.w > self.w as f32 || t + p.h > self.h as f32 {
            return None;
        }
        let (l, t, w, h) = (l as u32, t as u32, p.w as u32, p.h as u32);
        unsafe {
            let tex = crate::capture::make_mip_tex(&self.device, w, h).ok()?;
            let region = D3D11_BOX { left: l, top: t, front: 0, right: l + w, bottom: t + h, back: 1 };
            self.ctx.CopySubresourceRegion(&tex.0, 0, 0, 0, 0, &self.frozen_tex, 0, Some(&region));
            self.ctx.GenerateMips(&tex.1);
            Some(tex.1)
        }
    }

    /// Drops DXGI desktop duplication so nothing is held while Loft is hidden.
    pub fn release_duplication(&mut self) {
        self.dup = None;
    }

    /// Reloads the user's wallpaper with WIC if its path changed; falls back to a solid sky pixel.
    pub fn refresh_wallpaper(&mut self) {
        let path = read_wallpaper_path();
        if path == self.wall_path && !path.is_empty() {
            return;
        }
        self.wall_path = path.clone();
        if path.is_empty() {
            self.wall_srv = self.fallback_wall_srv.clone();
            return;
        }
        match decode_wallpaper_wic(&path).and_then(|(w, h, px)| self.create_pic_texture(w, h, &px))
        {
            Ok(srv) => self.wall_srv = srv,
            Err(_) => self.wall_srv = self.fallback_wall_srv.clone(),
        }
    }

    /// Uploads a static BGRA wallpaper with mipmaps (used by --demo).
    pub fn set_static_wallpaper(&mut self, w: u32, h: u32, bgra: &[u8]) -> Result<()> {
        self.wall_srv = self.create_pic_texture(w, h, bgra)?;
        Ok(())
    }

    /// Uploads a static BGRA frozen desktop picture (used by --demo).
    pub fn set_static_frozen(&mut self, w: u32, h: u32, bgra: &[u8]) {
        if w == self.w && h == self.h && bgra.len() == (w * h * 4) as usize {
            unsafe {
                self.ctx.UpdateSubresource(
                    &self.frozen_tex,
                    0,
                    None,
                    bgra.as_ptr() as *const c_void,
                    w * 4,
                    0,
                );
            }
            self.has_frozen = true;
        }
    }

    /// Creates a mipmapped BGRA texture from CPU pixels and returns its SRV.
    pub fn create_pic_texture(
        &self,
        w: u32,
        h: u32,
        bgra: &[u8],
    ) -> Result<ID3D11ShaderResourceView> {
        unsafe {
            let tex = make_tex(
                &self.device,
                w,
                h,
                0,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                D3D11_USAGE_DEFAULT,
                (D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET).0 as u32,
                D3D11_RESOURCE_MISC_GENERATE_MIPS.0 as u32,
                None,
            )?;
            let srv = make_srv(&self.device, &tex)?;
            self.ctx.UpdateSubresource(
                &tex,
                0,
                None,
                bgra.as_ptr() as *const c_void,
                w * 4,
                0,
            );
            self.ctx.GenerateMips(&srv);
            Ok(srv)
        }
    }

    /// Renders sky, sorted cards, mipmaps `back`, composes `ui` over `back`, and presents.
    pub fn draw(&self, frame: &FrameCB, cards: &[DrawCard<'_>]) -> Result<()> {
        unsafe {
            self.ctx.UpdateSubresource(
                &self.cb_f,
                0,
                None,
                frame as *const FrameCB as *const c_void,
                0,
                0,
            );

            let vp = D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: self.w as f32,
                Height: self.h as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            self.ctx.RSSetViewports(Some(&[vp]));
            self.ctx.RSSetState(&self.rs);
            self.ctx.PSSetSamplers(0, Some(&[Some(self.smp.clone())]));
            self.ctx.VSSetConstantBuffers(0, Some(&[Some(self.cb_f.clone())]));
            self.ctx.PSSetConstantBuffers(0, Some(&[Some(self.cb_f.clone())]));

            // 1. Sky -> `back`
            self.ctx.OMSetRenderTargets(Some(&[Some(self.back_rtv.clone())]), None);
            self.ctx.OMSetBlendState(None, None, 0xFFFF_FFFF);
            self.ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            self.ctx.VSSetShader(&self.vs_full, None);
            self.ctx.PSSetShader(&self.ps_sky, None);
            let desk = if self.has_frozen { &self.frozen_srv } else { &self.wall_srv };
            self.ctx.PSSetShaderResources(
                0,
                Some(&[Some(desk.clone()), Some(self.wall_srv.clone())]),
            );
            self.ctx.Draw(3, 0);
            self.ctx.PSSetShaderResources(0, Some(&[None, None]));

            // 2. Cards back-to-front -> `back`
            self.ctx.OMSetBlendState(&self.blend_card, None, 0xFFFF_FFFF);
            self.ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            self.ctx.VSSetShader(&self.vs_card, None);
            self.ctx.PSSetShader(&self.ps_card, None);
            self.ctx.VSSetConstantBuffers(1, Some(&[Some(self.cb_c.clone())]));
            self.ctx.PSSetConstantBuffers(1, Some(&[Some(self.cb_c.clone())]));

            for card in cards {
                if card.cb.alpha <= 0.001 {
                    continue;
                }
                self.ctx.UpdateSubresource(
                    &self.cb_c,
                    0,
                    None,
                    &card.cb as *const CardCB as *const c_void,
                    0,
                    0,
                );
                let pic = card.srv.unwrap_or(&self.white_srv);
                self.ctx.PSSetShaderResources(0, Some(&[Some(pic.clone())]));
                self.ctx.Draw(4, 0);
            }
            self.ctx.PSSetShaderResources(0, Some(&[None]));
            self.ctx.OMSetRenderTargets(Some(&[None]), None);

            // 3. Mipmap `back` and compose `ui` over `back` -> backbuffer
            self.ctx.GenerateMips(&self.back_srv);
            self.ctx.OMSetRenderTargets(Some(&[Some(self.backbuffer_rtv.clone())]), None);
            self.ctx.OMSetBlendState(None, None, 0xFFFF_FFFF);
            self.ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            self.ctx.VSSetShader(&self.vs_full, None);
            self.ctx.PSSetShader(&self.ps_compose, None);
            self.ctx.PSSetShaderResources(
                2,
                Some(&[Some(self.ui_srv.clone()), Some(self.back_srv.clone())]),
            );
            self.ctx.Draw(3, 0);
            self.ctx.PSSetShaderResources(2, Some(&[None, None]));
            self.ctx.OMSetRenderTargets(Some(&[None]), None);

            if let Some(ref sc) = self.swapchain {
                sc.Present(1, DXGI_PRESENT(0)).ok()?;
            }
        }
        Ok(())
    }

    pub fn finish_gpu(&self) -> Result<()> {
        unsafe {
            self.ctx.End(&self.event_query);
            self.ctx.Flush();
            let mut done = BOOL(0);
            loop {
                let res = self.ctx.GetData(
                    &self.event_query,
                    Some(&mut done as *mut BOOL as *mut c_void),
                    std::mem::size_of::<BOOL>() as u32,
                    0,
                );
                if res.is_ok() && done.as_bool() {
                    break;
                }
                if let Err(e) = res {
                    return Err(e);
                }
                std::thread::yield_now();
            }
        }
        Ok(())
    }

    pub fn save_bmp(&self, path: &str) -> Result<()> {
        let target = self
            .offscreen
            .as_ref()
            .ok_or_else(|| Error::new(E_FAIL, "save_bmp requires offscreen target"))?;

        unsafe {
            let staging = make_tex(
                &self.device,
                self.w,
                self.h,
                1,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                D3D11_USAGE_STAGING,
                0,
                0,
                None,
            )?;
            self.ctx.CopyResource(&staging, target);

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;

            let row_bytes = (self.w * 4) as usize;
            let img_bytes = row_bytes * self.h as usize;
            let file_size = 54 + img_bytes;
            let mut out = Vec::with_capacity(file_size);

            out.extend_from_slice(b"BM");
            out.extend_from_slice(&(file_size as u32).to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&54u32.to_le_bytes());

            out.extend_from_slice(&40u32.to_le_bytes());
            out.extend_from_slice(&(self.w as i32).to_le_bytes());
            out.extend_from_slice(&(-(self.h as i32)).to_le_bytes());
            out.extend_from_slice(&1u16.to_le_bytes());
            out.extend_from_slice(&32u16.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&(img_bytes as u32).to_le_bytes());
            out.extend_from_slice(&0i32.to_le_bytes());
            out.extend_from_slice(&0i32.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());

            let base = mapped.pData as *const u8;
            let pitch = mapped.RowPitch as usize;
            for y in 0..self.h as usize {
                let row = std::slice::from_raw_parts(base.add(y * pitch), row_bytes);
                out.extend_from_slice(row);
            }
            self.ctx.Unmap(&staging, 0);

            std::fs::write(path, out).map_err(|e| Error::new(E_FAIL, e.to_string()))?;
        }
        Ok(())
    }
}

fn read_wallpaper_path() -> String {
    let mut buf = vec![0u16; 512];
    unsafe {
        if SystemParametersInfoW(
            SPI_GETDESKWALLPAPER,
            buf.len() as u32,
            Some(buf.as_mut_ptr() as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_err()
        {
            return String::new();
        }
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end]).trim().to_string()
}

fn decode_wallpaper_wic(path: &str) -> Result<(u32, u32, Vec<u8>)> {
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let wic: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let decoder = wic.CreateDecoderFromFilename(
            PCWSTR(wide.as_ptr()),
            None,
            GENERIC_READ,
            WICDecodeMetadataCacheOnDemand,
        )?;
        let frame = decoder.GetFrame(0)?;
        let (mut w, mut h) = (0u32, 0u32);
        frame.GetSize(&mut w, &mut h)?;
        if w == 0 || h == 0 {
            return Err(Error::new(E_FAIL, "Wallpaper has zero size"));
        }

        let (out_w, out_h, source): (u32, u32, IWICBitmapSource) = if w > 1024 {
            let nw = 1024u32;
            let nh = ((h as u64 * nw as u64) / w as u64).max(1) as u32;
            let scaler = wic.CreateBitmapScaler()?;
            scaler.Initialize(&frame, nw, nh, WICBitmapInterpolationModeHighQualityCubic)?;
            (nw, nh, scaler.cast()?)
        } else {
            (w, h, frame.cast()?)
        };

        let conv = wic.CreateFormatConverter()?;
        conv.Initialize(
            &source,
            &GUID_WICPixelFormat32bppBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )?;
        let stride = out_w * 4;
        let mut pixels = vec![0u8; (stride * out_h) as usize];
        conv.CopyPixels(std::ptr::null(), stride, &mut pixels)?;
        Ok((out_w, out_h, pixels))
    }
}

unsafe fn find_output(
    factory: &IDXGIFactory2,
    screen: RECT,
) -> Result<(IDXGIAdapter1, IDXGIOutput1, u32, u32)> {
    let mut ai = 0;
    loop {
        let adapter = match factory.EnumAdapters1(ai) {
            Ok(a) => a,
            Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
            Err(e) => return Err(e),
        };
        let mut oi = 0;
        loop {
            let output = match adapter.EnumOutputs(oi) {
                Ok(o) => o,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(e) => return Err(e),
            };
            let desc = output.GetDesc()?;
            let rc = desc.DesktopCoordinates;
            if rc == screen {
                let w = (rc.right - rc.left) as u32;
                let h = (rc.bottom - rc.top) as u32;
                return Ok((adapter, output.cast()?, w, h));
            }
            oi += 1;
        }
        ai += 1;
    }
    Err(Error::new(E_FAIL, "Monitor output not found"))
}

unsafe fn make_tex(
    device: &ID3D11Device,
    width: u32,
    height: u32,
    mips: u32,
    format: DXGI_FORMAT,
    usage: windows::Win32::Graphics::Direct3D11::D3D11_USAGE,
    bind: u32,
    misc: u32,
    init: Option<*const D3D11_SUBRESOURCE_DATA>,
) -> Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width.max(1),
        Height: height.max(1),
        MipLevels: mips,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: usage,
        BindFlags: bind,
        CPUAccessFlags: if usage == D3D11_USAGE_STAGING {
            D3D11_CPU_ACCESS_READ.0 as u32
        } else {
            0
        },
        MiscFlags: misc,
    };
    let mut tex = None;
    device.CreateTexture2D(&desc, init, Some(&mut tex))?;
    tex.ok_or_else(|| Error::new(E_FAIL, "CreateTexture2D returned null"))
}

unsafe fn make_1x1_srv(device: &ID3D11Device, bgra: [u8; 4]) -> Result<ID3D11ShaderResourceView> {
    let init = D3D11_SUBRESOURCE_DATA {
        pSysMem: bgra.as_ptr() as *const c_void,
        SysMemPitch: 4,
        SysMemSlicePitch: 0,
    };
    let tex = make_tex(
        device,
        1,
        1,
        1,
        DXGI_FORMAT_B8G8R8A8_UNORM,
        D3D11_USAGE_IMMUTABLE,
        D3D11_BIND_SHADER_RESOURCE.0 as u32,
        0,
        Some(&init),
    )?;
    make_srv(device, &tex)
}

unsafe fn make_rtv(device: &ID3D11Device, tex: &ID3D11Texture2D) -> Result<ID3D11RenderTargetView> {
    let mut rtv = None;
    device.CreateRenderTargetView(tex, None, Some(&mut rtv))?;
    rtv.ok_or_else(|| Error::new(E_FAIL, "CreateRenderTargetView returned null"))
}

unsafe fn make_srv(
    device: &ID3D11Device,
    tex: &ID3D11Texture2D,
) -> Result<ID3D11ShaderResourceView> {
    let mut srv = None;
    device.CreateShaderResourceView(tex, None, Some(&mut srv))?;
    srv.ok_or_else(|| Error::new(E_FAIL, "CreateShaderResourceView returned null"))
}

unsafe fn make_cb(device: &ID3D11Device, bytes: u32) -> Result<ID3D11Buffer> {
    let desc = D3D11_BUFFER_DESC {
        ByteWidth: bytes,
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
        StructureByteStride: 0,
    };
    let mut buf = None;
    device.CreateBuffer(&desc, None, Some(&mut buf))?;
    buf.ok_or_else(|| Error::new(E_FAIL, "Constant buffer creation failed"))
}

unsafe fn compile_shader(entry: &CStr, target: &CStr) -> Result<Vec<u8>> {
    let mut code = None;
    let mut errs = None;
    let res = D3DCompile(
        HLSL.as_ptr() as *const c_void,
        HLSL.len(),
        s!("scene.hlsl"),
        None,
        None,
        PCSTR(entry.as_ptr().cast()),
        PCSTR(target.as_ptr().cast()),
        D3DCOMPILE_OPTIMIZATION_LEVEL3,
        0,
        &mut code,
        Some(&mut errs),
    );
    if let Err(e) = res {
        if let Some(blob) = errs {
            let msg = String::from_utf8_lossy(blob_bytes(&blob)).into_owned();
            return Err(Error::new(e.code(), msg));
        }
        return Err(e);
    }
    code.map(|blob| blob_bytes(&blob).to_vec()).ok_or_else(|| Error::new(E_FAIL, "D3DCompile returned no bytecode"))
}

unsafe fn make_vs(device: &ID3D11Device, code: &[u8]) -> Result<ID3D11VertexShader> {
    let mut vs = None;
    device.CreateVertexShader(code, None, Some(&mut vs))?;
    vs.ok_or_else(|| Error::new(E_FAIL, "Vertex shader creation failed"))
}

unsafe fn make_ps(device: &ID3D11Device, code: &[u8]) -> Result<ID3D11PixelShader> {
    let mut ps = None;
    device.CreatePixelShader(code, None, Some(&mut ps))?;
    ps.ok_or_else(|| Error::new(E_FAIL, "Pixel shader creation failed"))
}

unsafe fn blob_bytes(blob: &ID3DBlob) -> &[u8] {
    std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize())
}
