//! Direct2D / DirectWrite overlay layer (search pill, card titles, close badge, minimized icons, app capsules).
use std::collections::HashMap;
use std::ffi::c_void;

use windows::core::{w, Interface, Result};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_RECT_F,
    D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap1, ID2D1DeviceContext, ID2D1Factory1, ID2D1RenderTarget,
    ID2D1SolidColorBrush, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
    D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1,
    D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_ROUNDED_RECT, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, IDWriteTextLayout,
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_METRICS, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER,
    DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGISurface};

use crate::apps::{AppResult, APP_ICON_SIZE};
use crate::layout::{self, Pose};
use crate::windows_list::ICON_SIZE;

const INK_R: f32 = 0x1B as f32 / 255.0;
const INK_G: f32 = 0x2A as f32 / 255.0;
const INK_B: f32 = 0x41 as f32 / 255.0;

pub struct UiCard<'a> {
    pub id: u64,
    pub pose: Pose,
    pub title: &'a str,
    pub icon: &'a [u8],
    pub minimized: bool,
    /// 0 while the card is flying, 1 once it is in place: titles never cross in mid-air.
    pub label: f32,
    pub hovered: bool,
    pub selected: bool,
}

pub struct UiFrame<'a> {
    pub res: [f32; 2],
    pub look: [f32; 2],
    pub open: f32,
    pub query: &'a str,
    pub caret_on: bool,
    pub cards: &'a [UiCard<'a>],
    pub apps: &'a [AppResult],
    pub selected_app: Option<usize>,
    pub empty_results: bool,
}

#[derive(PartialEq)]
struct CardSig {
    id: u64,
    x: i32,
    y: i32,
    z: i32,
    w: i32,
    h: i32,
    yaw: i32,
    alpha: i32,
    hovered: bool,
    selected: bool,
}

#[derive(PartialEq)]
struct FrameSig {
    open: i32,
    look_x: i32,
    look_y: i32,
    query: String,
    caret_on: bool,
    selected_app: Option<usize>,
    empty_results: bool,
    cards: Vec<CardSig>,
    app_names: Vec<String>,
}

pub struct Ui {
    ctx: ID2D1DeviceContext,
    rt: ID2D1RenderTarget,
    _target: ID2D1Bitmap1,
    dw: IDWriteFactory,
    brush: ID2D1SolidColorBrush,
    fmt_search: IDWriteTextFormat,
    fmt_icon_search: IDWriteTextFormat,
    fmt_icon_close: IDWriteTextFormat,
    fmt_title: IDWriteTextFormat,
    fmt_app: IDWriteTextFormat,
    fmt_empty: IDWriteTextFormat,
    card_icons: HashMap<u64, ID2D1Bitmap1>,
    app_icons: HashMap<String, ID2D1Bitmap1>,
    last_sig: Option<FrameSig>,
}

impl Ui {
    pub fn new(device: &ID3D11Device, ui_tex: &ID3D11Texture2D, res: [f32; 2]) -> Result<Self> {
        let u = res[1] / 1200.0;
        unsafe {
            let d2d_factory: ID2D1Factory1 =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dxgi_dev: IDXGIDevice = device.cast()?;
            let d2d_dev = d2d_factory.CreateDevice(&dxgi_dev)?;
            let ctx = d2d_dev.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            let rt: ID2D1RenderTarget = ctx.cast()?;

            let surf: IDXGISurface = ui_tex.cast()?;
            let target_props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                ..Default::default()
            };
            let target = ctx.CreateBitmapFromDxgiSurface(&surf, Some(&target_props))?;
            ctx.SetTarget(&target);
            ctx.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);

            let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let brush = ctx.CreateSolidColorBrush(
                &D2D1_COLOR_F {
                    r: 1.0,
                    g: 1.0,
                    b: 1.0,
                    a: 1.0,
                },
                None,
            )?;

            let fmt_search = make_format(
                &dw,
                w!("Loft Own"),
                DWRITE_FONT_WEIGHT_NORMAL,
                22.0 * u,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                false,
            )?;
            let fmt_icon_search = make_format(
                &dw,
                w!("Segoe Fluent Icons"),
                DWRITE_FONT_WEIGHT_NORMAL,
                20.0 * u,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                false,
            )?;
            let fmt_icon_close = make_format(
                &dw,
                w!("Segoe Fluent Icons"),
                DWRITE_FONT_WEIGHT_NORMAL,
                12.0 * u,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                false,
            )?;
            let fmt_title = make_format(
                &dw,
                w!("Loft Own"),
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                16.0 * u,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                true,
            )?;
            let fmt_app = make_format(
                &dw,
                w!("Loft Own"),
                DWRITE_FONT_WEIGHT_MEDIUM,
                17.0 * u,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                true,
            )?;
            let fmt_empty = make_format(
                &dw,
                w!("Loft Own"),
                DWRITE_FONT_WEIGHT_NORMAL,
                26.0 * u,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                false,
            )?;

            Ok(Self {
                ctx,
                rt,
                _target: target,
                dw,
                brush,
                fmt_search,
                fmt_icon_search,
                fmt_icon_close,
                fmt_title,
                fmt_app,
                fmt_empty,
                card_icons: HashMap::new(),
                app_icons: HashMap::new(),
                last_sig: None,
            })
        }
    }

    pub fn clear_card_icons(&mut self) {
        self.card_icons.clear();
        self.last_sig = None;
    }

    /// Computes hit-test rects `[left, top, right, bottom]` for the bottom row of app capsules.
    pub fn app_capsule_rects(&self, apps: &[AppResult], res: [f32; 2]) -> Vec<[f32; 4]> {
        if apps.is_empty() {
            return Vec::new();
        }
        let u = res[1] / 1200.0;
        let cap_h = 60.0 * u;
        let gap = 12.0 * u;
        let icon_sz = 36.0 * u;
        let pad_l = 14.0 * u;
        let pad_r = 20.0 * u;
        let icon_gap = 10.0 * u;
        let max_total = res[0] * 0.90;
        let max_each = ((max_total - gap * (apps.len() as f32 - 1.0)) / apps.len() as f32)
            .clamp(120.0 * u, 280.0 * u);

        let mut widths = Vec::with_capacity(apps.len());
        for app in apps {
            let max_text = (max_each - pad_l - icon_sz - icon_gap - pad_r).max(32.0 * u);
            let tw = unsafe {
                measure_width(&self.dw, &self.fmt_app, &app.name, max_text, cap_h).unwrap_or(max_text)
            };
            widths.push((pad_l + icon_sz + icon_gap + tw.min(max_text) + pad_r).min(max_each));
        }

        let total_w: f32 = widths.iter().sum::<f32>() + gap * (apps.len() as f32 - 1.0);
        let mut x = (res[0] - total_w) * 0.5;
        let cy = res[1] - 92.0 * u;
        let mut out = Vec::with_capacity(apps.len());
        for w in widths {
            out.push([x, cy - cap_h * 0.5, x + w, cy + cap_h * 0.5]);
            x += w + gap;
        }
        out
    }

    /// Redraws the Direct2D UI layer only when its content or layout changed.
    pub fn draw(&mut self, frame: &UiFrame<'_>) -> Result<()> {
        let sig = compute_sig(frame);
        if self.last_sig.as_ref() == Some(&sig) {
            return Ok(());
        }

        // Upload any missing icon bitmaps before BeginDraw.
        for c in frame.cards {
            if !c.icon.is_empty() && !self.card_icons.contains_key(&c.id) {
                if let Ok(bmp) = unsafe { upload_bgra(&self.ctx, c.icon, ICON_SIZE, ICON_SIZE) } {
                    self.card_icons.insert(c.id, bmp);
                }
            }
        }
        for a in frame.apps {
            if !a.icon.is_empty() && !self.app_icons.contains_key(&a.aumid) {
                if let Ok(bmp) =
                    unsafe { upload_bgra(&self.ctx, &a.icon, APP_ICON_SIZE, APP_ICON_SIZE) }
                {
                    self.app_icons.insert(a.aumid.clone(), bmp);
                }
            }
        }

        let app_rects = self.app_capsule_rects(frame.apps, frame.res);

        let u = frame.res[1] / 1200.0;
        let fade = frame.open.clamp(0.0, 1.0);
        let slide = (1.0 - fade) * 14.0 * u;

        unsafe {
            self.ctx.BeginDraw();
            self.ctx.Clear(Some(&D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            }));

            if fade > 0.002 {
                // 1. Card icons (minimized), card titles, and hovered close badge.
                for c in frame.cards {
                    if c.pose.alpha <= 0.005 {
                        continue;
                    }
                    let op = (c.pose.alpha * fade * c.label).clamp(0.0, 1.0);
                    let (center, scale) =
                        layout::project([c.pose.x, c.pose.y, c.pose.z], frame.look, frame.res);

                    // Minimized card: centered 96u icon scaled by projected scale & alpha.
                    if c.minimized {
                        if let Some(bmp) = self.card_icons.get(&c.id) {
                            let sz = (84.0 * u * scale)
                                .min(c.pose.w.min(c.pose.h) * 0.72 * scale)
                                .max(1.0);
                            let dst = D2D_RECT_F {
                                left: center[0] - sz * 0.5,
                                top: center[1] - sz * 0.5,
                                right: center[0] + sz * 0.5,
                                bottom: center[1] + sz * 0.5,
                            };
                            self.rt.DrawBitmap(
                                bmp,
                                Some(&dst),
                                c.pose.alpha.clamp(0.0, 1.0),
                                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                                None,
                            );
                        }
                    }

                    // Title + 24u icon centered 16u below projected bottom edge.
                    let (tl, tr, bl, br) = card_corners(&c.pose, frame.look, frame.res);
                    let proj_w = (tr[0] - tl[0]).abs().max((br[0] - bl[0]).abs()).max(40.0 * u);
                    let bottom_y = bl[1].max(br[1]);
                    let label_y = bottom_y + 16.0 * u + slide;
                    let row_h = 26.0 * u;
                    let icon_sz = 24.0 * u;
                    let icon_gap = 8.0 * u;
                    let bmp = self.card_icons.get(&c.id);
                    let text_max_w = if bmp.is_some() {
                        (proj_w - icon_sz - icon_gap).max(24.0 * u)
                    } else {
                        proj_w
                    };

                    if let Ok((tl_layout, tw)) =
                        make_layout(&self.dw, &self.fmt_title, c.title, text_max_w, row_h)
                    {
                        let shown_w = tw.min(text_max_w);
                        let block_w =
                            if bmp.is_some() { icon_sz + icon_gap } else { 0.0 } + shown_w;
                        let mut x = center[0] - block_w * 0.5;
                        if let Some(bmp) = bmp {
                            let dst = D2D_RECT_F {
                                left: x,
                                top: label_y + (row_h - icon_sz) * 0.5,
                                right: x + icon_sz,
                                bottom: label_y + (row_h + icon_sz) * 0.5,
                            };
                            self.rt.DrawBitmap(
                                bmp,
                                Some(&dst),
                                op,
                                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                                None,
                            );
                            x += icon_sz + icon_gap;
                        }
                        let text_alpha = if c.hovered || c.selected { op } else { op * 0.72 };
                        self.brush.SetColor(&ink(text_alpha));
                        self.ctx.DrawTextLayout(
                            windows_numerics::Vector2 { X: x, Y: label_y },
                            &tl_layout,
                            &self.brush,
                            D2D1_DRAW_TEXT_OPTIONS_CLIP,
                        );
                    }

                    // Hovered card: 34u round close button at projected top-right corner.
                    if c.hovered && op > 0.01 {
                        let (bc, r) = close_button(&c.pose, frame.look, frame.res);
                        let ell = D2D1_ELLIPSE {
                            point: windows_numerics::Vector2 { X: bc[0], Y: bc[1] },
                            radiusX: r,
                            radiusY: r,
                        };
                        self.brush.SetColor(&white(0.90 * op));
                        self.ctx.FillEllipse(&ell, &self.brush);
                        self.brush.SetColor(&ink(0.14 * op));
                        self.ctx.DrawEllipse(&ell, &self.brush, 1.0, None);
                        if let Ok((gl, _)) = make_layout(
                            &self.dw,
                            &self.fmt_icon_close,
                            "\u{E8BB}",
                            r * 2.0,
                            r * 2.0,
                        ) {
                            self.brush.SetColor(&ink(0.88 * op));
                            self.ctx.DrawTextLayout(
                                windows_numerics::Vector2 {
                                    X: bc[0] - r,
                                    Y: bc[1] - r,
                                },
                                &gl,
                                &self.brush,
                                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                            );
                        }
                    }
                }

                // 2. Search pill centered at (res.x / 2, 92u + slide), 620u x 60u.
                let pr = pill_rect(frame.res);
                let pill_box = D2D_RECT_F {
                    left: pr[0],
                    top: pr[1] + slide,
                    right: pr[2],
                    bottom: pr[3] + slide,
                };
                let pill_r = (pr[3] - pr[1]) * 0.5;
                let pill_rr = D2D1_ROUNDED_RECT {
                    rect: pill_box,
                    radiusX: pill_r,
                    radiusY: pill_r,
                };
                self.brush.SetColor(&white(0.55 * fade));
                self.ctx.FillRoundedRectangle(&pill_rr, &self.brush);
                self.brush.SetColor(&white(0.80 * fade));
                self.ctx.DrawRoundedRectangle(&pill_rr, &self.brush, 1.0, None);

                // Magnifier glyph U+E721.
                let icon_box_w = 28.0 * u;
                if let Ok((mag, _)) = make_layout(
                    &self.dw,
                    &self.fmt_icon_search,
                    "\u{E721}",
                    icon_box_w,
                    pill_box.bottom - pill_box.top,
                ) {
                    self.brush.SetColor(&ink(0.70 * fade));
                    self.ctx.DrawTextLayout(
                        windows_numerics::Vector2 {
                            X: pill_box.left + 18.0 * u,
                            Y: pill_box.top,
                        },
                        &mag,
                        &self.brush,
                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                    );
                }

                // Query or placeholder + blinking caret.
                let text_x = pill_box.left + 56.0 * u;
                let avail_w = (pill_box.right - 22.0 * u - text_x).max(40.0 * u);
                let pill_h = pill_box.bottom - pill_box.top;

                let caret_x = if frame.query.is_empty() {
                    if let Ok((ph, _)) = make_layout(
                        &self.dw,
                        &self.fmt_search,
                        "Find a window or open an app",
                        avail_w,
                        pill_h,
                    ) {
                        self.brush.SetColor(&ink(0.55 * fade));
                        self.ctx.DrawTextLayout(
                            windows_numerics::Vector2 {
                                X: text_x,
                                Y: pill_box.top,
                            },
                            &ph,
                            &self.brush,
                            D2D1_DRAW_TEXT_OPTIONS_CLIP,
                        );
                    }
                    text_x
                } else {
                    let display = fit_left_ellipsis(&self.dw, &self.fmt_search, frame.query, avail_w, pill_h);
                    let mut end_w = 0.0f32;
                    if let Ok((ql, w_trail)) =
                        make_layout_trailing(&self.dw, &self.fmt_search, &display, avail_w, pill_h)
                    {
                        self.brush.SetColor(&ink(fade));
                        self.ctx.DrawTextLayout(
                            windows_numerics::Vector2 {
                                X: text_x,
                                Y: pill_box.top,
                            },
                            &ql,
                            &self.brush,
                            D2D1_DRAW_TEXT_OPTIONS_CLIP,
                        );
                        end_w = w_trail.min(avail_w);
                    }
                    text_x + end_w + 1.5 * u
                };

                if frame.caret_on {
                    let caret_h = 26.0 * u;
                    let caret_w = (2.0 * u).max(1.5);
                    let cy = (pill_box.top + pill_box.bottom) * 0.5;
                    self.brush.SetColor(&ink(0.88 * fade));
                    self.ctx.FillRectangle(
                        &D2D_RECT_F {
                            left: caret_x,
                            top: cy - caret_h * 0.5,
                            right: caret_x + caret_w,
                            bottom: cy + caret_h * 0.5,
                        },
                        &self.brush,
                    );
                }

                // 3. App results capsules at y = res.y - 92u.
                let icon_sz = 36.0 * u;
                let pad_l = 14.0 * u;
                let pad_r = 20.0 * u;
                let icon_gap = 10.0 * u;
                for (i, (app, r)) in frame.apps.iter().zip(app_rects.iter()).enumerate() {
                    let selected = frame.selected_app == Some(i);
                    let rect = D2D_RECT_F {
                        left: r[0],
                        top: r[1] + slide,
                        right: r[2],
                        bottom: r[3] + slide,
                    };
                    let cr = (rect.bottom - rect.top) * 0.5;
                    let rr = D2D1_ROUNDED_RECT {
                        rect,
                        radiusX: cr,
                        radiusY: cr,
                    };
                    self.brush
                        .SetColor(&white((if selected { 0.92 } else { 0.55 }) * fade));
                    self.ctx.FillRoundedRectangle(&rr, &self.brush);
                    self.brush
                        .SetColor(&white((if selected { 0.98 } else { 0.80 }) * fade));
                    self.ctx.DrawRoundedRectangle(&rr, &self.brush, 1.0, None);

                    if let Some(bmp) = self.app_icons.get(&app.aumid) {
                        let cy = (rect.top + rect.bottom) * 0.5;
                        let dst = D2D_RECT_F {
                            left: rect.left + pad_l,
                            top: cy - icon_sz * 0.5,
                            right: rect.left + pad_l + icon_sz,
                            bottom: cy + icon_sz * 0.5,
                        };
                        self.rt.DrawBitmap(
                            bmp,
                            Some(&dst),
                            fade,
                            D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                            None,
                        );
                    }

                    let tx = rect.left + pad_l + icon_sz + icon_gap;
                    let tw = (rect.right - pad_r - tx).max(20.0 * u);
                    if let Ok((al, _)) = make_layout(
                        &self.dw,
                        &self.fmt_app,
                        &app.name,
                        tw,
                        rect.bottom - rect.top,
                    ) {
                        self.brush.SetColor(&ink((if selected { 1.0 } else { 0.86 }) * fade));
                        self.ctx.DrawTextLayout(
                            windows_numerics::Vector2 { X: tx, Y: rect.top },
                            &al,
                            &self.brush,
                            D2D1_DRAW_TEXT_OPTIONS_CLIP,
                        );
                    }
                }

                // 4. Empty state: "Nothing called “<query>”" 26u.
                if frame.empty_results && !frame.query.trim().is_empty() {
                    let msg = format!("Nothing called \u{201C}{}\u{201D}", frame.query.trim());
                    let box_w = frame.res[0] * 0.72;
                    let box_h = 48.0 * u;
                    if let Ok((el, _)) =
                        make_layout(&self.dw, &self.fmt_empty, &msg, box_w, box_h)
                    {
                        self.brush.SetColor(&ink(0.78 * fade));
                        self.ctx.DrawTextLayout(
                            windows_numerics::Vector2 {
                                X: (frame.res[0] - box_w) * 0.5,
                                Y: frame.res[1] * 0.52 - box_h * 0.5 + slide,
                            },
                            &el,
                            &self.brush,
                            D2D1_DRAW_TEXT_OPTIONS_CLIP,
                        );
                    }
                }
            }

            self.ctx.EndDraw(None, None)?;
        }

        self.last_sig = Some(sig);
        Ok(())
    }
}

/// Search pill rect `[left, top, right, bottom]` at rest (`open = 1`).
pub fn pill_rect(res: [f32; 2]) -> [f32; 4] {
    let u = res[1] / 1200.0;
    let w = 620.0 * u;
    let h = 60.0 * u;
    let cx = res[0] * 0.5;
    let cy = 92.0 * u;
    [cx - w * 0.5, cy - h * 0.5, cx + w * 0.5, cy + h * 0.5]
}

/// Center and radius (`17u`, i.e. 34u diameter) of the close button at a card's projected top-right corner.
pub fn close_button(p: &Pose, look: [f32; 2], res: [f32; 2]) -> ([f32; 2], f32) {
    let u = res[1] / 1200.0;
    let (_, tr, _, _) = card_corners(p, look, res);
    (tr, 17.0 * u)
}

fn card_corners(p: &Pose, look: [f32; 2], res: [f32; 2]) -> ([f32; 2], [f32; 2], [f32; 2], [f32; 2]) {
    let (s, c) = p.yaw.sin_cos();
    let corner = |a: f32, b: f32| {
        layout::project(
            [
                p.x + a * p.w * 0.5 * c,
                p.y + b * p.h * 0.5,
                p.z + a * p.w * 0.5 * s,
            ],
            look,
            res,
        )
        .0
    };
    (
        corner(-1.0, -1.0),
        corner(1.0, -1.0),
        corner(-1.0, 1.0),
        corner(1.0, 1.0),
    )
}

fn ink(a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: INK_R,
        g: INK_G,
        b: INK_B,
        a: a.clamp(0.0, 1.0),
    }
}

fn white(a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: 1.0,
        g: 1.0,
        b: 1.0,
        a: a.clamp(0.0, 1.0),
    }
}

fn compute_sig(frame: &UiFrame<'_>) -> FrameSig {
    let q = |v: f32, scale: f32| (v * scale).round() as i32;
    FrameSig {
        open: q(frame.open, 500.0),
        look_x: q(frame.look[0], 2000.0),
        look_y: q(frame.look[1], 2000.0),
        query: frame.query.to_string(),
        caret_on: frame.caret_on,
        selected_app: frame.selected_app,
        empty_results: frame.empty_results,
        cards: frame
            .cards
            .iter()
            .map(|c| CardSig {
                id: c.id,
                x: q(c.pose.x, 4.0),
                y: q(c.pose.y, 4.0),
                z: q(c.pose.z, 4.0),
                w: q(c.pose.w, 4.0),
                h: q(c.pose.h, 4.0),
                yaw: q(c.pose.yaw, 1000.0),
                alpha: q(c.pose.alpha, 500.0),
                hovered: c.hovered,
                selected: c.selected,
            })
            .collect(),
        app_names: frame.apps.iter().map(|a| a.name.clone()).collect(),
    }
}

/// Ellipsises `query` at the left with `…` if wider than `avail_w`.
unsafe fn fit_left_ellipsis(
    dw: &IDWriteFactory,
    fmt: &IDWriteTextFormat,
    query: &str,
    avail_w: f32,
    height: f32,
) -> String {
    if let Ok((_, w)) = make_layout_trailing(dw, fmt, query, 10000.0, height) {
        if w <= avail_w {
            return query.to_string();
        }
    }
    let chars: Vec<char> = query.chars().collect();
    for skip in 1..chars.len() {
        let mut candidate = String::with_capacity(query.len());
        candidate.push('\u{2026}');
        for &ch in &chars[skip..] {
            candidate.push(ch);
        }
        if let Ok((_, w)) = make_layout_trailing(dw, fmt, &candidate, 10000.0, height) {
            if w <= avail_w {
                return candidate;
            }
        }
    }
    format!("\u{2026}{}", chars.last().copied().unwrap_or(' '))
}

unsafe fn make_format(
    dw: &IDWriteFactory,
    family: windows::core::PCWSTR,
    weight: windows::Win32::Graphics::DirectWrite::DWRITE_FONT_WEIGHT,
    size: f32,
    align: windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_ALIGNMENT,
    ellipsis: bool,
) -> Result<IDWriteTextFormat> {
    // The icons are the ones of Windows.
    let own = if family.to_string().is_ok_and(|f| f.starts_with("Segoe")) { None } else { crate::font::own(dw) };
    let fmt = dw.CreateTextFormat(
        family,
        own.as_ref(),
        weight,
        DWRITE_FONT_STYLE_NORMAL,
        DWRITE_FONT_STRETCH_NORMAL,
        size,
        w!("en-US"),
    )?;
    fmt.SetTextAlignment(align)?;
    fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
    fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
    if ellipsis {
        let sign = dw.CreateEllipsisTrimmingSign(&fmt)?;
        let trim = DWRITE_TRIMMING {
            granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
            delimiter: 0,
            delimiterCount: 0,
        };
        fmt.SetTrimming(&trim, Some(&sign))?;
    }
    Ok(fmt)
}

unsafe fn make_layout(
    dw: &IDWriteFactory,
    fmt: &IDWriteTextFormat,
    text: &str,
    max_w: f32,
    max_h: f32,
) -> Result<(IDWriteTextLayout, f32)> {
    let utf16: Vec<u16> = text.encode_utf16().collect();
    let layout = dw.CreateTextLayout(&utf16, fmt, max_w.max(1.0), max_h.max(1.0))?;
    let mut m = DWRITE_TEXT_METRICS::default();
    layout.GetMetrics(&mut m)?;
    Ok((layout, m.width))
}

unsafe fn make_layout_trailing(
    dw: &IDWriteFactory,
    fmt: &IDWriteTextFormat,
    text: &str,
    max_w: f32,
    max_h: f32,
) -> Result<(IDWriteTextLayout, f32)> {
    let utf16: Vec<u16> = text.encode_utf16().collect();
    let layout = dw.CreateTextLayout(&utf16, fmt, max_w.max(1.0), max_h.max(1.0))?;
    let mut m = DWRITE_TEXT_METRICS::default();
    layout.GetMetrics(&mut m)?;
    Ok((layout, m.widthIncludingTrailingWhitespace))
}

unsafe fn measure_width(
    dw: &IDWriteFactory,
    fmt: &IDWriteTextFormat,
    text: &str,
    max_w: f32,
    max_h: f32,
) -> Result<f32> {
    // A box of exactly the measured width can round down and cut the last letters.
    Ok((make_layout(dw, fmt, text, max_w, max_h)?.1.ceil() + 1.0).min(max_w))
}

unsafe fn upload_bgra(
    ctx: &ID2D1DeviceContext,
    pixels: &[u8],
    w: u32,
    h: u32,
) -> Result<ID2D1Bitmap1> {
    let props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
        ..Default::default()
    };
    ctx.CreateBitmap(
        D2D_SIZE_U { width: w, height: h },
        Some(pixels.as_ptr() as *const c_void),
        w * 4,
        &props,
    )
}
