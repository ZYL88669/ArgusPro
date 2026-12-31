//! Only one-window, same-user desktop apps are actionable. A failed query is a veto.
use super::{Entry, Kind, Scan, Target, disk};
use argus_core::{NtBirthTicks, ProcessBirthMs, ProcessRow};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    time::Duration,
};
use windows::{
    Win32::{
        Foundation::*,
        Security::*,
        System::{SystemInformation::*, Threading::*},
        UI::{Input::KeyboardAndMouse::IsWindowEnabled, WindowsAndMessaging::*},
    },
    core::{BOOL, PWSTR},
};

#[derive(Clone)]
pub(super) struct App {
    pub pid: u32,
    pub born: ProcessBirthMs,
    pub key: String,
    pub path: String,
    window: usize,
}
pub(super) fn space() -> (u64, u64) {
    let mut s = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as _,
        ..Default::default()
    };
    if unsafe { GlobalMemoryStatusEx(&mut s) }.is_ok() {
        (s.ullTotalPhys, s.ullAvailPhys)
    } else {
        (0, 0)
    }
}
struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}
fn token(h: HANDLE) -> Option<Box<[usize; 64]>> {
    let mut t = HANDLE::default();
    unsafe { OpenProcessToken(h, TOKEN_QUERY, &mut t) }.ok()?;
    let t = Handle(t);
    let mut buf = Box::new([0usize; 64]);
    let mut size = 0;
    unsafe {
        GetTokenInformation(
            t.0,
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            std::mem::size_of_val(&*buf) as _,
            &mut size,
        )
    }
    .ok()?;
    // TOKEN_USER points into its own allocation. Keep it in place until EqualSid returns.
    Some(buf)
}
pub(super) fn current_sid() -> Option<String> {
    use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
    let me = token(unsafe { GetCurrentProcess() })?;
    let sid = unsafe { (*me.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    let mut value = PWSTR::null();
    unsafe { ConvertSidToStringSidW(sid, &mut value) }.ok()?;
    let text = unsafe { value.to_string() }.ok();
    unsafe {
        let _ = LocalFree(Some(HLOCAL(value.0.cast())));
    }
    text
}
fn same_user(h: HANDLE) -> Option<()> {
    let sid = |b: &[usize; 64]| unsafe { (*b.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    let me = token(unsafe { GetCurrentProcess() })?;
    let other = token(h)?;
    unsafe { EqualSid(sid(&me), sid(&other)) }.ok()
}
type Windows = HashMap<u32, Vec<usize>>;
unsafe extern "system" fn collect(h: HWND, p: LPARAM) -> BOOL {
    unsafe {
        if IsWindowVisible(h).as_bool() && GetWindow(h, GW_OWNER).is_err() {
            let mut id = 0;
            GetWindowThreadProcessId(h, Some(&mut id));
            if id != 0 {
                (&mut *(p.0 as *mut Windows))
                    .entry(id)
                    .or_default()
                    .push(h.0 as usize)
            }
        }
    }
    true.into()
}
fn windows() -> Windows {
    let mut v = Windows::new();
    if unsafe { EnumWindows(Some(collect), LPARAM((&mut v as *mut Windows) as isize)) }.is_err() {
        v.clear()
    }
    v
}
fn blocked(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    [
        "argus",
        "securityhealth",
        "msmpeng",
        "nissrv",
        "smartscreen",
        "shellexperiencehost",
        "startmenuexperiencehost",
        "searchhost",
        "textinputhost",
        "runtimebroker",
        "applicationframehost",
        "dwm.",
        "explorer.",
        "csrss.",
        "lsass.",
        "winlogon.",
        "wininit.",
        "svchost.",
        "services.",
        "taskmgr.",
        "sihost.",
        "ctfmon.",
        "conhost.",
        "sgrmbroker.",
        "fontdrvhost.",
        "audiodg.",
        "systemsettings.",
        "taskhostw.",
        "sense.",
        "safedog",
        "avp.",
        "ekrn.",
        "mbam",
        "defender",
        "360safe",
        "avast",
        "avgui",
        "mcafee",
        "kaspersky",
        "eset",
        "crowdstrike",
        "sentinel",
    ]
    .iter()
    .any(|s| n.starts_with(s))
}
fn ticks(t: FILETIME) -> u64 {
    (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)
}
fn times(h: HANDLE) -> Option<(ProcessBirthMs, u64, u64)> {
    let (mut c, mut e, mut k, mut u, mut io) = Default::default();
    unsafe { GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u) }.ok()?;
    unsafe { GetProcessIoCounters(h, &mut io) }.ok()?;
    Some((
        NtBirthTicks(ticks(c) as i64).to_birth_ms(),
        ticks(k) + ticks(u),
        io.ReadTransferCount.wrapping_add(io.WriteTransferCount),
    ))
}

impl App {
    pub(super) fn example(title: &str) -> Self {
        let name = title.split(" ·").next().unwrap_or_default();
        Self {
            pid: 0,
            born: ProcessBirthMs(0),
            key: title.into(),
            path: format!(r"C:\Demo\{name}"),
            window: 0,
        }
    }
    fn verify(&self, quick: bool) -> Option<Handle> {
        if self.pid <= 4 || self.pid == std::process::id() || self.born.raw() <= 0 {
            return None;
        }
        let w = HWND(self.window as *mut _);
        let mut pid = 0;
        unsafe {
            GetWindowThreadProcessId(w, Some(&mut pid));
            if pid != self.pid
                || !IsWindowVisible(w).as_bool()
                || !IsWindowEnabled(w).as_bool()
                || GetForegroundWindow() == w
                || quick && !IsIconic(w).as_bool()
            {
                return None;
            }
            let h = Handle(
                OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                    false,
                    pid,
                )
                .ok()?,
            );
            let mut critical = BOOL::default();
            IsProcessCritical(h.0, &mut critical).ok()?;
            if critical.as_bool() || times(h.0)?.0 != self.born {
                return None;
            }
            same_user(h.0)?;
            let mut buf = [0u16; 2048];
            let mut len = buf.len() as u32;
            QueryFullProcessImageNameW(h.0, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len)
                .ok()?;
            let path = String::from_utf16(&buf[..len as usize]).ok()?;
            if !path.eq_ignore_ascii_case(&self.path)
                || disk::file_id(Path::new(&path))? != self.key
            {
                return None;
            }
            Some(h)
        }
    }
}
fn classify(p: &ProcessRow, windows: &Windows, allowed: &HashSet<String>) -> Option<(Kind, App)> {
    if !p.app_window
        || p.session_id == 0
        || p.stale
        || p.counters_pending
        || p.suspended
        || p.frozen
        || p.windows_process
        || blocked(&p.name)
    {
        return None;
    }
    let [window] = windows.get(&p.pid)?.as_slice() else {
        return None;
    };
    let path = p.path.as_deref()?;
    let low = path.to_ascii_lowercase();
    if !path.is_ascii() && path.contains('\u{fffd}') {
        return None;
    }
    if path.as_bytes().get(1) != Some(&b':')
        || !low.ends_with(".exe")
        || [
            r"\windows\",
            r"\windows defender",
            r"\windows security",
            r"\argus privileged\",
            r"\antivirus\",
            r"\securityhealth\",
            r"\microsoft defender",
        ]
        .iter()
        .any(|s| low.contains(s))
    {
        return None;
    }
    let key = disk::file_id(Path::new(path))?;
    let app = App {
        pid: p.pid,
        born: p.create_time,
        path: path.into(),
        key,
        window: *window,
    };
    let quick = allowed.contains(&app.key)
        && p.cpu == 0.
        && p.io_read == 0
        && p.io_write == 0
        && p.net_sent == 0
        && p.net_received == 0
        && p.gpu == 0.
        && !p.sample_reused;
    app.verify(false)?;
    let ready = quick && unsafe { IsIconic(HWND(*window as *mut _)).as_bool() };
    Some((if ready { Kind::Allowed } else { Kind::App }, app))
}
pub(super) fn scan(data: &[ProcessRow], allowed: &HashSet<String>) -> Scan {
    let w = windows();
    let mut s = Scan {
        space: space(),
        ..Default::default()
    };
    for p in data {
        if p.pid == 0 || p.private_ws == 0 {
            continue;
        }
        let (kind, target) = match classify(p, &w, allowed) {
            Some((kind, app)) => (kind, Target::Process(app)),
            None => (Kind::Protected, Target::Locked),
        };
        s.rows.push(Entry {
            kind,
            title: format!("{}  ·  PID {}", p.name, p.pid),
            target,
            size: p.private_ws,
        });
    }
    s.rows.sort_by_key(|r| std::cmp::Reverse(r.size));
    s
}
pub(super) fn execute(
    items: &[Entry],
    quick: bool,
    force: bool,
    allowed: &HashSet<String>,
) -> Vec<usize> {
    if force && (quick || items.len() != 1) {
        return Vec::new();
    }
    let pending = items
        .iter()
        .enumerate()
        .filter_map(|(i, r)| {
            let Target::Process(a) = &r.target else {
                return None;
            };
            if quick && (r.kind != Kind::Allowed || !allowed.contains(&a.key))
                || !quick && r.kind != Kind::App
            {
                return None;
            }
            let h = a.verify(quick)?;
            Some((i, a, times(h.0)?, h))
        })
        .collect::<Vec<_>>();
    if quick && !pending.is_empty() {
        std::thread::sleep(Duration::from_secs(2))
    }
    let w = windows();
    let mut sent = Vec::new();
    for (i, a, before, h) in pending {
        if w.get(&a.pid).map(Vec::as_slice) != Some(&[a.window][..]) || a.verify(quick).is_none() {
            continue;
        }
        if quick && times(h.0) != Some(before) {
            continue;
        }
        let ok = if force {
            argus_core::actions::terminate(a.pid, a.born, false).is_ok()
        } else {
            unsafe {
                PostMessageW(
                    Some(HWND(a.window as *mut _)),
                    WM_CLOSE,
                    WPARAM(0),
                    LPARAM(0),
                )
            }
            .is_ok()
        };
        if ok {
            sent.push((i, h))
        }
    }
    if !sent.is_empty() {
        std::thread::sleep(Duration::from_millis(1200))
    }
    sent.into_iter()
        .filter_map(|(i, h)| (unsafe { WaitForSingleObject(h.0, 0) } == WAIT_OBJECT_0).then_some(i))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cleanup_rejects_critical_apps_unverified_processes_and_self() {
        for n in [
            "ArgusPro.exe",
            "Explorer.EXE",
            "MsMpEng.exe",
            "svchost.exe",
            "lsass.exe",
            "taskmgr.exe",
        ] {
            assert!(blocked(n))
        }
        assert!(!blocked("ordinary-editor.exe"));
        assert!(same_user(unsafe { GetCurrentProcess() }).is_some());
        let app = App {
            pid: std::process::id(),
            born: times(unsafe { GetCurrentProcess() }).unwrap().0,
            key: "test".into(),
            path: "test".into(),
            window: 0,
        };
        assert!(app.verify(false).is_none());
        let entry = Entry {
            kind: Kind::Allowed,
            target: Target::Process(app),
            title: "test".into(),
            size: 0,
        };
        assert!(execute(&[entry], true, false, &HashSet::new()).is_empty());
    }
}
