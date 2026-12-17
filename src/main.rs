//! Razer Auto Polling Rate: a tray-only app that raises a Razer mouse's polling
//! rate while a listed game runs and drops it back when none is running.
#![windows_subsystem = "windows"]

use std::{
    ffi::c_void,
    fs,
    mem::{size_of, zeroed},
    path::PathBuf,
    ptr::{null, null_mut},
    sync::{
        atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering::Relaxed},
        OnceLock,
    },
    thread::{self, Thread},
    time::Duration,
};
use windows_sys::{
    core::GUID,
    Win32::{
        Devices::{DeviceAndDriverInstallation::*, HumanInterfaceDevice::*},
        Foundation::*,
        Graphics::Gdi::*,
        Storage::FileSystem::*,
        System::{Diagnostics::ToolHelp::*, LibraryLoader::*, Registry::*, Threading::*},
        UI::{Shell::*, WindowsAndMessaging::*},
    },
};

const APP: &str = "RazerAutoPollingRate";
const RAZER_VID: u16 = 0x1532;
/// Razer products that speak the HyperPolling-era polling-rate protocol.
const PIDS: &[u16] = &[
    0x009F, // Viper Mini Signature Edition
    0x00A4, // Mouse Dock Pro
    0x00B2, // DeathAdder V3 (wired 8K)
    0x00B3, // HyperPolling Wireless Dongle
    0x00B6, 0x00B7, // DeathAdder V3 Pro wired / wireless
    0x00C2, 0x00C3, // DeathAdder V3 Pro wired / wireless (alt)
    0x00C4, 0x00C5, // DeathAdder V3 HyperSpeed wired / wireless
    0x00C1, // Viper V3 Pro
    0x00BE, 0x00BF, // DeathAdder V4 Pro
    0x00E5, 0x00E6, // Viper V4 Pro
];
/// Polling rate in Hz -> protocol byte.
const RATES: [(u32, u8); 7] =
    [(8000, 0x01), (4000, 0x02), (2000, 0x04), (1000, 0x08), (500, 0x10), (250, 0x20), (125, 0x40)];
const IDLE_RATES: [u32; 4] = [125, 250, 500, 1000];
const DEFAULT_GAME_RATE: u32 = 8000;
const BLUE: u32 = 0x3D8BFF;
const GREEN: u32 = 0x44D62C;
const GREY: u32 = 0x8A8A8A;
const FONT: &str = "Bahnschrift SemiBold Condensed";
const WM_TRAY: u32 = WM_APP + 1;
const SEED: &str = "# One game per line: <process name> <polling rate>\r\n\
# Rates: 125 250 500 1000 2000 4000 8000 (8000 if left out). Saved changes apply within 3 s.\r\n\
# FortniteClient-Win64-Shipping.exe 8000\r\n";

static LOWER: AtomicU32 = AtomicU32::new(500);
static ADDED: AtomicBool = AtomicBool::new(false);
static HWND_: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
static WORKER: OnceLock<Thread> = OnceLock::new();

fn w(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

// ---------- config ----------

/// Same folder the original Electron app used, so existing game lists carry over.
fn cfg_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join("razerautopollingrate").join("cfg")
}

fn rate_code(rate: u32) -> Option<u8> {
    RATES.iter().find(|r| r.0 == rate).map(|r| r.1)
}

/// `<exe name> [rate]` per line; names may contain spaces, `#` starts a comment.
fn parse_games(text: &str) -> Vec<(String, u32)> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| match l.rsplit_once(char::is_whitespace) {
            Some((name, r)) if r.parse::<u32>().is_ok() => {
                let r = r.parse().unwrap();
                (name.trim().to_lowercase(), if rate_code(r).is_some() { r } else { DEFAULT_GAME_RATE })
            }
            _ => (l.to_lowercase(), DEFAULT_GAME_RATE),
        })
        .collect()
}

fn save_lower(rate: u32) {
    fs::write(cfg_dir().join("settings.cfg"), rate.to_string()).ok();
}

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

fn autostart_get() -> bool {
    unsafe {
        RegGetValueW(HKEY_CURRENT_USER, w(RUN_KEY).as_ptr(), w(APP).as_ptr(), RRF_RT_REG_SZ, null_mut(), null_mut(), null_mut()) == 0
    }
}

fn autostart_set(on: bool) {
    unsafe {
        if on {
            let exe = std::env::current_exe().unwrap_or_default();
            let v = w(&format!("\"{}\"", exe.display()));
            RegSetKeyValueW(HKEY_CURRENT_USER, w(RUN_KEY).as_ptr(), w(APP).as_ptr(), REG_SZ, v.as_ptr().cast(), (v.len() * 2) as u32);
        } else {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, w(RUN_KEY).as_ptr(), w(APP).as_ptr());
        }
    }
}

// ---------- processes ----------

/// The running listed game with the highest rate, if any.
fn running_game(games: &[(String, u32)]) -> Option<(String, u32)> {
    if games.is_empty() {
        return None;
    }
    let mut best: Option<(String, u32)> = None;
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut pe: PROCESSENTRY32W = zeroed();
        pe.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = Process32FirstW(snap, &mut pe);
        while ok != 0 {
            let len = pe.szExeFile.iter().position(|&c| c == 0).unwrap_or(pe.szExeFile.len());
            let name = String::from_utf16_lossy(&pe.szExeFile[..len]).to_lowercase();
            if let Some(g) = games.iter().find(|g| g.0 == name) {
                if best.as_ref().map_or(true, |b| g.1 > b.1) {
                    best = Some(g.clone());
                }
            }
            ok = Process32NextW(snap, &mut pe);
        }
        CloseHandle(snap);
    }
    best
}

// ---------- Razer HID protocol ----------

/// One Razer feature-report transaction. Buffer is report id 0 + the 90-byte Razer report:
/// [1]=status [2]=transaction id [6]=data size [7]=class [8]=command [9..]=args [89]=crc.
/// Returns the reply when the device reports success (status 0x02).
fn cmd(h: HANDLE, class: u8, id: u8, size: u8, a0: u8, a1: u8) -> Option<[u8; 91]> {
    let mut r = [0u8; 91];
    (r[2], r[6], r[7], r[8], r[9], r[10]) = (0x1F, size, class, id, a0, a1);
    r[89] = r[3..89].iter().fold(0, |c, b| c ^ b);
    unsafe {
        if HidD_SetFeature(h, r.as_ptr().cast(), 91) == 0 {
            return None;
        }
        for _ in 0..3 {
            thread::sleep(Duration::from_millis(100)); // the device needs time before the reply is ready
            r = [0; 91];
            if HidD_GetFeature(h, r.as_mut_ptr().cast(), 91) == 0 {
                return None;
            }
            if r[1] != 0x01 {
                break; // 0x01 = busy, ask again
            }
        }
    }
    (r[1] == 0x02).then_some(r)
}

fn get_rate(h: HANDLE) -> Option<u32> {
    let code = cmd(h, 0x00, 0xC0, 0x01, 0, 0)?[10];
    RATES.iter().find(|r| r.1 == code).map(|r| r.0)
}

/// Ensures the device runs at `target`; returns the rate it actually reports afterwards.
fn sync_rate(h: HANDLE, target: u32) -> Option<u32> {
    let cur = get_rate(h)?;
    if cur == target {
        return Some(cur);
    }
    let code = rate_code(target)?;
    cmd(h, 0x00, 0x40, 0x02, 0x00, code); // wired / dongle side
    cmd(h, 0x00, 0x40, 0x02, 0x01, code); // wireless mouse side
    get_rate(h)
}

/// (percent, charging); None on wired-only mice or while the mouse sleeps.
fn battery(h: HANDLE) -> Option<(u32, bool)> {
    let level = cmd(h, 0x07, 0x80, 0x02, 0, 0)?[10] as u32;
    let charging = cmd(h, 0x07, 0x84, 0x02, 0, 0).is_some_and(|r| r[10] == 1);
    Some(((level * 100 + 127) / 255, charging))
}

/// Opens the first supported Razer HID collection that answers a polling-rate query.
fn find_device() -> Option<HANDLE> {
    unsafe {
        let mut guid: GUID = zeroed();
        HidD_GetHidGuid(&mut guid);
        let set = SetupDiGetClassDevsW(&guid, null(), null_mut(), DIGCF_PRESENT | DIGCF_DEVICEINTERFACE);
        if set as isize == -1 {
            return None;
        }
        let mut found = None;
        let mut i = 0;
        let mut buf = [0u64; 256];
        while found.is_none() {
            let mut ifd: SP_DEVICE_INTERFACE_DATA = zeroed();
            ifd.cbSize = size_of::<SP_DEVICE_INTERFACE_DATA>() as u32;
            if SetupDiEnumDeviceInterfaces(set, null(), &guid, i, &mut ifd) == 0 {
                break;
            }
            i += 1;
            let det = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
            (*det).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
            if SetupDiGetDeviceInterfaceDetailW(set, &ifd, det, size_of_val(&buf) as u32, null_mut(), null_mut()) == 0 {
                continue;
            }
            // No read/write access: Windows holds mice exclusively, but feature reports still work.
            let h = CreateFileW((*det).DevicePath.as_ptr(), 0, FILE_SHARE_READ | FILE_SHARE_WRITE, null(), OPEN_EXISTING, 0, null_mut());
            if h == INVALID_HANDLE_VALUE {
                continue;
            }
            let mut a: HIDD_ATTRIBUTES = zeroed();
            a.Size = size_of::<HIDD_ATTRIBUTES>() as u32;
            let mut ok = HidD_GetAttributes(h, &mut a) != 0 && a.VendorID == RAZER_VID && PIDS.contains(&a.ProductID);
            if ok {
                let mut pp = zeroed();
                ok = HidD_GetPreparsedData(h, &mut pp) != 0;
                if ok {
                    let mut caps: HIDP_CAPS = zeroed();
                    HidP_GetCaps(pp, &mut caps);
                    HidD_FreePreparsedData(pp);
                    ok = caps.FeatureReportByteLength == 91 && get_rate(h).is_some();
                }
            }
            if ok {
                found = Some(h);
            } else {
                CloseHandle(h);
            }
        }
        SetupDiDestroyDeviceInfoList(set);
        found
    }
}

// ---------- tray icon ----------

/// Renders `text` in `rgb` above an optional battery bar into an s×s straight-alpha ARGB buffer (top-down).
fn render(text: &str, rgb: u32, level: Option<u32>, s: i32) -> Vec<u32> {
    let bar = if level.is_some() { (s / 8).max(2) } else { 0 };
    let gap = if bar > 0 { (s / 16).max(1) } else { 0 };
    let area = s - bar - gap;
    let (cw, ch) = (s * 5, s * 3);
    let mut out = vec![0u32; (s * s) as usize];
    unsafe {
        let dc = CreateCompatibleDC(null_mut());
        let mut bi: BITMAPINFO = zeroed();
        bi.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: cw,
            biHeight: -ch,
            biPlanes: 1,
            biBitCount: 32,
            ..zeroed()
        };
        let mut bits = null_mut();
        let bmp = CreateDIBSection(dc, &bi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        let old = SelectObject(dc, bmp);
        SetBkMode(dc, TRANSPARENT as _);
        SetTextColor(dc, 0xFFFFFF);
        let px = std::slice::from_raw_parts_mut(bits as *mut u32, (cw * ch) as usize);
        let tw: Vec<u16> = text.encode_utf16().collect();
        let face = w(FONT);
        // Draws white `tw` at font size `em`, returns the ink bounding box (x0, y0, x1, y1).
        let mut draw = |tw: &[u16], em: i32| {
            px.fill(0);
            let font = CreateFontW(-em, 0, 0, 0, 400, 0, 0, 0, DEFAULT_CHARSET as _, 0, 0, ANTIALIASED_QUALITY as _, 0, face.as_ptr());
            let of = SelectObject(dc, font);
            TextOutW(dc, s / 2, 0, tw.as_ptr(), tw.len() as i32);
            GdiFlush();
            SelectObject(dc, of);
            DeleteObject(font);
            let (mut x0, mut y0, mut x1, mut y1) = (cw, ch, 0, 0);
            for y in 0..ch {
                for x in 0..cw {
                    if px[(y * cw + x) as usize] & 0xFF > 24 {
                        (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1));
                    }
                }
            }
            (x0, y0, x1.max(x0), y1.max(y0))
        };
        // Size so a digit's ink fills the area above the bar, then shrink until the text fits.
        let mut em = area * 3 / 2;
        let d = draw(&[b'0' as u16], em);
        em = (em as f32 * area as f32 / (d.3 - d.1).max(1) as f32) as i32 + 1;
        let mut b = draw(&tw, em);
        while (b.2 - b.0 > s || b.3 - b.1 > area) && em > 4 {
            em -= 1;
            b = draw(&tw, em);
        }
        let (iw, ih) = (b.2 - b.0, b.3 - b.1);
        let (ox, oy) = ((s - iw) / 2, (area - ih) / 2);
        for y in 0..ih {
            for x in 0..iw {
                let a = px[((b.1 + y) * cw + b.0 + x) as usize] & 0xFF;
                out[((oy + y) * s + ox + x) as usize] = a << 24 | rgb;
            }
        }
        SelectObject(dc, old);
        DeleteObject(bmp);
        DeleteDC(dc);
    }
    if let Some(lvl) = level {
        let fill = if lvl == 0 { 0 } else { ((s * lvl as i32 + 50) / 100).max(1) };
        for y in s - bar..s {
            for x in 0..s {
                out[(y * s + x) as usize] = if x < fill { 0xFF00_0000 } else { 0x5000_0000 } | rgb;
            }
        }
    }
    out
}

fn make_icon(text: &str, rgb: u32, level: Option<u32>) -> HICON {
    unsafe {
        let s = GetSystemMetrics(SM_CXSMICON).max(16);
        let px = render(text, rgb, level, s);
        let mut bi: BITMAPINFO = zeroed();
        bi.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: s,
            biHeight: -s,
            biPlanes: 1,
            biBitCount: 32,
            ..zeroed()
        };
        let mut bits = null_mut();
        let color = CreateDIBSection(null_mut(), &bi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        std::ptr::copy_nonoverlapping(px.as_ptr(), bits as *mut u32, px.len());
        let mask = CreateBitmap(s, s, 1, 1, null());
        let ii = ICONINFO { fIcon: 1, xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
        let icon = CreateIconIndirect(&ii);
        DeleteObject(color);
        DeleteObject(mask);
        icon
    }
}

fn hwnd() -> HWND {
    HWND_.load(Relaxed)
}

fn tray(msg: NOTIFY_ICON_MESSAGE, icon: HICON, tip: &str) {
    unsafe {
        let mut nid: NOTIFYICONDATAW = zeroed();
        nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd();
        nid.uID = 1;
        nid.uFlags = NIF_ICON | NIF_TIP | NIF_MESSAGE;
        nid.uCallbackMessage = WM_TRAY;
        nid.hIcon = icon;
        for (d, c) in nid.szTip.iter_mut().zip(tip.encode_utf16().take(127)) {
            *d = c;
        }
        Shell_NotifyIconW(msg, &nid);
    }
}

fn short_rate(rate: u32) -> String {
    if rate >= 1000 { format!("{}K", rate / 1000) } else { rate.to_string() }
}

// ---------- worker ----------

fn worker() {
    let mut dev: Option<HANDLE> = None;
    let mut batt: Option<(u32, bool)> = None;
    let mut tick = 0u32;
    let mut shown = String::new();
    let mut icon: HICON = null_mut();
    loop {
        let games = parse_games(&fs::read_to_string(cfg_dir().join("processlist.cfg")).unwrap_or_default());
        let game = running_game(&games);
        let target = game.as_ref().map_or(LOWER.load(Relaxed), |g| g.1);
        if dev.is_none() {
            dev = find_device();
            tick = 0;
        }
        let (text, rgb, level, tip) = match dev.map(|h| (h, sync_rate(h, target))) {
            Some((h, Some(rate))) => {
                if tick % 20 == 0 {
                    batt = battery(h).or(batt); // keep the last reading while the mouse sleeps
                }
                let rgb = if game.is_some() && rate == target { GREEN } else { BLUE };
                let mut tip = format!("{rate} Hz");
                if let Some((p, c)) = batt {
                    tip += &format!(" · battery {p}%{}", if c { " (charging)" } else { "" });
                }
                if let Some(g) = &game {
                    tip += &format!("\n{}", g.0);
                }
                if rate != target {
                    tip = format!("Could not set {target} Hz\n{tip}");
                }
                match batt {
                    Some((p, _)) => (p.to_string(), rgb, Some(p), tip),
                    None => (short_rate(rate), rgb, None, tip),
                }
            }
            other => {
                if let Some((h, _)) = other {
                    unsafe { CloseHandle(h) };
                }
                (dev, batt) = (None, None);
                ("–".into(), GREY, Some(0), "Razer mouse not found\n(off, asleep or unplugged)".into())
            }
        };
        let key = format!("{text}{rgb}{level:?}{tip}");
        if key != shown || !ADDED.load(Relaxed) {
            let new = make_icon(&text, rgb, level);
            tray(if ADDED.swap(true, Relaxed) { NIM_MODIFY } else { NIM_ADD }, new, &tip);
            if !icon.is_null() {
                unsafe { DestroyIcon(icon) };
            }
            (icon, shown) = (new, key);
        }
        tick += 1;
        thread::park_timeout(Duration::from_secs(3));
    }
}

fn wake() {
    if let Some(t) = WORKER.get() {
        t.unpark();
    }
}

// ---------- window / menu ----------

unsafe fn menu(h: HWND) {
    let m = CreatePopupMenu();
    let sub = CreatePopupMenu();
    let lower = LOWER.load(Relaxed);
    for (i, r) in IDLE_RATES.iter().enumerate() {
        AppendMenuW(sub, MF_STRING | if *r == lower { MF_CHECKED } else { 0 }, i + 1, w(&format!("{r} Hz")).as_ptr());
    }
    AppendMenuW(m, MF_POPUP, sub as usize, w("Idle polling rate").as_ptr());
    AppendMenuW(m, MF_STRING, 10, w("Edit game list…").as_ptr());
    AppendMenuW(m, MF_STRING | if autostart_get() { MF_CHECKED } else { 0 }, 11, w("Start with Windows").as_ptr());
    AppendMenuW(m, MF_SEPARATOR, 0, null());
    AppendMenuW(m, MF_STRING, 12, w("Quit").as_ptr());
    let mut p: POINT = zeroed();
    GetCursorPos(&mut p);
    SetForegroundWindow(h);
    let id = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, p.x, p.y, 0, h, null());
    DestroyMenu(m);
    match id {
        1..=4 => {
            let r = IDLE_RATES[id as usize - 1];
            LOWER.store(r, Relaxed);
            save_lower(r);
            wake();
        }
        10 => {
            let path = w(&cfg_dir().join("processlist.cfg").display().to_string());
            ShellExecuteW(null_mut(), w("open").as_ptr(), w("notepad.exe").as_ptr(), path.as_ptr(), null(), SW_SHOWNORMAL);
        }
        11 => autostart_set(!autostart_get()),
        12 => {
            DestroyWindow(h);
        }
        _ => {}
    }
}

unsafe extern "system" fn wndproc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match m {
        WM_TRAY => {
            if matches!(lp as u32 & 0xFFFF, WM_LBUTTONUP | WM_RBUTTONUP) {
                menu(h);
            }
            0
        }
        WM_DESTROY => {
            tray(NIM_DELETE, null_mut(), "");
            PostQuitMessage(0);
            0
        }
        _ if m != 0 && m == TASKBAR_CREATED.load(Relaxed) => {
            ADDED.store(false, Relaxed); // Explorer restarted: the worker re-adds the icon
            wake();
            0
        }
        _ => DefWindowProcW(h, m, wp, lp),
    }
}

fn main() {
    unsafe {
        CreateMutexW(null(), 1, w(APP).as_ptr());
        if GetLastError() == ERROR_ALREADY_EXISTS {
            return;
        }
        SetProcessDPIAware();

        let dir = cfg_dir();
        fs::create_dir_all(&dir).ok();
        let list = dir.join("processlist.cfg");
        if !list.exists() {
            fs::write(&list, SEED).ok();
        }
        let settings = dir.join("settings.cfg");
        match fs::read_to_string(&settings).ok().and_then(|s| s.trim().parse().ok()) {
            Some(r) if IDLE_RATES.contains(&r) => LOWER.store(r, Relaxed),
            _ => {
                save_lower(500);
                autostart_set(true); // first run: start with Windows, like the original
            }
        }
        if autostart_get() {
            autostart_set(true); // keep the path current if the exe moved
        }

        let hinst = GetModuleHandleW(null());
        let cls = w(APP);
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: hinst, lpszClassName: cls.as_ptr(), ..zeroed() };
        RegisterClassW(&wc);
        let h = CreateWindowExW(0, cls.as_ptr(), cls.as_ptr(), 0, 0, 0, 0, 0, null_mut(), null_mut(), hinst, null());
        HWND_.store(h, Relaxed);
        TASKBAR_CREATED.store(RegisterWindowMessageW(w("TaskbarCreated").as_ptr()), Relaxed);

        WORKER.set(thread::spawn(worker).thread().clone()).ok();

        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_game_list() {
        let g = parse_games("# comment\r\nDoom.exe 8000\r\n\r\nMy Game.exe 2000\r\nbad.exe 3000\r\nplain.EXE\r\n");
        assert_eq!(
            g,
            vec![
                ("doom.exe".into(), 8000),
                ("my game.exe".into(), 2000),
                ("bad.exe".into(), DEFAULT_GAME_RATE),
                ("plain.exe".into(), DEFAULT_GAME_RATE),
            ]
        );
    }

    #[test]
    fn report_checksum() {
        // CRC is the XOR of report bytes 2..88 (buffer 3..89); a query carries only size/class/id.
        let mut r = [0u8; 91];
        (r[6], r[7], r[8]) = (0x01, 0x00, 0xC0);
        assert_eq!(r[3..89].iter().fold(0, |c, b| c ^ b), 0x01 ^ 0xC0);
    }

    /// Read-only check against a connected mouse: `cargo test --release -- --ignored --nocapture probe`
    #[test]
    #[ignore]
    fn probe() {
        let h = find_device().expect("no supported Razer device answered");
        println!("rate: {:?} Hz, battery: {:?}", get_rate(h), battery(h));
    }

    /// Sets 8000 Hz, reads it back, then restores the previous rate.
    #[test]
    #[ignore]
    fn probe_write() {
        let h = find_device().expect("no supported Razer device answered");
        let before = get_rate(h).unwrap();
        let after = sync_rate(h, 8000);
        let restored = sync_rate(h, before);
        println!("before {before}, set 8000 -> {after:?}, restored -> {restored:?}");
        assert_eq!((after, restored), (Some(8000), Some(before)));
    }

    /// Writes rendered icons as BMPs (on dark and light backgrounds, 8× zoom) for eyeballing.
    #[test]
    fn render_icons() {
        let dir = std::env::temp_dir().join("rapr_icons");
        fs::create_dir_all(&dir).unwrap();
        for s in [16, 20, 24, 32] {
            let cases = [("87", BLUE, Some(87)), ("100", GREEN, Some(100)), ("8", GREEN, Some(8)), ("8K", GREEN, None), ("500", BLUE, None), ("–", GREY, Some(0))];
            for (i, (t, c, l)) in cases.iter().enumerate() {
                let px = render(t, *c, *l, s);
                assert!(px.iter().any(|p| p >> 24 > 128), "nothing drawn for {t}");
                for (bg, name) in [(0x202020u32, "dark"), (0xF3F3F3, "light")] {
                    let z = 8;
                    let n = (s * z) as usize;
                    let mut data = Vec::with_capacity(n * n * 3);
                    for y in (0..n).rev() {
                        for x in 0..n {
                            let p = px[(y / z as usize) * s as usize + x / z as usize];
                            let a = p >> 24;
                            for sh in [0, 8, 16] {
                                let (f, b) = ((p >> sh) & 0xFF, (bg >> sh) & 0xFF);
                                data.push(((f * a + b * (255 - a)) / 255) as u8);
                            }
                        }
                    }
                    let mut f = b"BM".to_vec();
                    for v in [54 + data.len() as u32, 0, 54, 40, n as u32, n as u32] {
                        f.extend(v.to_le_bytes());
                    }
                    f.extend(1u16.to_le_bytes());
                    f.extend(24u16.to_le_bytes());
                    f.extend([0u8; 24]);
                    f.extend(data);
                    fs::write(dir.join(format!("{s}_{i}_{name}.bmp")), f).unwrap();
                }
            }
        }
    }
}
