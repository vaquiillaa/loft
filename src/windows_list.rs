//! Alt-Tab window enumeration, icon extraction, focusing, and polite closing.
use std::ffi::c_void;
use std::path::Path;

use windows::core::{BOOL, PCWSTR, PWSTR};
use windows::Win32::UI::Input::KeyboardAndMouse::{SendInput, INPUT, INPUT_MOUSE};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GdiFlush, MonitorFromPoint,
    MonitorFromWindow, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
    HMONITOR, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW, FILE_FLAGS_AND_ATTRIBUTES,
};
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentProcessId, GetCurrentThreadId, OpenProcess,
    QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Shell::{SHGetFileInfoW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, DestroyIcon, DrawIconEx, EnumWindows, GetClassLongPtrW, GetForegroundWindow,
    GetWindow, GetWindowLongPtrW, GetWindowPlacement, GetWindowRect, GetWindowTextLengthW,
    GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, IsZoomed,
    PostMessageW, SendMessageTimeoutW, SetForegroundWindow, ShowWindow, DI_MASK, DI_NORMAL,
    GCLP_HICON, GCLP_HICONSM, GWL_EXSTYLE, GW_OWNER, HICON, ICON_BIG, ICON_SMALL, ICON_SMALL2,
    SMTO_ABORTIFHUNG, SW_RESTORE, WINDOWPLACEMENT, WM_CLOSE, WM_GETICON, WS_EX_APPWINDOW,
    WS_EX_TOOLWINDOW,
};

pub const ICON_SIZE: u32 = 64;

pub struct WindowInfo {
    pub hwnd: HWND,
    pub title: String,
    pub app: String,
    pub rect: [f32; 4],
    pub minimized: bool,
    pub maximized: bool,
    pub icon: Vec<u8>,
    pub tint: [f32; 3],
}

struct EnumCtx {
    own_pid: u32,
    primary_mon: HMONITOR,
    screen: [f32; 2],
    max_count: usize,
    out: Vec<WindowInfo>,
}

/// Enumerates Alt-Tab windows on the primary monitor's virtual desktop in z-order (front to back).
pub fn enumerate(screen: [f32; 2], max_count: usize) -> Vec<WindowInfo> {
    unsafe {
        let primary_mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut ctx = EnumCtx {
            own_pid: GetCurrentProcessId(),
            primary_mon,
            screen,
            max_count,
            out: Vec::with_capacity(max_count.min(24)),
        };
        let _ = EnumWindows(Some(enum_cb), LPARAM(&mut ctx as *mut EnumCtx as isize));
        ctx.out
    }
}

pub fn is_alive_and_visible(hwnd: HWND) -> bool {
    unsafe { IsWindow(Some(hwnd)).as_bool() && IsWindowVisible(hwnd).as_bool() }
}

/// Restores if minimized and brings the window to the foreground, using AttachThreadInput as fallback.
pub fn focus(hwnd: HWND) {
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return;
        }
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        // Windows only lets the process with the latest input take the foreground, and releasing the
        // hotkey already counts as newer input. An empty mouse event makes that process this one.
        SendInput(&[INPUT { r#type: INPUT_MOUSE, ..Default::default() }], std::mem::size_of::<INPUT>() as i32);
        let _ = SetForegroundWindow(hwnd);
        if GetForegroundWindow() == hwnd {
            return;
        }
        let fg = GetForegroundWindow();
        let fg_tid = if !fg.0.is_null() { GetWindowThreadProcessId(fg, None) } else { 0 };
        let cur_tid = GetCurrentThreadId();
        let tgt_tid = GetWindowThreadProcessId(hwnd, None);
        let a1 = fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(cur_tid, fg_tid, true).as_bool();
        let a2 = tgt_tid != 0 && tgt_tid != cur_tid && AttachThreadInput(cur_tid, tgt_tid, true).as_bool();
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        if a2 {
            let _ = AttachThreadInput(cur_tid, tgt_tid, false);
        }
        if a1 {
            let _ = AttachThreadInput(cur_tid, fg_tid, false);
        }
    }
}

/// Politely asks a window to close via WM_CLOSE. Never terminates processes.
pub fn close(hwnd: HWND) {
    unsafe {
        if IsWindow(Some(hwnd)).as_bool() {
            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

/// Computes an average RGB tint (0..1) from premultiplied BGRA icon pixels.
pub fn average_icon_color(bgra: &[u8]) -> [f32; 3] {
    let (mut sr, mut sg, mut sb, mut sw) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
    for px in bgra.chunks_exact(4) {
        let a = px[3] as f64 / 255.0;
        if a > 0.2 {
            // Un-premultiply to recover true hue.
            let r = (px[2] as f64 / 255.0 / a).min(1.0);
            let g = (px[1] as f64 / 255.0 / a).min(1.0);
            let b = (px[0] as f64 / 255.0 / a).min(1.0);
            let sat = r.max(g).max(b) - r.min(g).min(b);
            let w = a * (0.25 + sat * 1.5);
            sr += r * w;
            sg += g * w;
            sb += b * w;
            sw += w;
        }
    }
    if sw > 1e-3 {
        [(sr / sw) as f32, (sg / sw) as f32, (sb / sw) as f32]
    } else {
        [0.72, 0.80, 0.92]
    }
}

unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = &mut *(lparam.0 as *mut EnumCtx);
    if ctx.out.len() >= ctx.max_count {
        return BOOL(0);
    }

    if !IsWindowVisible(hwnd).as_bool() {
        return BOOL(1);
    }

    let mut cloaked = 0u32;
    if DwmGetWindowAttribute(
        hwnd,
        DWMWA_CLOAKED,
        &mut cloaked as *mut u32 as *mut c_void,
        std::mem::size_of::<u32>() as u32,
    )
    .is_ok()
        && cloaked != 0
    {
        return BOOL(1);
    }

    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid == 0 || pid == ctx.own_pid {
        return BOOL(1);
    }

    let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
    let is_app = (ex & WS_EX_APPWINDOW.0) != 0;
    let is_tool = (ex & WS_EX_TOOLWINDOW.0) != 0;
    if is_tool && !is_app {
        return BOOL(1);
    }

    let has_owner = GetWindow(hwnd, GW_OWNER).map(|h| !h.0.is_null()).unwrap_or(false);
    if has_owner && !is_app {
        return BOOL(1);
    }

    let title = window_title(hwnd);
    if title.is_empty() || title == "Program Manager" {
        return BOOL(1);
    }

    let minimized = IsIconic(hwnd).as_bool();
    let maximized = IsZoomed(hwnd).as_bool();

    if !minimized && !ctx.primary_mon.0.is_null() {
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if !mon.0.is_null() && mon != ctx.primary_mon {
            return BOOL(1);
        }
    }

    let rect = if minimized {
        let mut wp = WINDOWPLACEMENT {
            length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
            ..Default::default()
        };
        let (rw, rh) = if GetWindowPlacement(hwnd, &mut wp).is_ok() {
            let w = (wp.rcNormalPosition.right - wp.rcNormalPosition.left) as f32;
            let h = (wp.rcNormalPosition.bottom - wp.rcNormalPosition.top) as f32;
            (w.clamp(320.0, ctx.screen[0]), h.clamp(200.0, ctx.screen[1]))
        } else {
            (ctx.screen[0] * 0.6, ctx.screen[1] * 0.6)
        };
        let l = (ctx.screen[0] - rw) * 0.5;
        let t = (ctx.screen[1] - rh) * 0.5;
        [l, t, l + rw, t + rh]
    } else {
        let mut rc = RECT::default();
        let got_ext = DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut rc as *mut RECT as *mut c_void,
            std::mem::size_of::<RECT>() as u32,
        )
        .is_ok();
        if !got_ext && GetWindowRect(hwnd, &mut rc).is_err() {
            return BOOL(1);
        }
        if rc.right - rc.left < 8 || rc.bottom - rc.top < 8 {
            return BOOL(1);
        }
        [rc.left as f32, rc.top as f32, rc.right as f32, rc.bottom as f32]
    };

    let exe_path = process_exe_path(pid);
    let app = resolve_app_name(exe_path.as_deref(), &title);
    let icon = extract_window_icon(hwnd, exe_path.as_deref());
    let tint = average_icon_color(&icon);

    ctx.out.push(WindowInfo {
        hwnd,
        title,
        app,
        rect,
        minimized,
        maximized,
        icon,
        tint,
    });
    BOOL(1)
}

unsafe fn window_title(hwnd: HWND) -> String {
    let len = GetWindowTextLengthW(hwnd);
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; len as usize + 1];
    let n = GetWindowTextW(hwnd, &mut buf);
    if n <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..n as usize]).trim().to_string()
}

unsafe fn process_exe_path(pid: u32) -> Option<String> {
    let proc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
    let mut buf = vec![0u16; 1024];
    let mut len = buf.len() as u32;
    let ok = QueryFullProcessImageNameW(proc, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
    let _ = CloseHandle(proc);
    if ok && len > 0 {
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    } else {
        None
    }
}

unsafe fn resolve_app_name(exe_path: Option<&str>, title: &str) -> String {
    let Some(path) = exe_path else {
        return title.to_string();
    };
    let stem = Path::new(path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();
    if stem.eq_ignore_ascii_case("applicationframehost") {
        return title.to_string();
    }
    if let Some(desc) = exe_file_description(path) {
        if !desc.is_empty() {
            return desc;
        }
    }
    if !stem.is_empty() {
        stem
    } else {
        title.to_string()
    }
}

unsafe fn exe_file_description(path: &str) -> Option<String> {
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    let size = GetFileVersionInfoSizeW(PCWSTR(wide.as_ptr()), None);
    if size == 0 {
        return None;
    }
    let mut data = vec![0u8; size as usize];
    GetFileVersionInfoW(PCWSTR(wide.as_ptr()), None, size, data.as_mut_ptr() as *mut c_void).ok()?;

    let mut trans_ptr: *mut c_void = std::ptr::null_mut();
    let mut trans_len = 0u32;
    let trans_q: Vec<u16> = "\\VarFileInfo\\Translation\0".encode_utf16().collect();
    let (lang, cp) = if VerQueryValueW(
        data.as_ptr() as *const c_void,
        PCWSTR(trans_q.as_ptr()),
        &mut trans_ptr,
        &mut trans_len,
    )
    .as_bool()
        && !trans_ptr.is_null()
        && trans_len >= 4
    {
        let pair = std::slice::from_raw_parts(trans_ptr as *const u16, 2);
        (pair[0], pair[1])
    } else {
        (0x0409, 0x04B0)
    };

    for (l, c) in [(lang, cp), (0x0409, 0x04B0), (0x0409, 0x04E4)] {
        let sub = format!("\\StringFileInfo\\{l:04x}{c:04x}\\FileDescription\0");
        let sub_w: Vec<u16> = sub.encode_utf16().collect();
        let mut ptr: *mut c_void = std::ptr::null_mut();
        let mut len = 0u32;
        if VerQueryValueW(
            data.as_ptr() as *const c_void,
            PCWSTR(sub_w.as_ptr()),
            &mut ptr,
            &mut len,
        )
        .as_bool()
            && !ptr.is_null()
            && len > 1
        {
            let slice = std::slice::from_raw_parts(ptr as *const u16, len as usize);
            let end = slice.iter().position(|&ch| ch == 0).unwrap_or(slice.len());
            let s = String::from_utf16_lossy(&slice[..end]).trim().to_string();
            if !s.is_empty() {
                return Some(s);
            }
        }
    }
    None
}

unsafe fn extract_window_icon(hwnd: HWND, exe_path: Option<&str>) -> Vec<u8> {
    // 1. WM_GETICON with 50 ms timeout.
    for kind in [ICON_BIG, ICON_SMALL2, ICON_SMALL] {
        let mut res = 0usize;
        let ok = SendMessageTimeoutW(
            hwnd,
            WM_GETICON,
            WPARAM(kind as usize),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            50,
            Some(&mut res),
        );
        if ok.0 != 0 && res != 0 {
            let px = hicon_to_bgra(HICON(res as *mut c_void), ICON_SIZE as i32);
            if !px.is_empty() {
                return px;
            }
        }
    }

    // 2. Window class icon.
    for idx in [GCLP_HICON, GCLP_HICONSM] {
        let ptr = GetClassLongPtrW(hwnd, idx);
        if ptr != 0 {
            let px = hicon_to_bgra(HICON(ptr as *mut c_void), ICON_SIZE as i32);
            if !px.is_empty() {
                return px;
            }
        }
    }

    // 3. Executable shell icon.
    if let Some(path) = exe_path {
        let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        let mut sfi = SHFILEINFOW::default();
        let ok = SHGetFileInfoW(
            PCWSTR(wide.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&mut sfi),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON,
        );
        if ok != 0 && !sfi.hIcon.0.is_null() {
            let px = hicon_to_bgra(sfi.hIcon, ICON_SIZE as i32);
            let _ = DestroyIcon(sfi.hIcon);
            if !px.is_empty() {
                return px;
            }
        }
    }

    Vec::new()
}

/// Renders an HICON into a top-down premultiplied BGRA buffer of `size x size`.
unsafe fn hicon_to_bgra(hicon: HICON, size: i32) -> Vec<u8> {
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size,
            biHeight: -size,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        bmiColors: [Default::default(); 1],
    };

    let bytes = (size * size * 4) as usize;
    let mut bits: *mut c_void = std::ptr::null_mut();
    let Ok(bmp) = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
        return Vec::new();
    };
    if bits.is_null() {
        let _ = DeleteObject(bmp.into());
        return Vec::new();
    }
    std::ptr::write_bytes(bits as *mut u8, 0, bytes);

    let dc = CreateCompatibleDC(None);
    let old = SelectObject(dc, bmp.into());
    let drawn = DrawIconEx(dc, 0, 0, hicon, size, size, 0, None, DI_NORMAL).is_ok();
    let _ = GdiFlush();

    let mut out = if drawn {
        std::slice::from_raw_parts(bits as *const u8, bytes).to_vec()
    } else {
        Vec::new()
    };

    // Legacy 1-bit-mask icons leave alpha at 0; recover opacity from DI_MASK.
    if !out.is_empty() && !out.chunks_exact(4).any(|p| p[3] != 0) {
        std::ptr::write_bytes(bits as *mut u8, 0xFF, bytes);
        if DrawIconEx(dc, 0, 0, hicon, size, size, 0, None, DI_MASK).is_ok() {
            let _ = GdiFlush();
            let mask = std::slice::from_raw_parts(bits as *const u8, bytes);
            for (dst, m) in out.chunks_exact_mut(4).zip(mask.chunks_exact(4)) {
                if m[0] < 128 {
                    dst[3] = 255;
                } else {
                    dst.copy_from_slice(&[0, 0, 0, 0]);
                }
            }
        }
    }

    SelectObject(dc, old);
    let _ = DeleteDC(dc);
    let _ = DeleteObject(bmp.into());

    // Ensure valid premultiplied BGRA for Direct2D.
    if out.chunks_exact(4).any(|p| p[0] > p[3] || p[1] > p[3] || p[2] > p[3]) {
        for p in out.chunks_exact_mut(4) {
            let a = p[3] as u16;
            p[0] = ((p[0] as u16 * a + 127) / 255) as u8;
            p[1] = ((p[1] as u16 * a + 127) / 255) as u8;
            p[2] = ((p[2] as u16 * a + 127) / 255) as u8;
        }
    }
    out
}
