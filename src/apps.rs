//! Installed app discovery from shell:AppsFolder, on-demand icon loading, and launching.
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::sync::{Arc, Mutex};

use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP,
};
use windows::Win32::System::Com::{
    CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Shell::{
    SHCreateItemFromParsingName, SHGetKnownFolderItem, ShellExecuteW, BHID_EnumItems,
    FOLDERID_AppsFolder, IEnumShellItems, IShellItem, IShellItemImageFactory, KF_FLAG_DEFAULT,
    SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING, SIIGBF_ICONONLY,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use crate::layout;

pub const APP_ICON_SIZE: u32 = 96;

#[derive(Clone)]
pub struct AppEntry {
    pub name: String,
    pub aumid: String,
}

#[derive(Clone)]
pub struct AppResult {
    pub name: String,
    pub aumid: String,
    pub icon: Vec<u8>, // 96x96 premultiplied BGRA, empty if unavailable
}

pub struct AppCatalog {
    entries: Arc<Mutex<Vec<AppEntry>>>,
    icons: HashMap<String, Vec<u8>>,
    static_mode: bool,
}

impl AppCatalog {
    /// Starts enumerating shell:AppsFolder on a background thread.
    pub fn start_background() -> Self {
        let entries = Arc::new(Mutex::new(Vec::new()));
        let shared = Arc::clone(&entries);
        std::thread::spawn(move || {
            let list = enumerate_apps_folder();
            if let Ok(mut guard) = shared.lock() {
                *guard = list;
            }
        });
        Self {
            entries,
            icons: HashMap::new(),
            static_mode: false,
        }
    }

    /// Creates a fixed catalog with pre-generated icons (used by --demo).
    pub fn from_static(items: Vec<(String, String, Vec<u8>)>) -> Self {
        let mut entries = Vec::with_capacity(items.len());
        let mut icons = HashMap::with_capacity(items.len());
        for (name, aumid, icon) in items {
            icons.insert(aumid.clone(), icon);
            entries.push(AppEntry { name, aumid });
        }
        Self {
            entries: Arc::new(Mutex::new(entries)),
            icons,
            static_mode: true,
        }
    }

    /// Returns up to `limit` best matching apps for a non-empty query, loading icons on demand.
    pub fn search(&mut self, query: &str, limit: usize) -> Vec<AppResult> {
        if query.trim().is_empty() || limit == 0 {
            return Vec::new();
        }
        let mut scored: Vec<(i32, AppEntry)> = {
            let Ok(guard) = self.entries.lock() else {
                return Vec::new();
            };
            guard
                .iter()
                .filter_map(|e| layout::score(query, &e.name).map(|s| (s, e.clone())))
                .collect()
        };

        scored.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| a.1.name.len().cmp(&b.1.name.len()))
                .then_with(|| a.1.name.cmp(&b.1.name))
        });
        scored.truncate(limit);

        scored
            .into_iter()
            .map(|(_, e)| {
                let icon = self.icon_for(&e.aumid);
                AppResult {
                    name: e.name,
                    aumid: e.aumid,
                    icon,
                }
            })
            .collect()
    }

    fn icon_for(&mut self, aumid: &str) -> Vec<u8> {
        if let Some(px) = self.icons.get(aumid) {
            return px.clone();
        }
        if self.static_mode {
            return Vec::new();
        }
        let px = load_app_icon(aumid).unwrap_or_default();
        self.icons.insert(aumid.to_string(), px.clone());
        px
    }
}

/// Launches an app by its AppsFolder AUMID via ShellExecuteW.
pub fn launch(aumid: &str) {
    let target = format!("shell:AppsFolder\\{aumid}");
    let wide: Vec<u16> = target.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

fn enumerate_apps_folder() -> Vec<AppEntry> {
    let mut out = Vec::new();
    unsafe {
        let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let did_init = init.is_ok();

        let folder: windows::core::Result<IShellItem> =
            SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None);
        if let Ok(folder) = folder {
            let enumerator: windows::core::Result<IEnumShellItems> =
                folder.BindToHandler(None, &BHID_EnumItems);
            if let Ok(enumerator) = enumerator {
                let mut seen = HashSet::new();
                let mut batch: [Option<IShellItem>; 16] = Default::default();
                loop {
                    let mut fetched = 0u32;
                    if enumerator.Next(&mut batch, Some(&mut fetched)).is_err() || fetched == 0 {
                        break;
                    }
                    for slot in &mut batch[..fetched as usize] {
                        if let Some(item) = slot.take() {
                            let name = item
                                .GetDisplayName(SIGDN_NORMALDISPLAY)
                                .map(|p| pwstr_to_string_and_free(p))
                                .unwrap_or_default();
                            let aumid = item
                                .GetDisplayName(SIGDN_PARENTRELATIVEPARSING)
                                .map(|p| pwstr_to_string_and_free(p))
                                .unwrap_or_default();

                            let name_t = name.trim();
                            let aumid_t = aumid.trim();
                            if name_t.is_empty() || aumid_t.is_empty() {
                                continue;
                            }
                            let low_name = name_t.to_lowercase();
                            if low_name.contains("uninstall") || low_name.contains("desinstalar") {
                                continue;
                            }
                            let low_aumid = aumid_t.to_lowercase();
                            if low_aumid.contains("://")
                                || low_aumid.starts_with("http:")
                                || low_aumid.starts_with("https:")
                                || low_aumid.starts_with("mailto:")
                            {
                                continue;
                            }
                            if seen.insert(low_aumid) {
                                out.push(AppEntry {
                                    name: name_t.to_string(),
                                    aumid: aumid_t.to_string(),
                                });
                            }
                        }
                    }
                }
            }
        }

        if did_init {
            CoUninitialize();
        }
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out
}

fn load_app_icon(aumid: &str) -> Option<Vec<u8>> {
    let target = format!("shell:AppsFolder\\{aumid}");
    let wide: Vec<u16> = target.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let factory: IShellItemImageFactory =
            SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None).ok()?;
        let hbmp = factory
            .GetImage(
                SIZE {
                    cx: APP_ICON_SIZE as i32,
                    cy: APP_ICON_SIZE as i32,
                },
                SIIGBF_ICONONLY,
            )
            .ok()?;
        let pixels = hbitmap_to_bgra(hbmp, APP_ICON_SIZE);
        let _ = DeleteObject(hbmp.into());
        pixels
    }
}

unsafe fn hbitmap_to_bgra(hbmp: HBITMAP, target: u32) -> Option<Vec<u8>> {
    let mut bm = BITMAP::default();
    if GetObjectW(
        hbmp.into(),
        std::mem::size_of::<BITMAP>() as i32,
        Some(&mut bm as *mut BITMAP as *mut c_void),
    ) == 0
    {
        return None;
    }
    let bw = bm.bmWidth.max(0) as u32;
    let bh = bm.bmHeight.abs() as u32;
    if bw == 0 || bh == 0 {
        return None;
    }

    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: bw as i32,
            biHeight: -(bh as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        bmiColors: [Default::default(); 1],
    };

    let mut raw = vec![0u8; (bw * bh * 4) as usize];
    let dc = CreateCompatibleDC(None);
    let lines = GetDIBits(
        dc,
        hbmp,
        0,
        bh,
        Some(raw.as_mut_ptr() as *mut c_void),
        &mut bmi,
        DIB_RGB_COLORS,
    );
    let _ = DeleteDC(dc);
    if lines == 0 {
        return None;
    }

    if !raw.chunks_exact(4).any(|p| p[3] != 0) {
        let black_corner = raw[0] == 0 && raw[1] == 0 && raw[2] == 0;
        for p in raw.chunks_exact_mut(4) {
            p[3] = if !black_corner || (p[0] | p[1] | p[2]) != 0 {
                255
            } else {
                0
            };
        }
    }

    if raw.chunks_exact(4).any(|p| p[0] > p[3] || p[1] > p[3] || p[2] > p[3]) {
        for p in raw.chunks_exact_mut(4) {
            let a = p[3] as u16;
            p[0] = ((p[0] as u16 * a + 127) / 255) as u8;
            p[1] = ((p[1] as u16 * a + 127) / 255) as u8;
            p[2] = ((p[2] as u16 * a + 127) / 255) as u8;
        }
    }

    if bw == target && bh == target {
        return Some(raw);
    }
    Some(scale_center_bgra(&raw, bw, bh, target))
}

fn scale_center_bgra(src: &[u8], sw: u32, sh: u32, dst_sz: u32) -> Vec<u8> {
    let mut dst = vec![0u8; (dst_sz * dst_sz * 4) as usize];
    let scale = (dst_sz as f32 / sw as f32).min(dst_sz as f32 / sh as f32);
    let dw = (sw as f32 * scale).round().max(1.0) as u32;
    let dh = (sh as f32 * scale).round().max(1.0) as u32;
    let ox = (dst_sz - dw) / 2;
    let oy = (dst_sz - dh) / 2;

    for y in 0..dh {
        let fy = (y as f32 + 0.5) * sh as f32 / dh as f32 - 0.5;
        let y0 = (fy.floor().max(0.0) as u32).min(sh - 1);
        let y1 = (y0 + 1).min(sh - 1);
        let wy = (fy - fy.floor()).clamp(0.0, 1.0);
        for x in 0..dw {
            let fx = (x as f32 + 0.5) * sw as f32 / dw as f32 - 0.5;
            let x0 = (fx.floor().max(0.0) as u32).min(sw - 1);
            let x1 = (x0 + 1).min(sw - 1);
            let wx = (fx - fx.floor()).clamp(0.0, 1.0);

            let idx = |px: u32, py: u32| ((py * sw + px) * 4) as usize;
            let (i00, i10, i01, i11) = (idx(x0, y0), idx(x1, y0), idx(x0, y1), idx(x1, y1));
            let di = (((oy + y) * dst_sz + (ox + x)) * 4) as usize;
            for c in 0..4 {
                let top = src[i00 + c] as f32 * (1.0 - wx) + src[i10 + c] as f32 * wx;
                let bot = src[i01 + c] as f32 * (1.0 - wx) + src[i11 + c] as f32 * wx;
                dst[di + c] = (top * (1.0 - wy) + bot * wy).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    dst
}

unsafe fn pwstr_to_string_and_free(pw: PWSTR) -> String {
    if pw.0.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while *pw.0.add(len) != 0 {
        len += 1;
    }
    let s = String::from_utf16_lossy(std::slice::from_raw_parts(pw.0, len));
    CoTaskMemFree(Some(pw.0 as *const c_void));
    s
}
