//! One snapshot per visit or explicit refresh. Never changes power or paging settings.
use super::{bytes, disk, tr};
use std::{
    collections::BTreeMap,
    ffi::c_void,
    mem::size_of,
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
};
use windows::{
    Win32::{
        Foundation::{HANDLE, HLOCAL, LocalFree},
        Storage::FileSystem::IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS,
        System::{
            IO::DeviceIoControl,
            Ioctl::*,
            Power::*,
            ProcessStatus::*,
            Registry::*,
            SystemServices::{GUID_BATTERY_DISCHARGE_ACTION_0, GUID_BATTERY_SUBGROUP},
        },
    },
    core::{BOOL, PCWSTR, w},
};

#[derive(Default)]
pub(super) struct Info {
    pub space: (u64, u64),
    pub rows: Vec<(String, String, String)>,
    pub comparison: Vec<String>,
    pub pending: bool,
}
#[derive(Default, Clone, Copy)]
struct Paging {
    allocated: u64,
    used: u64,
    peak: u64,
}
#[derive(Default)]
struct Pages {
    by_drive: BTreeMap<char, Paging>,
    incomplete: bool,
}
fn drive(s: &str) -> Option<char> {
    let s = s
        .strip_prefix(r"\??\")
        .or_else(|| s.strip_prefix(r"\\?\"))
        .unwrap_or(s);
    let d = s.chars().next()?;
    (d.is_ascii_alphabetic() && s.get(1..3) == Some(":\\")).then_some(d.to_ascii_uppercase())
}
unsafe extern "system" fn page(
    ctx: *mut c_void,
    p: *mut ENUM_PAGE_FILE_INFORMATION,
    name: PCWSTR,
) -> BOOL {
    // SAFETY: EnumPageFilesW calls synchronously with our live Pages and OS-owned values.
    let out = unsafe { &mut *ctx.cast::<Pages>() };
    if let Some(d) = unsafe { name.to_string() }.ok().as_deref().and_then(drive) {
        let v = out.by_drive.entry(d).or_default();
        let info = unsafe { &*p };
        v.allocated += info.TotalSize as u64;
        v.used += info.TotalInUse as u64;
        v.peak += info.PeakUsage as u64;
    } else {
        out.incomplete = true
    }
    true.into()
}
fn number(path: PCWSTR, name: PCWSTR) -> Option<u32> {
    let mut n = 0u32;
    let mut len = 4;
    unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            path,
            name,
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut n).cast()),
            Some(&mut len),
        )
    }
    .ok()
    .ok()?;
    Some(n)
}
#[derive(Debug, PartialEq, Eq)]
enum Config {
    Auto,
    Fixed(u64),
    Range(u64, u64),
}
fn parse(s: &str) -> Option<(char, Config)> {
    let mut parts = s.split_whitespace().rev();
    let hi = parts.next()?.parse::<u64>().ok()?.checked_mul(1 << 20)?;
    let lo = parts.next()?.parse::<u64>().ok()?.checked_mul(1 << 20)?;
    let name = parts.collect::<Vec<_>>();
    if name.len() != 1 || !name[0].to_ascii_lowercase().ends_with("\\pagefile.sys") || lo > hi {
        return None;
    }
    Some((
        drive(name[0])?,
        match (lo, hi) {
            (0, 0) => Config::Auto,
            (x, y) if x == y => Config::Fixed(x),
            _ => Config::Range(lo, hi),
        },
    ))
}
fn saved() -> Option<BTreeMap<char, Config>> {
    let mut buf = vec![0u16; 32768];
    let mut len = (buf.len() * 2) as u32;
    unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!(r"SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management"),
            w!("PagingFiles"),
            RRF_RT_REG_MULTI_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut len),
        )
    }
    .ok()
    .ok()?;
    let mut result = BTreeMap::new();
    for line in buf[..len as usize / 2]
        .split(|v| *v == 0)
        .filter(|s| !s.is_empty())
    {
        let (d, c) = parse(&String::from_utf16(line).ok()?)?;
        if result.insert(d, c).is_some() {
            return None;
        }
    }
    Some(result)
}
fn physical(d: char) -> Option<u32> {
    let f = std::fs::OpenOptions::new()
        .access_mode(0)
        .share_mode(7)
        .open(format!(r"\\.\{d}:"))
        .ok()?;
    let mut ext = VOLUME_DISK_EXTENTS::default();
    let mut got = 0;
    unsafe {
        DeviceIoControl(
            HANDLE(f.as_raw_handle()),
            IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS,
            None,
            0,
            Some((&raw mut ext).cast()),
            size_of::<VOLUME_DISK_EXTENTS>() as u32,
            Some(&mut got),
            None,
        )
    }
    .ok()?;
    (got as usize >= size_of::<VOLUME_DISK_EXTENTS>() && ext.NumberOfDiskExtents == 1)
        .then_some(ext.Extents[0].DiskNumber)
}
fn critical() -> Option<u32> {
    let mut scheme = std::ptr::null_mut();
    unsafe { PowerGetActiveScheme(None, &mut scheme) }
        .ok()
        .ok()?;
    if scheme.is_null() {
        return None;
    }
    let mut action = 0;
    let err = unsafe {
        PowerReadDCValueIndex(
            None,
            Some(scheme),
            Some(&GUID_BATTERY_SUBGROUP),
            Some(&GUID_BATTERY_DISCHARGE_ACTION_0),
            &mut action,
        )
    };
    unsafe {
        let _ = LocalFree(Some(HLOCAL(scheme.cast())));
    }
    (err == 0).then_some(action)
}
fn show(val: Option<u64>) -> String {
    val.map(bytes).unwrap_or_else(|| "—".into())
}
fn flag(v: bool) -> &'static str {
    if v { "✓" } else { "×" }
}
impl Info {
    fn row(&mut self, key: &str, sub: String, value: String) {
        self.rows.push((tr(key), sub, value))
    }
    fn volume(
        &mut self,
        d: char,
        physical: Option<u32>,
        free: Option<u64>,
        live: Option<Paging>,
        config: Option<&BTreeMap<char, Config>>,
    ) {
        let cur = live.map(|v| v.allocated);
        let want = config.and_then(|c| c.get(&d));
        let desired = match want {
            Some(Config::Fixed(x)) => bytes(*x),
            Some(Config::Range(a, b)) => format!("{} – {}", bytes(*a), bytes(*b)),
            Some(Config::Auto) => tr("autoSize"),
            None if config.is_some() => bytes(0),
            None => "—".into(),
        };
        let mut diff = String::new();
        if let (Some(now), Some(_)) = (cur, config) {
            let fixed = match want {
                Some(Config::Fixed(n)) => Some(*n),
                None => Some(0),
                _ => None,
            };
            if let Some(n) = fixed.filter(|n| *n != now) {
                diff = format!(
                    "   ·   {} {}{}",
                    tr("estimate"),
                    if now > n { "+" } else { "−" },
                    bytes(now.abs_diff(n))
                );
                self.pending = true;
            } else if want.is_some() && now == 0 {
                self.pending = true
            }
        }
        let disk = physical
            .map(|i| format!("{} {i}   ·   ", tr("diskNo")))
            .unwrap_or_default();
        let desc = format!(
            "{disk}{} {}   ·   {} {desired}",
            tr("available"),
            show(free),
            tr("saved")
        );
        self.comparison.push(format!(
            "{d}:   {} {}   ·   {} {desired}{diff}",
            tr("allocated"),
            show(cur),
            tr("saved")
        ));
        self.rows
            .push((format!("{d}:   {}", tr("paging")), desc, show(cur)));
        if let Some(v) = live.filter(|v| v.allocated > 0) {
            self.row(
                "pageUse",
                format!("{d}:   {} {}", tr("peak"), bytes(v.peak)),
                bytes(v.used),
            )
        }
    }
}
pub(super) fn scan(stop: &std::sync::atomic::AtomicBool) -> Info {
    let mut out = Info::default();
    let mut perf = PERFORMANCE_INFORMATION {
        cb: size_of::<PERFORMANCE_INFORMATION>() as u32,
        ..Default::default()
    };
    let ok = unsafe { GetPerformanceInfo(&mut perf, perf.cb) }.is_ok() && perf.PageSize != 0;
    let unit = perf.PageSize as u64;
    if ok {
        out.space = (
            perf.PhysicalTotal as u64 * unit,
            perf.PhysicalAvailable as u64 * unit,
        );
        out.row(
            "commit",
            format!(
                "{} {}  ·  {} {}",
                tr("peak"),
                bytes(perf.CommitPeak as u64 * unit),
                tr("limit"),
                bytes(perf.CommitLimit as u64 * unit)
            ),
            bytes(perf.CommitTotal as u64 * unit),
        )
    }
    let mut pages = Pages::default();
    let live = ok
        && unsafe { EnumPageFilesW(Some(page), (&raw mut pages).cast()) }.is_ok()
        && !pages.incomplete;
    let config = saved();
    for d in disk::drives() {
        if stop.load(std::sync::atomic::Ordering::Relaxed) {
            return out;
        }
        let (total, free) = disk::space(d);
        let p = pages.by_drive.get(&d).copied().unwrap_or_default();
        out.volume(
            d,
            physical(d),
            (total > 0).then_some(free),
            live.then_some(Paging {
                allocated: p.allocated * unit,
                used: p.used * unit,
                peak: p.peak * unit,
            }),
            config.as_ref(),
        );
    }
    let cap = &mut SYSTEM_POWER_CAPABILITIES::default();
    if unsafe { GetPwrCapabilities(cap) } != 0 {
        let fast = number(
            w!(r"SYSTEM\CurrentControlSet\Control\Session Manager\Power"),
            w!("HiberbootEnabled"),
        )
        .map(|n| flag(n == 1 && cap.Hiberboot != 0 && cap.HiberFilePresent != 0))
        .unwrap_or("—");
        let size = if cap.HiberFilePresent == 0 {
            Some(0)
        } else {
            std::fs::symlink_metadata(format!(r"{}:\hiberfil.sys", disk::system()))
                .ok()
                .map(|m| m.len())
        };
        out.row(
            "hibernate",
            format!(
                "S0 {}   S3 {}   S4 {}   ·   {} {fast}",
                flag(cap.AoAc != 0),
                flag(cap.SystemS3 != 0),
                flag(cap.SystemS4 != 0),
                tr("fastBoot")
            ),
            show(size),
        );
        if cap.SystemBatteriesPresent != 0 {
            out.row(
                "battery",
                tr("powerHint"),
                match critical() {
                    Some(0) => tr("noAction"),
                    Some(1) => tr("sleep"),
                    Some(2) => tr("hibernate"),
                    Some(3) => tr("shutdown"),
                    _ => "—".into(),
                },
            );
        }
    }
    let typ = number(
        w!(r"SYSTEM\CurrentControlSet\Control\CrashControl"),
        w!("CrashDumpEnabled"),
    );
    out.row(
        "dumps",
        tr("dumpHint"),
        match typ {
            Some(0) => tr("off"),
            Some(1) => tr("fullDump"),
            Some(2) => tr("kernelDump"),
            Some(3) => tr("smallDump"),
            Some(7) => tr("autoSize"),
            _ => "—".into(),
        },
    );
    out
}
pub(super) fn example() -> Info {
    let mut out = Info {
        space: (32 << 30, 8 << 30),
        ..Default::default()
    };
    let cfg = BTreeMap::from([('C', Config::Fixed(1 << 30)), ('D', Config::Auto)]);
    out.row(
        "commit",
        format!("{} 34.90 GiB  ·  {} 54.63 GiB", tr("peak"), tr("limit")),
        "28.64 GiB".into(),
    );
    out.volume(
        'C',
        Some(0),
        Some(27638 << 20),
        Some(Paging {
            allocated: 23173 << 20,
            used: 128 << 20,
            peak: 190 << 20,
        }),
        Some(&cfg),
    );
    out.volume(
        'D',
        Some(0),
        Some(428 << 30),
        Some(Paging::default()),
        Some(&cfg),
    );
    out.row(
        "hibernate",
        format!("S0 ✓   S3 ×   ·   {} ✓", tr("fastBoot")),
        bytes(8 << 30),
    );
    out.row("dumps", tr("dumpHint"), tr("smallDump"));
    out
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_snapshot_is_read_only_and_handles_cancel() {
        let cancelled = std::sync::atomic::AtomicBool::new(true);
        assert!(scan(&cancelled).comparison.is_empty());
        let info = scan(&std::sync::atomic::AtomicBool::new(false));
        assert!(info.space.0 > 0 && info.space.1 <= info.space.0);
        assert!(!info.comparison.is_empty());
        assert!(!info.rows.is_empty());
    }
    #[test]
    fn paging_config_does_not_assume_managed_capacity() {
        assert_eq!(
            parse(r"c:\pagefile.sys 1024 1024"),
            Some(('C', Config::Fixed(1 << 30)))
        );
        assert_eq!(parse(r"d:\pagefile.sys 0 0"), Some(('D', Config::Auto)));
        assert!(parse(r"?:\pagefile.sys 0 0").is_none());
        assert!(parse(r"c:\pagefile.sys 3 1").is_none());
        assert_eq!(drive(r"\??\D:\pagefile.sys"), Some('D'));
        assert!(example().pending);
        let mut x = Info::default();
        x.volume('C', None, None, None, Some(&BTreeMap::new()));
        assert!(!x.pending);
    }
}
