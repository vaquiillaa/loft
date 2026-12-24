#![windows_subsystem = "windows"]

mod font;
mod apps;
mod capture;
mod gpu;
mod layout;
mod ui;
mod windows_list;

use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};

use std::process::{Child, Command};
use windows::core::{w, Error, PCWSTR, Result};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, COLORREF, E_FAIL, ERROR_ALREADY_EXISTS, HANDLE, HINSTANCE, HWND,
    LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::Graphics::Direct3D11::ID3D11ShaderResourceView;
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::System::Registry::{
    RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, RegisterHotKey, SetFocus, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT,
    MOD_NOREPEAT, VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_ESCAPE, VK_LEFT,
    VK_RETURN, VK_RIGHT, VK_SHIFT, VK_TAB, VK_UP,
};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, FindWindowW, GetCursorPos, GetForegroundWindow, GetMessageW,
    LoadCursorW, LoadIconW, MessageBoxW, PeekMessageW, PostMessageW,
    PostQuitMessage, RegisterClassExW, RegisterWindowMessageW, SetForegroundWindow,
    SetLayeredWindowAttributes, SetWindowDisplayAffinity, ShowWindow, TrackPopupMenuEx,
    TranslateMessage, HICON, HWND_BROADCAST, IDC_ARROW, IDI_APPLICATION, LWA_ALPHA, MB_ICONERROR,
    MB_OK, MF_CHECKED, MF_STRING, MF_UNCHECKED, AllowSetForegroundWindow, KillTimer, SetTimer, WM_TIMER, MSG, PM_REMOVE, SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER, SW_HIDE, SW_SHOW, TPM_BOTTOMALIGN,
    TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, WA_INACTIVE, WDA_EXCLUDEFROMCAPTURE,
    SC_KEYMENU, WM_ACTIVATE, WM_APP, WM_SYSCOMMAND, WM_CHAR, WM_CLOSE, WM_HOTKEY, WM_KEYDOWN, WM_LBUTTONDBLCLK,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MOUSEMOVE, WM_NULL, WM_QUIT, WM_RBUTTONUP,
    WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_POPUP,
};

use apps::{AppCatalog, AppResult, APP_ICON_SIZE};
use capture::{Capturer, StandIn, ThumbnailSignal, WindowCapture};
use gpu::{CardCB, DrawCard, FrameCB, Gpu};
use layout::{Pose, Spring};
use ui::{Ui, UiCard, UiFrame};
use windows_list::{WindowInfo, ICON_SIZE};

const WM_TRAY: u32 = WM_APP + 1;
const HOTKEY_ID: i32 = 1;
const MAX_WINDOWS: usize = 24;
const OPEN_DURATION: f32 = 0.42;
const CLOSE_DURATION: f32 = 0.30;
/// How long the graphical process waits for another opening before leaving.
const WARM_MS: u32 = 10_000;
const FOCUS_LEAD: f32 = 0.06;

enum Event {
    Char(char),
    KeyDown { vk: u16, ctrl: bool, shift: bool },
    MouseMove([f32; 2]),
    LeftDown([f32; 2]),
    MiddleDown([f32; 2]),
    LostFocus,
    Open,
    OpenToggle,
    QuitApp,
}

thread_local! {
    static EVENTS: RefCell<Vec<Event>> = const { RefCell::new(Vec::new()) };
    static OPEN_MSG: Cell<u32> = const { Cell::new(0) };
    static OVERLAY_ACTIVE: Cell<bool> = const { Cell::new(false) };
}

fn push_event(ev: Event) {
    EVENTS.with(|q| q.borrow_mut().push(ev));
}

fn drain_events() -> Vec<Event> {
    EVENTS.with(|q| std::mem::take(&mut *q.borrow_mut()))
}

struct ComGuard(bool);
impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

struct MutexGuard(HANDLE);
impl Drop for MutexGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

struct TrayGuard {
    hwnd: HWND,
    added: bool,
}
impl Drop for TrayGuard {
    fn drop(&mut self) {
        if self.added {
            let nid = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: self.hwnd,
                uID: 1,
                ..Default::default()
            };
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            }
        }
    }
}

struct HostWindow {
    hwnd: HWND,
    hotkey: bool,
    _tray: TrayGuard,
}

impl HostWindow {
    fn create(open_msg: u32) -> Result<Self> {
        OPEN_MSG.with(|m| m.set(open_msg));
        unsafe {
            let hmod = GetModuleHandleW(None)?;
            let hinst = HINSTANCE(hmod.0);
            let icon = load_app_icon(hinst);

            let class_name = w!("LoftHostClass");
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(host_wndproc),
                hInstance: hinst,
                hIcon: icon,
                hIconSm: icon,
                lpszClassName: class_name,
                ..Default::default()
            };
            RegisterClassExW(&wc);

            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                class_name,
                w!("Loft"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hinst),
                None,
            )?;

            // Alt+Space and Ctrl+Alt+Space usually belong to assistants already.
            let grab = |key: u8| {
                let mods = HOT_KEY_MODIFIERS(MOD_ALT.0 | MOD_NOREPEAT.0);
                RegisterHotKey(Some(hwnd), HOTKEY_ID, mods, key as u32).is_ok()
            };
            let (hotkey, tip) = if grab(b'Q') {
                (true, "Loft \u{2014} Alt+Q")
            } else if grab(b'W') {
                (true, "Loft \u{2014} Alt+W")
            } else {
                (false, "Loft")
            };

            let mut nid = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: hwnd,
                uID: 1,
                uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
                uCallbackMessage: WM_TRAY,
                hIcon: icon,
                ..Default::default()
            };
            let tip_w: Vec<u16> = tip.encode_utf16().collect();
            let copy_len = tip_w.len().min(nid.szTip.len() - 1);
            nid.szTip[..copy_len].copy_from_slice(&tip_w[..copy_len]);
            let added = Shell_NotifyIconW(NIM_ADD, &nid).as_bool();

            Ok(Self {
                hwnd,
                hotkey,
                _tray: TrayGuard { hwnd, added },
            })
        }
    }
}

impl Drop for HostWindow {
    fn drop(&mut self) {
        unsafe {
            if self.hotkey {
                let _ = UnregisterHotKey(Some(self.hwnd), HOTKEY_ID);
            }
            if !self.hwnd.0.is_null() {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

struct OverlayWindow {
    hwnd: HWND,
}

impl OverlayWindow {
    fn create() -> Result<Self> {
        unsafe {
            let hmod = GetModuleHandleW(None)?;
            let hinst = HINSTANCE(hmod.0);
            let icon = load_app_icon(hinst);
            let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();

            let class_name = w!("LoftOverlayClass");
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(overlay_wndproc),
                hInstance: hinst,
                hIcon: icon,
                hIconSm: icon,
                hCursor: cursor,
                lpszClassName: class_name,
                ..Default::default()
            };
            RegisterClassExW(&wc);

            let ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP | WS_EX_LAYERED;
            let hwnd = CreateWindowExW(
                ex,
                class_name,
                w!("Loft"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hinst),
                None,
            )?;

            SetLayeredWindowAttributes(hwnd, COLORREF(0), 254, LWA_ALPHA)?;
            SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE)?;
            Ok(Self { hwnd })
        }
    }

    fn cover(&self, r: RECT) {
        unsafe {
            let _ = SetWindowPos(self.hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }

    fn show(&self) {
        OVERLAY_ACTIVE.with(|a| a.set(false));
        unsafe {
            let _ = DwmFlush();
            let _ = ShowWindow(self.hwnd, SW_SHOW);
            windows_list::focus(self.hwnd);
            let _ = SetFocus(Some(self.hwnd));
        }
    }

    fn hide(&self) {
        OVERLAY_ACTIVE.with(|a| a.set(false));
        unsafe {
            let _ = DwmFlush();
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }
}

impl Drop for OverlayWindow {
    fn drop(&mut self) {
        unsafe {
            if !self.hwnd.0.is_null() {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Selection {
    None,
    Card(usize),
    App(usize),
}

enum Phase {
    Open {
        elapsed: f32,
    },
    Closing {
        elapsed: f32,
        start_open: f32,
        focused: bool,
        activated_card: Option<usize>,
        target_hwnd: Option<HWND>,
        launch_aumid: Option<String>,
    },
}

struct Card {
    id: u64,
    hwnd: HWND,
    title: String,
    app: String,
    home: Pose,
    start_pose: Pose,
    gallery_pose: Pose,
    target: Pose,
    spring: Spring,
    delay: f32,
    minimized: bool,
    maximized: bool,
    hover: f32,
    live: f32,
    tint: [f32; 3],
    icon: Vec<u8>,
    z_order: usize,
    matched: bool,
    capture: Option<WindowCapture>,
    _stand_in: Option<StandIn>,
    static_srv: Option<ID3D11ShaderResourceView>,
    first_frame_ms: Option<f64>,
}

/// Captures that finished starting, by card id.
type Started = std::sync::mpsc::Receiver<(u64, WindowCapture)>;

struct Session {
    res: [f32; 2],
    prev_fg: HWND,
    phase: Phase,
    t: f32,
    open: f32,
    mouse: [f32; 2],
    look: [f32; 2],
    query: String,
    caret_t: f32,
    cards: Vec<Card>,
    matched_order: Vec<usize>,
    app_results: Vec<AppResult>,
    hovered: Option<usize>,
    selection: Selection,
    done: bool,
    started: Option<Started>,
    live_mode: bool,
}

impl Session {
    fn new(res: [f32; 2], prev_fg: HWND, cards: Vec<Card>, mouse: [f32; 2], live_mode: bool) -> Self {
        let mut s = Self {
            res,
            prev_fg,
            phase: Phase::Open { elapsed: 0.0 },
            t: 0.0,
            open: 0.0,
            mouse,
            look: [0.0, 0.0],
            query: String::new(),
            caret_t: 0.0,
            cards,
            matched_order: Vec::new(),
            app_results: Vec::new(),
            hovered: None,
            selection: Selection::None,
            done: false,
            started: None,
            live_mode,
        };
        s.matched_order = (0..s.cards.len()).collect();
        s.apply_gallery_targets();
        s
    }

    fn is_closing(&self) -> bool {
        matches!(self.phase, Phase::Closing { .. })
    }

    fn apply_gallery_targets(&mut self) {
        let sizes: Vec<(f32, f32)> = self
            .matched_order
            .iter()
            .map(|&i| (self.cards[i].home.w, self.cards[i].home.h))
            .collect();
        let poses = layout::gallery(&sizes, self.res);
        for c in &mut self.cards {
            c.matched = false;
        }
        for (&idx, pose) in self.matched_order.iter().zip(poses.into_iter()) {
            self.cards[idx].matched = true;
            self.cards[idx].gallery_pose = pose;
            self.cards[idx].target = pose;
        }
        for c in &mut self.cards {
            if !c.matched {
                c.target = layout::sunk(c.gallery_pose, self.res);
            }
        }
    }

    fn set_query(&mut self, query: String, catalog: &mut AppCatalog) {
        self.query = query;
        self.caret_t = 0.0;
        self.refilter(catalog);
    }

    fn refilter(&mut self, catalog: &mut AppCatalog) {
        if self.query.trim().is_empty() {
            self.matched_order = (0..self.cards.len()).collect();
            self.matched_order.sort_by_key(|&i| self.cards[i].z_order);
            self.app_results.clear();
            self.selection = Selection::None;
        } else {
            let mut scored: Vec<(i32, usize)> = self
                .cards
                .iter()
                .enumerate()
                .filter_map(|(i, c)| {
                    let hay = format!("{} {}", c.title, c.app);
                    layout::score(&self.query, &hay).map(|sc| (sc, i))
                })
                .collect();
            scored.sort_by(|a, b| {
                b.0.cmp(&a.0)
                    .then_with(|| self.cards[a.1].z_order.cmp(&self.cards[b.1].z_order))
            });
            self.matched_order = scored.into_iter().map(|(_, i)| i).collect();
            self.app_results = catalog.search(&self.query, 6);
            self.selection = if let Some(&first) = self.matched_order.first() {
                Selection::Card(first)
            } else if !self.app_results.is_empty() {
                Selection::App(0)
            } else {
                Selection::None
            };
        }
        self.apply_gallery_targets();
        if let Some(h) = self.hovered {
            if h >= self.cards.len() || !self.cards[h].matched {
                self.hovered = None;
            }
        }
    }

    fn start_close_cancel(&mut self) {
        if self.is_closing() {
            return;
        }
        let target_hwnd = (!self.prev_fg.0.is_null()).then_some(self.prev_fg);
        self.phase = Phase::Closing {
            elapsed: 0.0,
            start_open: self.open,
            focused: false,
            activated_card: None,
            target_hwnd,
            launch_aumid: None,
        };
    }

    fn activate_card(&mut self, idx: usize) {
        if self.is_closing() || idx >= self.cards.len() {
            return;
        }
        let hwnd = self.cards[idx].hwnd;
        self.phase = Phase::Closing {
            elapsed: 0.0,
            start_open: self.open,
            focused: false,
            activated_card: Some(idx),
            target_hwnd: (!hwnd.0.is_null()).then_some(hwnd),
            launch_aumid: None,
        };
    }

    fn activate_app(&mut self, idx: usize) {
        if self.is_closing() || idx >= self.app_results.len() {
            return;
        }
        let aumid = self.app_results[idx].aumid.clone();
        self.phase = Phase::Closing {
            elapsed: 0.0,
            start_open: self.open,
            focused: false,
            activated_card: None,
            target_hwnd: None,
            launch_aumid: Some(aumid),
        };
    }

    fn move_selection(&mut self, dir: i32, vertical: bool) {
        let card_n = self.matched_order.len();
        let app_n = self.app_results.len();
        let total = card_n + app_n;
        if total == 0 {
            self.selection = Selection::None;
            return;
        }

        if vertical {
            match self.selection {
                Selection::None => {
                    self.selection = if card_n > 0 {
                        Selection::Card(self.matched_order[0])
                    } else {
                        Selection::App(0)
                    };
                }
                Selection::App(_) => {
                    if dir < 0 && card_n > 0 {
                        self.selection = Selection::Card(self.matched_order[card_n - 1]);
                    }
                }
                Selection::Card(cur) => {
                    let cur_p = self.cards[cur].gallery_pose;
                    let mut best: Option<(f32, usize)> = None;
                    for &idx in &self.matched_order {
                        if idx == cur {
                            continue;
                        }
                        let p = self.cards[idx].gallery_pose;
                        let dy = p.y - cur_p.y;
                        let right_dir = if dir > 0 { dy > 20.0 } else { dy < -20.0 };
                        if right_dir {
                            let score = dy.abs() * 1.5 + (p.x - cur_p.x).abs();
                            if best.map(|(b, _)| score < b).unwrap_or(true) {
                                best = Some((score, idx));
                            }
                        }
                    }
                    if let Some((_, next)) = best {
                        self.selection = Selection::Card(next);
                    } else if dir > 0 && app_n > 0 {
                        self.selection = Selection::App(0);
                    }
                }
            }
            return;
        }

        let cur_linear = match self.selection {
            Selection::None => None,
            Selection::Card(idx) => self.matched_order.iter().position(|&c| c == idx),
            Selection::App(idx) => Some(card_n + idx),
        };
        let next_linear = match cur_linear {
            None => {
                if dir >= 0 {
                    0
                } else {
                    total - 1
                }
            }
            Some(pos) => ((pos as isize + dir as isize).rem_euclid(total as isize)) as usize,
        };
        self.selection = if next_linear < card_n {
            Selection::Card(self.matched_order[next_linear])
        } else {
            Selection::App(next_linear - card_n)
        };
    }

    fn handle_event(&mut self, ev: Event, catalog: &mut AppCatalog, ui: &Ui) {
        if self.is_closing() {
            return;
        }
        match ev {
            Event::MouseMove(pt) => self.mouse = pt,
            Event::Char(ch) => {
                if ch >= ' ' && ch != '\x7f' {
                    let mut q = self.query.clone();
                    q.push(ch);
                    self.set_query(q, catalog);
                }
            }
            Event::KeyDown { vk, ctrl, shift } => {
                if vk == VK_BACK.0 {
                    if !self.query.is_empty() {
                        let mut q = self.query.clone();
                        if ctrl {
                            q.clear();
                        } else {
                            q.pop();
                        }
                        self.set_query(q, catalog);
                    }
                } else if vk == VK_ESCAPE.0 {
                    if !self.query.is_empty() {
                        self.set_query(String::new(), catalog);
                    } else {
                        self.start_close_cancel();
                    }
                } else if vk == VK_RETURN.0 {
                    match self.selection {
                        Selection::Card(i) => self.activate_card(i),
                        Selection::App(i) => self.activate_app(i),
                        Selection::None => {
                            if let Some(h) = self.hovered {
                                self.activate_card(h);
                            } else if let Some(&first) = self.matched_order.first() {
                                self.activate_card(first);
                            }
                        }
                    }
                } else if vk == VK_RIGHT.0 {
                    self.move_selection(1, false);
                } else if vk == VK_LEFT.0 {
                    self.move_selection(-1, false);
                } else if vk == VK_TAB.0 {
                    self.move_selection(if shift { -1 } else { 1 }, false);
                } else if vk == VK_DOWN.0 {
                    self.move_selection(1, true);
                } else if vk == VK_UP.0 {
                    self.move_selection(-1, true);
                } else if vk == VK_DELETE.0 {
                    let victim = match self.selection {
                        Selection::Card(i) => Some(i),
                        _ => self.hovered,
                    };
                    if let Some(i) = victim {
                        if self.live_mode && !self.cards[i].hwnd.0.is_null() {
                            windows_list::close(self.cards[i].hwnd);
                        }
                    }
                }
            }
            Event::LeftDown(pt) => {
                self.mouse = pt;
                self.update_hover();

                // 1. Close button on hovered card.
                if let Some(h) = self.hovered {
                    if hit_close_btn(&self.cards[h].spring.now, pt, self.look, self.res) {
                        if self.live_mode && !self.cards[h].hwnd.0.is_null() {
                            windows_list::close(self.cards[h].hwnd);
                        }
                        return;
                    }
                }

                // 2. Card click.
                if let Some(h) = self.hovered {
                    self.activate_card(h);
                    return;
                }

                // 3. App capsule click.
                let rects = ui.app_capsule_rects(&self.app_results, self.res);
                for (i, r) in rects.iter().enumerate() {
                    if pt[0] >= r[0] && pt[0] <= r[2] && pt[1] >= r[1] && pt[1] <= r[3] {
                        self.activate_app(i);
                        return;
                    }
                }

                // 4. Search pill click: keep Loft open.
                let pr = ui::pill_rect(self.res);
                if pt[0] >= pr[0] && pt[0] <= pr[2] && pt[1] >= pr[1] && pt[1] <= pr[3] {
                    return;
                }

                // 5. Empty space: close returning to where we were.
                self.start_close_cancel();
            }
            Event::MiddleDown(pt) => {
                self.mouse = pt;
                self.update_hover();
                if let Some(h) = self.hovered {
                    if self.live_mode && !self.cards[h].hwnd.0.is_null() {
                        windows_list::close(self.cards[h].hwnd);
                    }
                }
            }
            Event::LostFocus | Event::Open | Event::OpenToggle | Event::QuitApp => {}
        }
    }

    fn prune_closed_windows(&mut self, catalog: &mut AppCatalog) {
        if !self.live_mode || self.is_closing() {
            return;
        }
        let before = self.cards.len();
        self.cards
            .retain(|c| c.hwnd.0.is_null() || windows_list::is_alive_and_visible(c.hwnd));
        if self.cards.len() != before {
            self.hovered = None;
            self.refilter(catalog);
        }
    }

    fn poll_captures(&mut self, cap: &Capturer, start_time: Instant) {
        for (id, wc) in self.started.iter().flat_map(|rx| rx.try_iter()) {
            if let Some(c) = self.cards.iter_mut().find(|c| c.id == id) {
                c.capture = Some(wc);
            }
        }
        for c in &mut self.cards {
            if let Some(ref mut wc) = c.capture {
                if wc.poll(cap) && c.first_frame_ms.is_none() {
                    c.first_frame_ms = Some(start_time.elapsed().as_secs_f64() * 1000.0);
                }
                if wc.has_picture() {
                    c.static_srv = None; // the picture it took off with is no longer needed
                }
            }
        }
    }

    fn update_hover(&mut self) {
        let flying = matches!(self.phase, Phase::Open { elapsed } if elapsed < 0.4);
        if self.is_closing() || flying {
            self.hovered = None;
            return;
        }
        // Keep current card hovered while cursor sits on its X close badge.
        if let Some(h) = self.hovered {
            if h < self.cards.len()
                && self.cards[h].matched
                && self.cards[h].spring.now.alpha > 0.2
                && hit_close_btn(&self.cards[h].spring.now, self.mouse, self.look, self.res)
            {
                return;
            }
        }

        let mut order: Vec<usize> = (0..self.cards.len())
            .filter(|&i| self.cards[i].matched && self.cards[i].spring.now.alpha > 0.2)
            .collect();
        // Front-to-back: smaller z first, then frontmost z_order first.
        order.sort_by(|&a, &b| {
            self.cards[a]
                .spring
                .now
                .z
                .total_cmp(&self.cards[b].spring.now.z)
                .then_with(|| self.cards[a].z_order.cmp(&self.cards[b].z_order))
        });

        self.hovered = order
            .into_iter()
            .find(|&i| layout::hit(&self.cards[i].spring.now, self.mouse, self.look, self.res));
    }

    fn step(&mut self, dt: f32) {
        let dt = dt.clamp(0.0, 0.05);
        self.t += dt;
        self.caret_t += dt;

        let u = self.res[1] / 1200.0;
        let mut focus_hwnd_now: Option<HWND> = None;
        let mut launch_aumid_now: Option<String> = None;

        match self.phase {
            Phase::Open { ref mut elapsed } => {
                *elapsed += dt;
                let p = (*elapsed / OPEN_DURATION).clamp(0.0, 1.0);
                self.open = 1.0 - (1.0 - p).powi(3);
            }
            Phase::Closing {
                ref mut elapsed,
                start_open,
                ref mut focused,
                target_hwnd,
                ref launch_aumid,
                ..
            } => {
                *elapsed += dt;
                let p = (*elapsed / CLOSE_DURATION).clamp(0.0, 1.0);
                self.open = start_open * (1.0 - p).powi(3);

                if !*focused && *elapsed >= (CLOSE_DURATION - FOCUS_LEAD) {
                    *focused = true;
                    if self.live_mode {
                        focus_hwnd_now = target_hwnd;
                        launch_aumid_now = launch_aumid.clone();
                    }
                }
                if *elapsed >= CLOSE_DURATION {
                    self.done = true;
                }
            }
        }

        if let Some(aumid) = launch_aumid_now {
            apps::launch(&aumid);
        } else if let Some(hwnd) = focus_hwnd_now {
            windows_list::focus(hwnd);
        }

        // Smooth camera look toward cursor.
        let nx = (self.mouse[0] / self.res[0] * 2.0 - 1.0).clamp(-1.0, 1.0);
        let ny = (self.mouse[1] / self.res[1] * 2.0 - 1.0).clamp(-1.0, 1.0);
        let want_look = [nx * 0.045 * self.open, ny * 0.028 * self.open];
        let lk = 1.0 - (-10.0 * dt).exp();
        self.look[0] += (want_look[0] - self.look[0]) * lk;
        self.look[1] += (want_look[1] - self.look[1]) * lk;

        self.update_hover();

        let hover_k = 1.0 - (-dt / 0.045).exp();
        let live_k = 1.0 - (-dt / 0.06).exp();
        let hovered = self.hovered;
        let selected_card = match self.selection {
            Selection::Card(i) => Some(i),
            _ => None,
        };

        let (closing, open_elapsed, activated_card) = match self.phase {
            Phase::Open { elapsed } => (false, elapsed, None),
            Phase::Closing { activated_card, .. } => (true, 10.0, activated_card),
        };

        for (i, c) in self.cards.iter_mut().enumerate() {
            let has_pic = c.static_srv.is_some()
                || c.capture.as_ref().is_some_and(|wc| wc.has_picture());
            if has_pic {
                c.live += (1.0 - c.live) * live_k;
                if c.live > 0.995 {
                    c.live = 1.0;
                }
            }

            let want_hover = if !closing && (hovered == Some(i) || selected_card == Some(i)) {
                1.0
            } else {
                0.0
            };
            c.hover += (want_hover - c.hover) * hover_k;

            if closing {
                let goal = if c.minimized && activated_card != Some(i) {
                    c.start_pose
                } else {
                    c.home
                };
                c.spring.step(goal, 26.0, dt);
            } else if open_elapsed >= c.delay && (has_pic || c.minimized || open_elapsed > 0.45) {
                let mut goal = c.target;
                if hovered == Some(i) && c.matched {
                    goal.z -= 70.0 * u;
                }
                c.spring.step(goal, 11.0, dt);
            }
        }
    }

    fn render(&self, gpu: &Gpu, ui: &mut Ui) -> Result<()> {
        let u = self.res[1] / 1200.0;
        let closing = self.is_closing();
        let priority_card = match self.phase {
            Phase::Closing { activated_card, .. } => activated_card,
            Phase::Open { .. } => self.hovered.or(match self.selection {
                Selection::Card(i) => Some(i),
                _ => None,
            }),
        };

        let mut order: Vec<usize> = (0..self.cards.len()).collect();
        // Back-to-front: larger z first, then lower z-order first (higher index), priority card last.
        order.sort_by(|&a, &b| {
            let pa = (priority_card == Some(a)) as u8;
            let pb = (priority_card == Some(b)) as u8;
            pa.cmp(&pb)
                .then_with(|| {
                    self.cards[b]
                        .spring
                        .now
                        .z
                        .total_cmp(&self.cards[a].spring.now.z)
                })
                .then_with(|| self.cards[b].z_order.cmp(&self.cards[a].z_order))
        });

        let selected_card = match self.selection {
            Selection::Card(i) => Some(i),
            _ => None,
        };
        let selected_app = match self.selection {
            Selection::App(i) => Some(i),
            _ => None,
        };

        let mut draw_cards = Vec::with_capacity(order.len());
        let mut ui_cards = Vec::with_capacity(order.len());
        for &i in &order {
            let c = &self.cards[i];
            let p = c.spring.now;
            let home_r = if c.maximized { 0.0 } else { 8.0 * u };
            let radius = home_r + (14.0 * u - home_r) * self.open;
            let (srv, src_uv) = match c.capture.as_ref().filter(|wc| wc.has_picture()) {
                Some(wc) => (wc.srv(), wc.used_uv()),
                None => (c.static_srv.as_ref(), [1.0, 1.0]),
            };
            draw_cards.push(DrawCard {
                cb: CardCB {
                    at: [p.x, p.y, p.z],
                    yaw: p.yaw,
                    size: [p.w.max(1.0), p.h.max(1.0)],
                    alpha: p.alpha.clamp(0.0, 1.0),
                    hover: c.hover.clamp(0.0, 1.0),
                    src_uv,
                    radius,
                    live: if srv.is_some() { c.live } else { 0.0 },
                    tint: c.tint,
                    closing: match self.phase {
                        Phase::Closing { elapsed, .. } => (elapsed / CLOSE_DURATION).min(1.0),
                        Phase::Open { .. } => 0.0,
                    },
                },
                srv,
            });
            ui_cards.push(UiCard {
                id: c.id,
                pose: p,
                title: &c.title,
                icon: &c.icon,
                minimized: srv.is_none() || c.live < 0.5,
                label: (1.0 - ((p.w - c.target.w).abs() + (p.y - c.target.y).abs()) / (0.12 * c.target.w)).clamp(0.0, 1.0),
                hovered: !closing && self.hovered == Some(i),
                selected: !closing && selected_card == Some(i),
            });
        }

        let caret_on = ((self.caret_t / 0.53) as u32) % 2 == 0;
        let empty_results =
            !self.query.trim().is_empty() && self.matched_order.is_empty() && self.app_results.is_empty();

        ui.draw(&UiFrame {
            res: self.res,
            look: self.look,
            open: self.open,
            query: &self.query,
            caret_on,
            cards: &ui_cards,
            apps: &self.app_results,
            selected_app,
            empty_results,
        })?;

        let frame_cb = FrameCB {
            res: self.res,
            look: self.look,
            open: self.open,
            t: self.t,
            mouse: self.mouse,
        };
        gpu.draw(&frame_cb, &draw_cards)
    }
}

fn hit_close_btn(p: &Pose, pt: [f32; 2], look: [f32; 2], res: [f32; 2]) -> bool {
    let (c, r) = ui::close_button(p, look, res);
    let dx = pt[0] - c[0];
    let dy = pt[1] - c[1];
    dx * dx + dy * dy <= r * r
}

fn build_live_cards(
    wins: Vec<WindowInfo>,
    res: [f32; 2],
    capturer: &Capturer,
    gpu: &mut Gpu,
) -> (Vec<Card>, Started, Instant) {
    let u = res[1] / 1200.0;
    let cap_start = Instant::now();
    let (tx, started) = std::sync::mpsc::channel();
    let mut cards = Vec::with_capacity(wins.len());
    for (i, w) in wins.into_iter().enumerate() {
        let home = layout::home(w.rect);
        let start_pose = if w.minimized {
            Pose {
                x: res[0] * 0.5,
                y: res[1] - 40.0 * u,
                z: 0.0,
                w: home.w * 0.2,
                h: home.h * 0.2,
                yaw: 0.0,
                alpha: 0.0,
            }
        } else {
            home
        };
        let stand_in = if w.minimized { StandIn::new(w.hwnd).ok() } else { None };
        let source = if w.minimized { stand_in.as_ref().map(|s| s.hwnd) } else { Some(w.hwnd) };
        if let Some(source) = source {
            // Starting a capture blocks for about 60 ms, so each one gets its own short thread.
            let (capturer, tx) = (capturer.clone(), tx.clone());
            let (id, hwnd) = (w.hwnd.0 as usize as u64, source.0 as usize);
            std::thread::spawn(move || {
                if let Ok(wc) = capturer.start(HWND(hwnd as *mut _)) {
                    let _ = tx.send((id, wc)); // Loft already closed: dropping it stops the capture
                }
            });
        }
        cards.push(Card {
            id: w.hwnd.0 as usize as u64,
            hwnd: w.hwnd,
            title: w.title,
            app: w.app,
            home,
            start_pose,
            gallery_pose: home,
            target: home,
            spring: Spring::at(start_pose),
            delay: i as f32 * 0.014,
            minimized: w.minimized,
            maximized: w.maximized,
            hover: 0.0,
            live: 0.0,
            tint: w.tint,
            icon: w.icon,
            z_order: i,
            matched: true,
            capture: None,
            _stand_in: stand_in,
            static_srv: None,
            first_frame_ms: None,
        });
    }

    // Live pictures take about 0.2 s to arrive. Uncovered windows lift off at once with the picture
    // already on screen; covered ones wait for theirs at home, unseen, and then come out.
    gpu.capture_frozen_desktop();
    let homes: Vec<Option<Pose>> = cards.iter().map(|c| (!c.minimized).then_some(c.home)).collect();
    for (i, c) in cards.iter_mut().enumerate().filter(|(_, c)| !c.minimized) {
        let covered = homes[..i].iter().flatten().any(|o| {
            (o.x - c.home.x).abs() * 2.0 < o.w + c.home.w && (o.y - c.home.y).abs() * 2.0 < o.h + c.home.h
        });
        c.static_srv = if covered { None } else { gpu.snapshot(&c.home) };
        if c.static_srv.is_some() {
            c.live = 1.0;
        } else {
            c.spring.now.alpha = 0.0;
        }
    }

    (cards, started, cap_start)
}

struct RenderStack {
    screen: RECT,
    gpu: Gpu,
    ui: Ui,
    capturer: Capturer,
}

impl RenderStack {
    fn new(hwnd: HWND, screen: RECT) -> Result<Self> {
        let mut gpu = Gpu::new(Some(hwnd), screen, None)?;
        gpu.refresh_wallpaper();
        let ui = Ui::new(gpu.device(), gpu.ui_texture(), gpu.size())?;
        let capturer = Capturer::new(gpu.device(), gpu.context())?;
        Ok(Self { screen, gpu, ui, capturer })
    }
}

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");

fn starts_with_windows() -> bool {
    unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, w!("Loft"), RRF_RT_REG_SZ, None, None, None).is_ok() }
}

/// Only ever called from the tray menu: starting with Windows is the user's choice.
fn set_start_with_windows(on: bool) {
    unsafe {
        if !on {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, w!("Loft"));
        } else if let Ok(exe) = std::env::current_exe() {
            let line: Vec<u16> = format!("\"{}\" --hidden\0", exe.display()).encode_utf16().collect();
            let bytes = (line.len() * 2) as u32;
            let _ = RegSetKeyValueW(HKEY_CURRENT_USER, RUN_KEY, w!("Loft"), REG_SZ.0, Some(line.as_ptr().cast()), bytes);
        }
    }
}

fn main() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let _com = unsafe { ComGuard(CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok()) };

    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(|s| s.as_str()) == Some("--demo") {
        let dir = args.get(2).cloned().unwrap_or_else(|| "demo".to_string());
        if let Err(e) = run_demo(&dir) {
            let _ = std::fs::create_dir_all(&dir);
            let _ = std::fs::write(format!("{dir}/error.txt"), format!("{e}\n"));
            std::process::exit(1);
        }
        return;
    }

    if args.get(1).map(|s| s.as_str()) == Some("--live") {
        let dir = args.get(2).cloned().unwrap_or_else(|| "live".to_string());
        if let Err(e) = run_live(&dir) {
            let _ = std::fs::create_dir_all(&dir);
            let _ = std::fs::write(format!("{dir}/error.txt"), format!("{e}\n"));
            std::process::exit(1);
        }
        return;
    }

    let open_msg = unsafe { RegisterWindowMessageW(w!("LoftOpenExistingMessage")) };
    if args.get(1).map(|s| s.as_str()) == Some("--ui") {
        OPEN_MSG.with(|m| m.set(open_msg));
        if let Err(e) = run_ui() {
            show_error(&e);
        }
        return;
    }
    let _mutex = match acquire_single_instance(open_msg) {
        Ok(Some(m)) => m,
        Ok(None) => return,
        Err(e) => {
            show_error(&e);
            return;
        }
    };

    if let Err(e) = run_host(open_msg) {
        show_error(&e);
    }
}

fn acquire_single_instance(open_msg: u32) -> Result<Option<MutexGuard>> {
    unsafe {
        let h = CreateMutexW(None, true, w!("Local\\LoftSingleInstance"))?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(h);
            let target = FindWindowW(w!("LoftHostClass"), PCWSTR::null()).unwrap_or(HWND_BROADCAST);
            let _ = PostMessageW(Some(target), open_msg, WPARAM(0), LPARAM(0));
            return Ok(None);
        }
        Ok(Some(MutexGuard(h)))
    }
}

/// The part that stays: tray icon and hotkey, nothing graphical. The pictures live in a second
/// process that leaves shortly after its last use, taking all its memory with it.
fn run_host(open_msg: u32) -> Result<()> {
    let _host = HostWindow::create(open_msg)?;
    let mut ui: Option<Child> = None;
    if !std::env::args().any(|a| a == "--hidden") {
        open_ui(&mut ui, open_msg)?;
    }
    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        for ev in drain_events() {
            match ev {
                Event::Open | Event::OpenToggle => open_ui(&mut ui, open_msg)?,
                Event::QuitApp => unsafe { PostQuitMessage(0) },
                _ => {}
            }
        }
    }
    if let Some(mut child) = ui {
        let _ = child.kill();
    }
    Ok(())
}

fn open_ui(ui: &mut Option<Child>, open_msg: u32) -> Result<()> {
    let running = ui.as_mut().is_some_and(|c| matches!(c.try_wait(), Ok(None)));
    if let Some(child) = ui.as_ref().filter(|_| running) {
        unsafe {
            // Only the process that got the hotkey may take the foreground; pass that on.
            let _ = AllowSetForegroundWindow(child.id());
            if let Ok(overlay) = FindWindowW(w!("LoftOverlayClass"), PCWSTR::null()) {
                let _ = PostMessageW(Some(overlay), open_msg, WPARAM(0), LPARAM(0));
            }
        }
        return Ok(());
    }
    let child = std::env::current_exe().and_then(|exe| Command::new(exe).arg("--ui").spawn());
    let child = child.map_err(|e| Error::new(E_FAIL, e.to_string()))?;
    unsafe {
        let _ = AllowSetForegroundWindow(child.id());
    }
    *ui = Some(child);
    Ok(())
}

/// Shows Loft, then stays warm for a moment in case it is needed again.
fn run_ui() -> Result<()> {
    let mut catalog = AppCatalog::start_background();
    let overlay = OverlayWindow::create()?;
    let mut stack: Option<RenderStack> = Some(RenderStack::new(overlay.hwnd, screen_under_mouse())?);

    let mut want_open = true;
    let mut quit = false;

    while !quit {
        if want_open {
            want_open = false;

            // Loft opens where the mouse is. Another monitor, or a new size, needs everything made again.
            let screen = screen_under_mouse();
            if stack.as_ref().is_some_and(|s| s.screen != screen) {
                stack = None;
            }
            overlay.cover(screen);
            if stack.is_none() {
                match RenderStack::new(overlay.hwnd, screen) {
                    Ok(s) => stack = Some(s),
                    Err(_) => {
                        overlay.hide();
                        continue;
                    }
                }
            }

            let Some(ref mut st) = stack else {
                continue;
            };
            let prev_fg = unsafe { GetForegroundWindow() };
            let res = st.gpu.size();

            st.gpu.refresh_wallpaper();
            let origin = [screen.left as f32, screen.top as f32];
            let wins = windows_list::enumerate(origin, res, MAX_WINDOWS);
            st.ui.clear_card_icons();
            let signal = ThumbnailSignal::show();
            let (cards, started, cap_start) = build_live_cards(wins, res, &st.capturer, &mut st.gpu);

            let mut session = Session::new(res, prev_fg, cards, cursor_pos(origin), true);
            session.started = Some(started);

            // Render initial t=0 frame before showing overlay.
            if session.render(&st.gpu, &mut st.ui).is_err() {
                overlay.hide();
                drop(session);
                st.gpu.release_duplication();
                stack = None;
                continue;
            }

            let _ = drain_events();
            overlay.show();

            let mut last = Instant::now();
            let mut last_alive_check = Instant::now();
            let mut render_failed = false;

            while !session.done && !quit {
                if !pump_messages_nonblocking() {
                    quit = true;
                    break;
                }

                let mut instant_hide = false;
                for ev in drain_events() {
                    match ev {
                        Event::QuitApp => {
                            quit = true;
                            break;
                        }
                        Event::LostFocus => {
                            if !session.is_closing() {
                                instant_hide = true;
                                break;
                            }
                        }
                        Event::Open => {}
                        Event::OpenToggle => {
                            if !session.is_closing() {
                                session.start_close_cancel();
                            }
                        }
                        other => session.handle_event(other, &mut catalog, &st.ui),
                    }
                }
                if instant_hide || quit {
                    break;
                }

                if last_alive_check.elapsed() >= Duration::from_millis(200) {
                    last_alive_check = Instant::now();
                    session.prune_closed_windows(&mut catalog);
                }

                session.poll_captures(&st.capturer, cap_start);

                let now = Instant::now();
                let dt = now.duration_since(last).as_secs_f32();
                last = now;
                session.step(dt);

                if session.render(&st.gpu, &mut st.ui).is_err() {
                    render_failed = true;
                    break;
                }
            }

            overlay.hide();
            drop(session);
            drop(signal);
            st.gpu.release_duplication();
            if render_failed {
                stack = None;
            }
            if quit {
                break;
            }
        }

        // Hidden: asleep, with no captures held, until the next opening or the end of the wait.
        unsafe {
            let timer = SetTimer(Some(overlay.hwnd), 1, WARM_MS, None);
            let mut msg = MSG::default();
            let got = GetMessageW(&mut msg, None, 0, 0).0 > 0;
            let _ = KillTimer(Some(overlay.hwnd), timer);
            if !got || (msg.message == WM_TIMER && msg.hwnd == overlay.hwnd && msg.wParam.0 == 1) {
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        for ev in drain_events() {
            match ev {
                Event::Open | Event::OpenToggle => want_open = true,
                Event::QuitApp => quit = true,
                _ => {}
            }
        }
    }

    Ok(())
}

fn run_demo(dir: &str) -> Result<()> {
    std::fs::create_dir_all(dir).map_err(|e| Error::new(E_FAIL, e.to_string()))?;

    const W: u32 = 1920;
    const H: u32 = 1200;
    const DT: f32 = 1.0 / 60.0;

    let mut gpu = Gpu::new(None, screen_under_mouse(), Some((W, H)))?;
    let res = gpu.size();
    let mut ui = Ui::new(gpu.device(), gpu.ui_texture(), res)?;

    let wall_px = gen_demo_wallpaper(1024, 640);
    gpu.set_static_wallpaper(1024, 640, &wall_px)?;

    struct DemoWinSpec {
        title: &'static str,
        app: &'static str,
        rect: [f32; 4],
        minimized: bool,
        maximized: bool,
        accent: [u8; 3],
        bg: [u8; 3],
        style: u8,
    }

    let specs = [
        DemoWinSpec {
            title: "Loft - Visual Studio Code",
            app: "Visual Studio Code",
            rect: [0.0, 0.0, 1920.0, 1140.0],
            minimized: false,
            maximized: true,
            accent: [45, 130, 235],
            bg: [28, 34, 46],
            style: 0,
        },
        DemoWinSpec {
            title: "Budget 2027 - Sheets",
            app: "Sheets",
            rect: [140.0, 90.0, 1340.0, 890.0],
            minimized: false,
            maximized: false,
            accent: [34, 168, 97],
            bg: [248, 251, 249],
            style: 1,
        },
        DemoWinSpec {
            title: "Team chat",
            app: "Slack",
            rect: [820.0, 130.0, 1780.0, 990.0],
            minimized: false,
            maximized: false,
            accent: [122, 66, 214],
            bg: [250, 249, 253],
            style: 2,
        },
        DemoWinSpec {
            title: "Lisbon trip - Photos",
            app: "Photos",
            rect: [240.0, 160.0, 1400.0, 960.0],
            minimized: false,
            maximized: false,
            accent: [245, 132, 52],
            bg: [252, 249, 244],
            style: 3,
        },
        DemoWinSpec {
            title: "Product Roadmap - Notion",
            app: "Notion",
            rect: [420.0, 110.0, 1480.0, 920.0],
            minimized: false,
            maximized: false,
            accent: [232, 82, 112],
            bg: [252, 252, 253],
            style: 4,
        },
        DemoWinSpec {
            title: "Design System - Figma",
            app: "Figma",
            rect: [100.0, 150.0, 1160.0, 870.0],
            minimized: false,
            maximized: false,
            accent: [20, 184, 166],
            bg: [244, 248, 249],
            style: 5,
        },
        DemoWinSpec {
            title: "Trip itinerary - Notes",
            app: "Notes",
            rect: [1120.0, 180.0, 1800.0, 1020.0],
            minimized: false,
            maximized: false,
            accent: [234, 179, 8],
            bg: [254, 252, 242],
            style: 6,
        },
        DemoWinSpec {
            title: "Inbox - Mail",
            app: "Mail",
            rect: [360.0, 200.0, 1560.0, 1000.0],
            minimized: true,
            maximized: false,
            accent: [56, 142, 246],
            bg: [245, 249, 255],
            style: 0,
        },
        DemoWinSpec {
            title: "Spotify",
            app: "Spotify",
            rect: [460.0, 180.0, 1460.0, 980.0],
            minimized: true,
            maximized: false,
            accent: [30, 215, 96],
            bg: [24, 30, 26],
            style: 0,
        },
    ];

    // Build fake frozen desktop by compositing non-minimized windows onto the fake wallpaper.
    let mut desk_px = gen_demo_wallpaper(W, H);
    let mut win_pics: Vec<Option<(u32, u32, Vec<u8>)>> = Vec::with_capacity(specs.len());
    for sp in &specs {
        if sp.minimized {
            win_pics.push(None);
        } else {
            let pw = (sp.rect[2] - sp.rect[0]).round().max(64.0) as u32;
            let ph = (sp.rect[3] - sp.rect[1]).round().max(64.0) as u32;
            let pic = gen_demo_window(pw, ph, sp.accent, sp.bg, sp.style);
            win_pics.push(Some((pw, ph, pic)));
        }
    }
    for (sp, pic) in specs.iter().zip(win_pics.iter()).rev() {
        if let Some((pw, ph, ref px)) = pic {
            blit_rect(&mut desk_px, W, H, px, *pw, *ph, sp.rect[0] as i32, sp.rect[1] as i32);
        }
    }
    gpu.set_static_frozen(W, H, &desk_px);

    let u = res[1] / 1200.0;
    let mut cards = Vec::with_capacity(specs.len());
    for (i, (sp, pic)) in specs.into_iter().zip(win_pics.into_iter()).enumerate() {
        let icon = gen_demo_icon(ICON_SIZE, sp.accent, i as u8);
        let tint = windows_list::average_icon_color(&icon);
        let home = layout::home(sp.rect);
        let start_pose = if sp.minimized {
            Pose {
                x: res[0] * 0.5,
                y: res[1] - 40.0 * u,
                z: 0.0,
                w: home.w * 0.2,
                h: home.h * 0.2,
                yaw: 0.0,
                alpha: 0.0,
            }
        } else {
            home
        };
        let static_srv = match pic {
            Some((pw, ph, px)) => Some(gpu.create_pic_texture(pw, ph, &px)?),
            None => None,
        };
        let has_pic = static_srv.is_some();
        cards.push(Card {
            id: (i + 1) as u64,
            hwnd: HWND::default(),
            title: sp.title.to_string(),
            app: sp.app.to_string(),
            home,
            start_pose,
            gallery_pose: home,
            target: home,
            spring: Spring::at(start_pose),
            delay: i as f32 * 0.014,
            minimized: sp.minimized,
            maximized: sp.maximized,
            hover: 0.0,
            live: if has_pic { 1.0 } else { 0.0 },
            tint,
            icon,
            z_order: i,
            matched: true,
            capture: None,
            _stand_in: None,
            static_srv,
            first_frame_ms: None,
        });
    }

    let mut catalog = AppCatalog::from_static(vec![
        (
            "Trim Studio".into(),
            "demo.trimstudio".into(),
            gen_demo_icon(APP_ICON_SIZE, [239, 98, 68], 10),
        ),
        (
            "Trip Planner".into(),
            "demo.tripplanner".into(),
            gen_demo_icon(APP_ICON_SIZE, [42, 165, 224], 11),
        ),
        (
            "Terminal".into(),
            "demo.terminal".into(),
            gen_demo_icon(APP_ICON_SIZE, [52, 62, 78], 12),
        ),
        (
            "Calculator".into(),
            "demo.calculator".into(),
            gen_demo_icon(APP_ICON_SIZE, [99, 102, 241], 13),
        ),
        (
            "Calendar".into(),
            "demo.calendar".into(),
            gen_demo_icon(APP_ICON_SIZE, [236, 72, 153], 14),
        ),
    ]);

    let mut session = Session::new(res, HWND::default(), cards, [res[0] * 0.5, res[1] * 0.5], false);

    let mut total_ms = 0.0f64;
    let mut frames = 0u64;
    let mut render_timed = |sess: &Session, ui: &mut Ui| -> Result<()> {
        let t0 = Instant::now();
        sess.render(&gpu, ui)?;
        gpu.finish_gpu()?;
        total_ms += t0.elapsed().as_secs_f64() * 1000.0;
        frames += 1;
        Ok(())
    };

    // Frame at t = 0.00 s
    render_timed(&session, &mut ui)?;
    gpu.save_bmp(&format!("{dir}/open_0.00.bmp"))?;

    let mut did_hover = false;
    let mut did_tri = false;
    let mut did_zzz = false;
    let mut did_clear = false;
    let mut activated_at: Option<f32> = None;

    let mut shot_open_008 = false;
    let mut shot_open_020 = false;
    let mut shot_open_045 = false;
    let mut shot_open_120 = false;
    let mut shot_hover = false;
    let mut shot_tri = false;
    let mut shot_zzz = false;
    let mut shot_act_008 = false;
    let mut shot_act_020 = false;

    while !session.done && session.t < 5.0 {
        let t = session.t;
        if !did_hover && t >= 1.35 {
            did_hover = true;
            let p = session.cards[2].gallery_pose;
            let (pt, _) = layout::project([p.x, p.y, p.z], session.look, res);
            session.mouse = pt;
        }
        if !did_tri && t >= 2.00 {
            did_tri = true;
            session.mouse = [res[0] * 0.52, res[1] * 0.48];
            session.set_query("tri".to_string(), &mut catalog);
        }
        if !did_zzz && t >= 2.80 {
            did_zzz = true;
            session.set_query("zzz".to_string(), &mut catalog);
        }
        if !did_clear && t >= 3.55 {
            did_clear = true;
            session.set_query(String::new(), &mut catalog);
        }
        if activated_at.is_none() && t >= 4.20 {
            activated_at = Some(t);
            session.activate_card(1);
        }

        session.step(DT);
        render_timed(&session, &mut ui)?;

        let now_t = session.t;
        if !shot_open_008 && now_t + 1e-4 >= 0.08 {
            shot_open_008 = true;
            gpu.save_bmp(&format!("{dir}/open_0.08.bmp"))?;
        }
        if !shot_open_020 && now_t + 1e-4 >= 0.20 {
            shot_open_020 = true;
            gpu.save_bmp(&format!("{dir}/open_0.20.bmp"))?;
        }
        if !shot_open_045 && now_t + 1e-4 >= 0.45 {
            shot_open_045 = true;
            gpu.save_bmp(&format!("{dir}/open_0.45.bmp"))?;
        }
        if !shot_open_120 && now_t + 1e-4 >= 1.20 {
            shot_open_120 = true;
            gpu.save_bmp(&format!("{dir}/open_1.20.bmp"))?;
        }
        if !shot_hover && now_t + 1e-4 >= 1.80 {
            shot_hover = true;
            gpu.save_bmp(&format!("{dir}/hover_1.80.bmp"))?;
        }
        if !shot_tri && now_t + 1e-4 >= 2.60 {
            shot_tri = true;
            gpu.save_bmp(&format!("{dir}/query_tri_2.60.bmp"))?;
        }
        if !shot_zzz && now_t + 1e-4 >= 3.40 {
            shot_zzz = true;
            gpu.save_bmp(&format!("{dir}/query_zzz_3.40.bmp"))?;
        }
        if let Some(a_t) = activated_at {
            let dt_act = now_t - a_t;
            if !shot_act_008 && dt_act + 1e-4 >= 0.08 {
                shot_act_008 = true;
                gpu.save_bmp(&format!("{dir}/activate_0.08.bmp"))?;
            }
            if !shot_act_020 && dt_act + 1e-4 >= 0.20 {
                shot_act_020 = true;
                gpu.save_bmp(&format!("{dir}/activate_0.20.bmp"))?;
            }
        }
    }

    let mean_ms = if frames > 0 {
        total_ms / frames as f64
    } else {
        0.0
    };
    std::fs::write(format!("{dir}/perf.txt"), format!("{mean_ms:.3}\n"))
        .map_err(|e| Error::new(E_FAIL, e.to_string()))?;
    Ok(())
}

fn run_live(dir: &str) -> Result<()> {
    std::fs::create_dir_all(dir).map_err(|e| Error::new(E_FAIL, e.to_string()))?;

    let screen = screen_under_mouse();
    let origin = [screen.left as f32, screen.top as f32];
    let mut gpu = Gpu::new(None, screen, None)?;
    gpu.refresh_wallpaper();
    let res = gpu.size();
    let mut ui = Ui::new(gpu.device(), gpu.ui_texture(), res)?;
    let capturer = Capturer::new(gpu.device(), gpu.context())?;

    let _signal = ThumbnailSignal::show();
    // Second opening onwards is what people feel: time one warm round first.
    let warm = Instant::now();
    drop(build_live_cards(windows_list::enumerate(origin, res, MAX_WINDOWS), res, &capturer, &mut gpu));
    let first_ms = warm.elapsed().as_millis();
    let warm = Instant::now();
    let wins = windows_list::enumerate(origin, res, MAX_WINDOWS);
    let list_ms = warm.elapsed().as_millis();
    let (cards, started, cap_start) = build_live_cards(wins, res, &capturer, &mut gpu);
    let warm_ms = warm.elapsed().as_millis();

    let mut session = Session::new(res, HWND::default(), cards, [res[0] * 0.5, res[1] * 0.5], false);
    session.started = Some(started);
    session.render(&gpu, &mut ui)?;
    gpu.finish_gpu()?;
    gpu.save_bmp(&format!("{dir}/live0.0.bmp"))?;

    const DT: f32 = 1.0 / 60.0;
    const TOTAL_FRAMES: usize = 90; // 1.5 s at 60 fps
    let loop_start = Instant::now();
    for i in 1..=TOTAL_FRAMES {
        session.poll_captures(&capturer, cap_start);
        session.step(DT);
        session.render(&gpu, &mut ui)?;
        if i == 6 || i == 18 {
            gpu.finish_gpu()?;
            gpu.save_bmp(&format!("{dir}/live0.{i:02}f.bmp"))?;
        }
        let target = Duration::from_secs_f64(i as f64 / 60.0);
        let now = loop_start.elapsed();
        if target > now {
            std::thread::sleep(target - now);
        }
    }
    gpu.finish_gpu()?;
    gpu.save_bmp(&format!("{dir}/live1.5.bmp"))?;

    let total_windows = session.cards.len();
    let non_min = session.cards.iter().filter(|c| !c.minimized).count();
    let delivered: Vec<f64> = session
        .cards
        .iter()
        .filter_map(|c| c.first_frame_ms)
        .collect();
    let mut log = format!(
        "cold ready: {first_ms} ms; warm list: {list_ms} ms, ready: {warm_ms} ms\nwindows: {total_windows} (non-minimized: {non_min})\nframes_delivered: {}\n",
        delivered.len()
    );
    if !delivered.is_empty() {
        let min_ms = delivered.iter().copied().fold(f64::INFINITY, f64::min);
        let max_ms = delivered.iter().copied().fold(0.0f64, f64::max);
        let avg_ms = delivered.iter().sum::<f64>() / delivered.len() as f64;
        log.push_str(&format!(
            "first_frame_ms: min={min_ms:.1} avg={avg_ms:.1} max={max_ms:.1}\n"
        ));
    }
    for c in &session.cards {
        let status = if c.minimized && c.first_frame_ms.is_none() {
            "minimized, no picture".to_string()
        } else if let Some(ms) = c.first_frame_ms {
            format!("{ms:.1} ms, painted: {}, minimized: {}", c.live > 0.5, c.minimized)
        } else {
            "no frame".to_string()
        };
        log.push_str(&format!("  - {} [{}]: {status}\n", c.title, c.app));
    }
    std::fs::write(format!("{dir}/log.txt"), log)
        .map_err(|e| Error::new(E_FAIL, e.to_string()))?;

    drop(session);
    gpu.release_duplication();
    Ok(())
}

fn gen_demo_wallpaper(w: u32, h: u32) -> Vec<u8> {
    let mut px = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        let v = y as f32 / (h.max(1) - 1) as f32;
        for x in 0..w {
            let u = x as f32 / (w.max(1) - 1) as f32;
            let wave = (u * 3.14159 * 1.4 + 0.4).sin() * 0.08;
            let t = (v + wave).clamp(0.0, 1.0);
            let glow = (-((u - 0.65).powi(2) + (v - 0.25).powi(2)) * 4.5).exp() * 0.16;
            let r = (0.45 + 0.52 * t + glow).clamp(0.0, 1.0);
            let g = (0.70 + 0.16 * (1.0 - (t - 0.45).abs() * 1.6) + glow * 0.7).clamp(0.0, 1.0);
            let b = (0.97 - 0.28 * t + glow * 0.3).clamp(0.0, 1.0);
            let i = ((y * w + x) * 4) as usize;
            px[i] = (b * 255.0) as u8;
            px[i + 1] = (g * 255.0) as u8;
            px[i + 2] = (r * 255.0) as u8;
            px[i + 3] = 255;
        }
    }
    px
}

fn gen_demo_window(w: u32, h: u32, accent: [u8; 3], bg: [u8; 3], style: u8) -> Vec<u8> {
    let mut px = vec![0u8; (w * h * 4) as usize];
    let fill = |buf: &mut [u8], x0: u32, y0: u32, x1: u32, y1: u32, rgb: [u8; 3]| {
        let (x0, x1) = (x0.min(w), x1.min(w));
        let (y0, y1) = (y0.min(h), y1.min(h));
        for y in y0..y1 {
            let row = (y * w) as usize;
            for x in x0..x1 {
                let i = (row + x as usize) * 4;
                buf[i] = rgb[2];
                buf[i + 1] = rgb[1];
                buf[i + 2] = rgb[0];
                buf[i + 3] = 255;
            }
        }
    };
    let mix = |a: [u8; 3], b: [u8; 3], t: f32| -> [u8; 3] {
        [
            (a[0] as f32 * (1.0 - t) + b[0] as f32 * t) as u8,
            (a[1] as f32 * (1.0 - t) + b[1] as f32 * t) as u8,
            (a[2] as f32 * (1.0 - t) + b[2] as f32 * t) as u8,
        ]
    };

    fill(&mut px, 0, 0, w, h, bg);
    let title_h = (h / 15).clamp(36, 48);
    let dark = (bg[0] as u16 + bg[1] as u16 + bg[2] as u16) < 300;
    let bar_col = mix(bg, accent, if dark { 0.16 } else { 0.12 });
    fill(&mut px, 0, 0, w, title_h, bar_col);
    // Top accent stripe & traffic/window controls.
    fill(&mut px, 0, 0, w, 4, accent);
    let btn_y0 = title_h / 2 - 5;
    fill(&mut px, w.saturating_sub(36), btn_y0, w.saturating_sub(24), btn_y0 + 10, [232, 92, 92]);
    fill(&mut px, w.saturating_sub(60), btn_y0, w.saturating_sub(48), btn_y0 + 10, [242, 185, 68]);
    fill(&mut px, w.saturating_sub(84), btn_y0, w.saturating_sub(72), btn_y0 + 10, [74, 198, 114]);
    // Title pill bar on the left.
    fill(&mut px, 18, title_h / 2 - 6, (w / 4).max(120), title_h / 2 + 6, mix(bar_col, accent, 0.45));

    let side_w = if style == 0 || style == 2 || style == 4 { w / 5 } else { 0 };
    if side_w > 0 {
        let side_col = mix(bg, accent, if dark { 0.09 } else { 0.08 });
        fill(&mut px, 0, title_h, side_w, h, side_col);
        for row in 0..8u32 {
            let y = title_h + 24 + row * 42;
            if y + 18 >= h {
                break;
            }
            let c = if row == 1 {
                mix(side_col, accent, 0.55)
            } else {
                mix(side_col, if dark { [210, 220, 235] } else { [40, 55, 80] }, 0.22)
            };
            fill(&mut px, 18, y, side_w.saturating_sub(24), y + 16, c);
        }
    }

    let content_x = side_w + 28;
    let content_w = w.saturating_sub(content_x + 28);
    let content_y = title_h + 24;

    if style == 3 {
        // Photo tiles grid.
        let cols = 3u32;
        let gap = 18u32;
        let tw = content_w.saturating_sub(gap * (cols - 1)) / cols;
        let th = (tw * 2 / 3).max(80);
        let palette = [
            [248, 174, 92],
            [72, 180, 226],
            [236, 118, 134],
            [86, 196, 152],
            [148, 132, 232],
            [242, 204, 88],
        ];
        for r in 0..3u32 {
            for c in 0..cols {
                let x = content_x + c * (tw + gap);
                let y = content_y + r * (th + gap);
                if y + th > h.saturating_sub(20) {
                    continue;
                }
                let col = palette[((r * cols + c) as usize) % palette.len()];
                fill(&mut px, x, y, x + tw, y + th, col);
                fill(&mut px, x, y + th * 2 / 3, x + tw, y + th, mix(col, [255, 255, 255], 0.35));
            }
        }
    } else if style == 1 {
        // Spreadsheet header & grid rows.
        fill(&mut px, content_x, content_y, content_x + content_w, content_y + 42, mix(bg, accent, 0.24));
        let rows = 12u32;
        let row_h = ((h.saturating_sub(content_y + 64)) / rows).clamp(24, 48);
        for r in 0..rows {
            let y = content_y + 52 + r * row_h;
            let row_bg = if r % 2 == 0 {
                mix(bg, accent, 0.05)
            } else {
                mix(bg, [220, 230, 226], 0.30)
            };
            fill(&mut px, content_x, y, content_x + content_w, y + row_h - 4, row_bg);
            for c in 0..5u32 {
                let cw = content_w / 5;
                let x = content_x + c * cw + 10;
                let bar = if c == 0 {
                    mix(bg, accent, 0.55)
                } else {
                    mix(bg, [50, 72, 92], 0.25)
                };
                fill(&mut px, x, y + row_h / 3, x + (cw * 3 / 5).max(20), y + row_h / 3 + 9, bar);
            }
        }
    } else {
        // Generic rich app blocks: hero header + rows of content cards/lines.
        let hero_h = (h / 6).clamp(64, 140);
        fill(&mut px, content_x, content_y, content_x + content_w, content_y + hero_h, mix(bg, accent, 0.25));
        fill(
            &mut px,
            content_x + 22,
            content_y + 22,
            content_x + content_w / 2,
            content_y + 42,
            accent,
        );
        let mut y = content_y + hero_h + 24;
        let mut row = 0u32;
        while y + 26 < h.saturating_sub(24) {
            let frac = 50 + ((row * 37 + style as u32 * 19) % 42);
            let bw = (content_w * frac / 100).max(60);
            let line_col = if row % 4 == 0 {
                mix(bg, accent, 0.65)
            } else {
                mix(bg, if dark { [205, 218, 238] } else { [45, 62, 85] }, 0.22)
            };
            fill(&mut px, content_x, y, content_x + bw, y + 18, line_col);
            y += if row % 3 == 2 { 44 } else { 30 };
            row += 1;
        }
    }

    px
}

fn gen_demo_icon(size: u32, accent: [u8; 3], variant: u8) -> Vec<u8> {
    let mut px = vec![0u8; (size * size * 4) as usize];
    let s = size as f32;
    let half = s * 0.5;
    let r = s * 0.24;
    let pad = s * 0.08;
    let bx = half - pad;
    for y in 0..size {
        for x in 0..size {
            let qx = (x as f32 + 0.5 - half).abs() - (bx - r);
            let qy = (y as f32 + 0.5 - half).abs() - (bx - r);
            let d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r;
            let alpha = (0.5 - d).clamp(0.0, 1.0);
            if alpha <= 0.0 {
                continue;
            }
            let vy = y as f32 / s;
            let light = 1.12 - 0.26 * vy;
            let mut rgb = [
                (accent[0] as f32 * light).clamp(0.0, 255.0),
                (accent[1] as f32 * light).clamp(0.0, 255.0),
                (accent[2] as f32 * light).clamp(0.0, 255.0),
            ];
            // Simple crisp inner white mark so each icon looks distinct.
            let nx = (x as f32 + 0.5 - half) / (s * 0.28);
            let ny = (y as f32 + 0.5 - half) / (s * 0.28);
            let glyph = match variant % 4 {
                0 => nx.abs() < 0.85 && (ny.abs() < 0.2 || (ny - 0.55).abs() < 0.18 || (ny + 0.55).abs() < 0.18),
                1 => nx.hypot(ny) < 0.72 && nx.hypot(ny) > 0.34,
                2 => nx.abs() < 0.72 && ny.abs() < 0.55 && (nx.abs() > 0.45 || ny.abs() > 0.30),
                _ => (nx + ny).abs() < 0.26 || (nx - ny).abs() < 0.26 && nx.abs() < 0.72 && ny.abs() < 0.72,
            };
            if glyph {
                rgb = [255.0, 255.0, 255.0];
            }
            let i = ((y * size + x) * 4) as usize;
            // Premultiplied BGRA.
            px[i] = (rgb[2] * alpha) as u8;
            px[i + 1] = (rgb[1] * alpha) as u8;
            px[i + 2] = (rgb[0] * alpha) as u8;
            px[i + 3] = (255.0 * alpha) as u8;
        }
    }
    px
}

fn blit_rect(dst: &mut [u8], dw: u32, dh: u32, src: &[u8], sw: u32, sh: u32, ox: i32, oy: i32) {
    for y in 0..sh {
        let dy = oy + y as i32;
        if dy < 0 || dy >= dh as i32 {
            continue;
        }
        for x in 0..sw {
            let dx = ox + x as i32;
            if dx < 0 || dx >= dw as i32 {
                continue;
            }
            let si = ((y * sw + x) * 4) as usize;
            let di = ((dy as u32 * dw + dx as u32) * 4) as usize;
            dst[di..di + 4].copy_from_slice(&src[si..si + 4]);
        }
    }
}

fn pump_messages_nonblocking() -> bool {
    unsafe {
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            if msg.message == WM_QUIT {
                return false;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    true
}

/// The whole monitor that the mouse is on.
fn screen_under_mouse() -> RECT {
    unsafe {
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST), &mut info);
        info.rcMonitor
    }
}

fn cursor_pos(origin: [f32; 2]) -> [f32; 2] {
    unsafe {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_ok() {
            [pt.x as f32 - origin[0], pt.y as f32 - origin[1]]
        } else {
            [0.0, 0.0]
        }
    }
}

fn load_app_icon(hinst: HINSTANCE) -> HICON {
    unsafe {
        LoadIconW(Some(hinst), PCWSTR(1 as *const u16))
            .or_else(|_| LoadIconW(None, IDI_APPLICATION))
            .unwrap_or_default()
    }
}

fn show_error(err: &Error) {
    let text = format!("Loft could not start, or had to stop.\n\n{err}");
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        MessageBoxW(None, PCWSTR(wide.as_ptr()), w!("Loft"), MB_OK | MB_ICONERROR);
    }
}

fn lparam_point(lp: LPARAM) -> [f32; 2] {
    let x = (lp.0 as u32 & 0xFFFF) as i16 as f32;
    let y = ((lp.0 as u32 >> 16) & 0xFFFF) as i16 as f32;
    [x, y]
}

unsafe extern "system" fn host_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let open_msg = OPEN_MSG.with(|m| m.get());
    if open_msg != 0 && msg == open_msg {
        push_event(Event::Open);
        return LRESULT(0);
    }
    match msg {
        WM_HOTKEY if wparam.0 == HOTKEY_ID as usize => {
            push_event(Event::OpenToggle);
            LRESULT(0)
        }
        WM_TRAY => {
            let ev = (lparam.0 & 0xFFFF) as u32;
            if ev == WM_LBUTTONUP || ev == WM_LBUTTONDBLCLK {
                push_event(Event::OpenToggle);
            } else if ev == WM_RBUTTONUP {
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                if let Ok(menu) = CreatePopupMenu() {
                    let _ = AppendMenuW(menu, MF_STRING, 1, w!("Open Loft"));
                    let tick = if starts_with_windows() { MF_CHECKED } else { MF_UNCHECKED };
                    let _ = AppendMenuW(menu, MF_STRING | tick, 3, w!("Start with Windows"));
                    let _ = AppendMenuW(menu, MF_STRING, 2, w!("Quit Loft"));
                    let _ = SetForegroundWindow(hwnd);
                    let flags =
                        (TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN | TPM_LEFTALIGN).0;
                    let cmd = TrackPopupMenuEx(menu, flags, pt.x, pt.y, hwnd, None).0 as u32;
                    let _ = DestroyMenu(menu);
                    let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
                    if cmd == 1 {
                        push_event(Event::Open);
                    } else if cmd == 2 {
                        push_event(Event::QuitApp);
                    } else if cmd == 3 {
                        set_start_with_windows(!starts_with_windows());
                    }
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            push_event(Event::QuitApp);
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe extern "system" fn overlay_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let open_msg = OPEN_MSG.with(|m| m.get());
    if open_msg != 0 && msg == open_msg {
        push_event(Event::OpenToggle);
        return LRESULT(0);
    }
    match msg {
        WM_MOUSEMOVE => {
            push_event(Event::MouseMove(lparam_point(lparam)));
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            push_event(Event::LeftDown(lparam_point(lparam)));
            LRESULT(0)
        }
        WM_MBUTTONDOWN => {
            push_event(Event::MiddleDown(lparam_point(lparam)));
            LRESULT(0)
        }
        WM_CHAR => {
            if let Some(ch) = char::from_u32(wparam.0 as u32) {
                push_event(Event::Char(ch));
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let ctrl = (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
            let shift = (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0;
            push_event(Event::KeyDown {
                vk: (wparam.0 & 0xFFFF) as u16,
                ctrl,
                shift,
            });
            LRESULT(0)
        }
        WM_ACTIVATE => {
            let low = (wparam.0 & 0xFFFF) as u32;
            if low == WA_INACTIVE {
                if OVERLAY_ACTIVE.with(|a| a.get()) {
                    push_event(Event::LostFocus);
                }
            } else {
                OVERLAY_ACTIVE.with(|a| a.set(true));
            }
            LRESULT(0)
        }
        // Releasing the Alt of the hotkey must not open the (invisible) system menu.
        WM_SYSCOMMAND if wparam.0 & 0xFFF0 == SC_KEYMENU as usize => LRESULT(0),
        WM_CLOSE => {
            push_event(Event::LostFocus);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
