//! Read-only discovery and separately validated cleanup. Never traverse links.
use super::{Entry, Kind, Scan, Target};
#[path = "cleanup_rules.rs"]
mod rules;
pub(super) use rules::CopyCheck;
use std::{
    fs::{self, File, OpenOptions},
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, SystemTime},
};
use windows::{
    Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::*,
        System::{Com::*, SystemInformation::GetWindowsDirectoryW},
        UI::Shell::*,
    },
    core::PCWSTR,
};

fn wide(p: &Path) -> Vec<u16> {
    p.as_os_str().encode_wide().chain([0]).collect()
}
fn win_dir() -> PathBuf {
    let mut b = [0; 512];
    let n = unsafe { GetWindowsDirectoryW(Some(&mut b)) } as usize;
    if n == 0 || n >= b.len() {
        return PathBuf::new();
    }
    String::from_utf16_lossy(&b[..n]).into()
}
pub(super) fn system() -> char {
    win_dir()
        .to_str()
        .and_then(|s| s.chars().next())
        .filter(char::is_ascii_alphabetic)
        .unwrap_or('C')
        .to_ascii_uppercase()
}
fn root(d: char) -> PathBuf {
    PathBuf::from(format!("{d}:\\"))
}
pub(super) fn drives() -> Vec<char> {
    let bits = unsafe { GetLogicalDrives() };
    ('A'..='Z')
        .filter(|d| {
            bits & (1 << (*d as u8 - b'A')) != 0
                && unsafe { GetDriveTypeW(PCWSTR(wide(&root(*d)).as_ptr())) } == 3
        })
        .collect()
}
pub(super) fn space(d: char) -> (u64, u64) {
    let (mut total, mut free) = (0, 0);
    let _ = unsafe {
        GetDiskFreeSpaceExW(
            PCWSTR(wide(&root(d)).as_ptr()),
            None,
            Some(&mut total),
            Some(&mut free),
        )
    };
    (total, free)
}
fn known(id: &windows::core::GUID) -> Option<PathBuf> {
    let p = unsafe { SHGetKnownFolderPath(id, KF_FLAG_DONT_VERIFY, None) }.ok()?;
    let path = unsafe { p.to_string() }.ok().map(PathBuf::from);
    unsafe { CoTaskMemFree(Some(p.0.cast())) };
    path
}
const UNSAFE: u32 = 0x400 | 0x1000 | 0x4000 | 0x4 | 0x40000 | 0x400000;
fn directory(path: &Path) -> bool {
    path.is_absolute()
        && path.ancestors().all(|p| {
            fs::symlink_metadata(p)
                .is_ok_and(|m| m.is_dir() && m.file_attributes() & (UNSAFE & !4) == 0)
        })
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Stamp {
    volume: u32,
    index: u64,
    pub(super) bytes: u64,
    allocated: u64,
    written: u64,
}
fn handle(f: &File) -> HANDLE {
    HANDLE(f.as_raw_handle())
}
fn stamp(f: &File) -> Option<Stamp> {
    let mut i = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(handle(f), &mut i) }.ok()?;
    if i.nNumberOfLinks != 1 || i.dwFileAttributes & (UNSAFE | 0x10) != 0 {
        return None;
    }
    let m = f.metadata().ok()?;
    let mut info = FILE_STANDARD_INFO::default();
    unsafe {
        GetFileInformationByHandleEx(
            handle(f),
            FileStandardInfo,
            (&raw mut info).cast(),
            std::mem::size_of::<FILE_STANDARD_INFO>() as u32,
        )
    }
    .ok()?;
    if info.DeletePending != 0 || info.NumberOfLinks != 1 {
        return None;
    }
    Some(Stamp {
        volume: i.dwVolumeSerialNumber,
        index: (i.nFileIndexHigh as u64) << 32 | i.nFileIndexLow as u64,
        bytes: m.len(),
        allocated: if i.dwFileAttributes
            & (FILE_ATTRIBUTE_SPARSE_FILE.0 | FILE_ATTRIBUTE_COMPRESSED.0)
            != 0
        {
            let mut compressed = FILE_COMPRESSION_INFO::default();
            unsafe {
                GetFileInformationByHandleEx(
                    handle(f),
                    FileCompressionInfo,
                    (&raw mut compressed).cast(),
                    std::mem::size_of::<FILE_COMPRESSION_INFO>() as u32,
                )
            }
            .ok()?;
            compressed.CompressedFileSize.try_into().ok()?
        } else {
            info.AllocationSize.try_into().ok()?
        },
        written: m.last_write_time(),
    })
}
fn open(path: &Path, erase: bool) -> Option<File> {
    let mut opt = OpenOptions::new();
    opt.access_mode(if erase { 0x10080 } else { 0x80 })
        .share_mode(if erase { 0 } else { 7 })
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0);
    opt.open(path).ok()
}
pub(super) fn file_id(p: &Path) -> Option<String> {
    let s = stamp(&open(p, false)?)?;
    Some(format!(
        "{}|{}|{}|{}|{}",
        p.to_string_lossy(),
        s.volume,
        s.index,
        s.written,
        s.bytes
    ))
}
fn cache(path: &Path, base: &Path, m: &fs::Metadata, now: SystemTime) -> bool {
    path.parent() == Some(base)
        && path
            .extension()
            .and_then(|x| x.to_str())
            .is_some_and(|x| matches!(x.to_ascii_lowercase().as_str(), "bin" | "toc" | "cache"))
        && m.modified()
            .ok()
            .and_then(|t| now.duration_since(t).ok())
            .is_some_and(|age| age >= Duration::from_secs(7 * 86400))
}
fn candidate(path: &Path, kind: Kind, m: &fs::Metadata) -> Option<Entry> {
    if m.len() == 0 || m.file_attributes() & (UNSAFE | 1 | 2 | 0x10) != 0 || !m.is_file() {
        return None;
    }
    let file = open(path, false)?;
    let id = stamp(&file)?;
    if id.bytes != m.len() || id.written != m.last_write_time() {
        return None;
    }
    Some(Entry {
        kind,
        title: path.to_str()?.into(),
        size: id.allocated,
        target: Target::File(path.to_owned(), id),
    })
}
pub(super) const LIMIT: usize = 20000;
const VISIT_LIMIT: usize = 250_000;
fn walk(scan: &mut Scan, base: &Path, kind: Kind, stop: &AtomicBool, excluded: &[PathBuf]) {
    if !directory(base) {
        if !matches!(fs::symlink_metadata(base),Err(ref e) if e.kind()==std::io::ErrorKind::NotFound)
        {
            scan.skipped += 1
        }
        return;
    }
    let now = SystemTime::now();
    let mut stack = vec![base.to_owned()];
    while let Some(dir) = stack.pop() {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        if !directory(&dir) {
            scan.skipped += 1;
            continue;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            scan.skipped += 1;
            continue;
        };
        for item in entries {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            if scan.visited >= VISIT_LIMIT || scan.rows.len() >= LIMIT {
                scan.skipped += 1;
                return;
            }
            scan.visited += 1;
            let Ok(item) = item else {
                scan.skipped += 1;
                continue;
            };
            let Ok(m) = item.metadata() else {
                scan.skipped += 1;
                continue;
            };
            if m.file_attributes() & UNSAFE != 0 {
                scan.skipped += 1;
                if m.file_attributes() & (0x1000 | 0x40000 | 0x400000) != 0 {
                    scan.offline += 1
                }
                continue;
            }
            let path = item.path();
            if m.is_dir() {
                if matches!(kind, Kind::Cache | Kind::Browser | Kind::Thumb) {
                    continue;
                }
                if excluded.contains(&path)
                    || m.file_attributes() & 2 != 0
                    || path.components().count() > 64
                {
                    if !excluded.contains(&path) {
                        scan.skipped += 1
                    }
                    continue;
                }
                let name = item.file_name().to_string_lossy().to_lowercase();
                if name.starts_with('$')
                    || matches!(
                        name.as_str(),
                        "windows"
                            | "program files"
                            | "program files (x86)"
                            | "programdata"
                            | "appdata"
                            | "system volume information"
                            | "windowsapps"
                            | "recovery"
                            | "msocache"
                            | "boot"
                            | "users"
                            | ".git"
                            | ".svn"
                            | "node_modules"
                            | ".cargo"
                            | "target"
                            | ".codex"
                            | ".orca"
                            | "wechat files"
                            | "xwechat_files"
                            | "tencent files"
                    )
                {
                    continue;
                }
                if stack.len() < LIMIT {
                    stack.push(path)
                } else {
                    scan.skipped += 1
                }
                continue;
            }
            let build_artifact = kind == Kind::Large
                && path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("obj") || e.eq_ignore_ascii_case("a"));
            if kind == Kind::Large
                && !build_artifact
                && (m.len() < 1 << 30
                    || !matches!(
                        path.extension()
                            .and_then(|x| x.to_str())
                            .unwrap_or_default()
                            .to_ascii_lowercase()
                            .as_str(),
                        "zip"
                            | "7z"
                            | "rar"
                            | "tar"
                            | "gz"
                            | "iso"
                            | "img"
                            | "mov"
                            | "mp4"
                            | "mkv"
                            | "avi"
                            | "m4v"
                            | "wmv"
                            | "wav"
                            | "bak"
                            | "psd"
                            | "vhdx"
                            | "vhd"
                    ))
            {
                continue;
            }
            if kind == Kind::Cache && !cache(&path, base, &m, now) {
                continue;
            }
            let Some(class) = rules::classify(&path, kind, &m, now) else {
                continue;
            };
            if build_artifact && class != Kind::Build {
                continue;
            }
            if let Some(mut e) = candidate(&path, class, &m) {
                let Target::File(_, id) = &e.target else {
                    continue;
                };
                if !scan.seen.insert((id.volume, id.index)) {
                    continue;
                }
                if matches!(class, Kind::Cache | Kind::Browser | Kind::Thumb)
                    && open(&path, true).is_none()
                {
                    e.kind = Kind::InUse
                }
                scan.rows.push(e)
            } else if m.len() > 0 {
                scan.skipped += 1
            }
        }
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct BinState {
    count: i64,
    created: u64,
    changed: u64,
}
fn bin_state(d: char, n: i64) -> Option<BinState> {
    let dir = root(d)
        .join("$Recycle.Bin")
        .join(super::memory::current_sid()?);
    if !directory(&dir) {
        return None;
    }
    let m = fs::symlink_metadata(dir).ok()?;
    Some(BinState {
        count: n,
        created: m.creation_time(),
        changed: m.last_write_time(),
    })
}
fn bin(d: char) -> Option<(u64, i64)> {
    let mut q = SHQUERYRBINFO {
        cbSize: std::mem::size_of::<SHQUERYRBINFO>() as _,
        ..Default::default()
    };
    unsafe { SHQueryRecycleBinW(PCWSTR(wide(&root(d)).as_ptr()), &mut q) }.ok()?;
    Some((q.i64Size.try_into().ok()?, q.i64NumItems))
}
fn delivery(expected: Option<u64>) -> Option<u64> {
    let dir = win_dir();
    if !dir.is_absolute() {
        return None;
    }
    let cmd = expected
        .map(|n| {
            format!(
                "if($s.CacheSizeBytes -ne {n}){{exit 1}};Delete-DeliveryOptimizationCache -Force | Out-Null;"
            )
        })
        .unwrap_or_default();
    let script = format!(
        r#"$ErrorActionPreference='Stop';Import-Module -DisableNameChecking "$PSHOME\Modules\DeliveryOptimization\DeliveryOptimization.psd1";$s=Get-DeliveryOptimizationPerfSnap;if($s.ForegroundDownloadCount -or $s.BackgroundDownloadCount -or $s.ForegroundDownloadsPending -or $s.BackgroundDownloadsPending){{exit 1}};{cmd}[Console]::Write((Get-DeliveryOptimizationPerfSnap).CacheSizeBytes)"#
    );
    let out = Command::new(dir.join(r"System32\WindowsPowerShell\v1.0\powershell.exe"))
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .creation_flags(0x08000000)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8(out.stdout).ok()?.trim().parse().ok()
}

fn same_drive(d: char, path: &Path) -> bool {
    path.to_str().is_some_and(|s| {
        s.get(..3)
            .is_some_and(|p| p.eq_ignore_ascii_case(&format!("{d}:\\")))
    })
}
pub(super) fn scan(d: char, stop: &AtomicBool, deep: bool, closed: bool) -> Scan {
    let mut scan = Scan {
        space: space(d),
        drives: drives(),
        ..Default::default()
    };
    if !scan.drives.contains(&d) {
        scan.skipped = 1;
        return scan;
    }
    let base = root(d);
    if let Some(local) = known(&FOLDERID_LocalAppData).filter(|p| same_drive(d, p)) {
        if deep {
            rules::leftovers(&mut scan, &local, stop)
        }
        walk(&mut scan, &local.join("D3DSCache"), Kind::Cache, stop, &[]);
        for (p, k) in rules::roots(&local) {
            if stop.load(Ordering::Relaxed) {
                return scan;
            }
            if k == Kind::Browser && !closed {
                scan.rows
                    .push(Entry::locked(Kind::InUse, p.display().to_string(), 0));
                continue;
            }
            if k != Kind::Dev || deep {
                walk(&mut scan, &p, k, stop, &[])
            }
        }
        walk(&mut scan, &local.join("Temp"), Kind::Temp, stop, &[]);
    }
    let downloads = known(&FOLDERID_Downloads).filter(|p| {
        same_drive(d, p)
            && p.parent().is_some()
            && !p.starts_with(win_dir())
            && ![
                "Program Files",
                "Program Files (x86)",
                "ProgramData",
                "$Recycle.Bin",
                "System Volume Information",
            ]
            .iter()
            .any(|name| p.starts_with(base.join(name)))
    });
    if let Some(path) = &downloads {
        walk(&mut scan, path, Kind::Downloads, stop, &[])
    }
    if stop.load(Ordering::Relaxed) {
        return scan;
    }
    if let Some((size, n)) = bin(d).filter(|(_, n)| *n > 0) {
        if let Some(state) = bin_state(d, n) {
            scan.rows.push(Entry {
                kind: Kind::Bin,
                size,
                title: format!("{}:", d),
                target: Target::Bin(d, state),
            })
        } else {
            scan.skipped += 1;
            scan.rows.push(Entry::locked(
                Kind::InUse,
                format!("{d}: {}", super::tr("bin")),
                size,
            ))
        }
    }
    if d == system() {
        if deep && let Some(size) = delivery(None).filter(|s| *s > 0) {
            scan.rows.push(Entry {
                kind: Kind::Delivery,
                title: "Windows".into(),
                size,
                target: Target::Delivery,
            })
        }
        scan.rows.push(Entry::locked(
            Kind::System,
            "WinSxS · Installer · DriverStore".into(),
            0,
        ));
        let size = ["pagefile.sys", "hiberfil.sys"]
            .into_iter()
            .filter_map(|f| fs::symlink_metadata(base.join(f)).ok())
            .map(|m| m.len())
            .sum();
        scan.rows.push(Entry::locked(
            Kind::Swap,
            "pagefile.sys · hiberfil.sys".into(),
            size,
        ));
    }
    if deep {
        let mut excluded: Vec<_> = downloads.into_iter().collect();
        if let Some(profile) = known(&FOLDERID_Profile).filter(|p| same_drive(d, p)) {
            walk(&mut scan, &profile, Kind::Large, stop, &excluded);
            excluded.push(profile);
        }
        if d != system() {
            walk(&mut scan, &base, Kind::Large, stop, &excluded)
        }
        rules::duplicates(&mut scan, stop);
    }
    if scan.offline > 0 {
        scan.rows.push(Entry::locked(
            Kind::Offline,
            format!("{} ×", scan.offline),
            0,
        ))
    }
    scan.seen = Default::default();
    scan
}
fn checked(path: &Path, id: &Stamp) -> Option<File> {
    if !directory(path.parent()?) {
        return None;
    }
    let file = open(path, true)?;
    let mut buf = [0u16; 32768];
    let n = unsafe {
        GetFinalPathNameByHandleW(handle(&file), &mut buf, GETFINALPATHNAMEBYHANDLE_FLAGS(0))
    } as usize;
    let real = String::from_utf16(buf.get(..n)?).ok()?;
    if real.strip_prefix(r"\\?\")? != path.to_str()? || stamp(&file)?.ne(id) {
        return None;
    }
    Some(file)
}
fn drop_cache(path: &Path, id: &Stamp, base: &Path) -> Option<()> {
    let file = checked(path, id)?;
    if !cache(path, base, &file.metadata().ok()?, SystemTime::now()) {
        return None;
    }
    dispose(file)
}
fn dispose(file: File) -> Option<()> {
    let info = FILE_DISPOSITION_INFO {
        DeleteFile: true.into(),
    };
    unsafe {
        SetFileInformationByHandle(
            handle(&file),
            FileDispositionInfo,
            (&info as *const FILE_DISPOSITION_INFO).cast(),
            std::mem::size_of_val(&info) as u32,
        )
    }
    .ok()
}
fn drop_generated(p: &Path, id: &Stamp, k: Kind, roots: &[(PathBuf, Kind)]) -> Option<()> {
    let base = p.parent()?;
    if !roots.iter().any(|(dir, kind)| dir == base && *kind == k) {
        return None;
    }
    let _index = if k == Kind::Browser {
        Some(open(&base.join("index"), true)?)
    } else {
        None
    };
    let file = checked(p, id)?;
    if rules::classify(p, k, &file.metadata().ok()?, SystemTime::now())? != k {
        return None;
    }
    dispose(file)
}
fn recycle(path: &Path, id: &Stamp) -> windows::core::Result<()> {
    let fail = windows::core::Error::from_thread;
    let guard = checked(path, id).ok_or_else(fail)?;
    unsafe {
        let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER)?;
        op.SetOperationFlags(
            FOFX_RECYCLEONDELETE
                | FOF_ALLOWUNDO
                | FOF_WANTNUKEWARNING
                | FOFX_EARLYFAILURE
                | FOF_NOERRORUI
                | FOF_SILENT,
        )?;
        let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(wide(path).as_ptr()), None)?;
        op.DeleteItem(&item, None)?;
        drop(guard);
        op.PerformOperations()?;
        if op.GetAnyOperationsAborted()?.as_bool() || !matches!(path.try_exists(), Ok(false)) {
            return Err(fail());
        }
    }
    Ok(())
}
pub(super) fn execute(
    items: &[Entry],
    quick: bool,
    closed: bool,
) -> (Vec<usize>, Vec<&'static str>) {
    let mut done = Vec::new();
    let mut reasons = Vec::with_capacity(items.len());
    let local = known(&FOLDERID_LocalAppData);
    let cache_dir = local.as_ref().map(|p| p.join("D3DSCache"));
    let mut roots = if quick
        || items
            .iter()
            .any(|e| matches!(e.kind, Kind::Dev | Kind::Dump))
    {
        local.as_deref().map(rules::roots).unwrap_or_default()
    } else {
        Vec::new()
    };
    if quick && !closed {
        roots.retain(|(_, k)| *k != Kind::Browser)
    }
    let initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
    for (i, e) in items.iter().enumerate() {
        let ok = match (&e.target, e.kind, quick) {
            (Target::File(p, id), Kind::Cache, true) => cache_dir
                .as_ref()
                .is_some_and(|base| drop_cache(p, id, base).is_some()),
            (Target::File(p, id), k @ (Kind::Browser | Kind::Thumb), true) => {
                drop_generated(p, id, k, &roots).is_some()
            }
            (Target::File(p, id), k, false)
                if initialized && rules::manual_file(k) && k != Kind::Duplicate =>
            {
                let origin = match k {
                    Kind::Build => Kind::Temp,
                    Kind::Installer | Kind::Backup => Kind::Downloads,
                    _ => k,
                };
                let valid_root = match k {
                    Kind::Dev => roots
                        .iter()
                        .any(|(dir, kind)| *kind == k && p.starts_with(dir)),
                    Kind::Dump => {
                        roots
                            .iter()
                            .any(|(dir, kind)| *kind == k && p.starts_with(dir))
                            || local
                                .as_ref()
                                .is_some_and(|l| p.starts_with(l.join("Temp")))
                    }
                    Kind::Downloads | Kind::Installer => {
                        known(&FOLDERID_Downloads).is_some_and(|dir| p.starts_with(dir))
                    }
                    _ => true,
                };
                valid_root
                    && fs::symlink_metadata(p)
                        .ok()
                        .and_then(|m| rules::classify(p, origin, &m, SystemTime::now()))
                        == Some(k)
                    && recycle(p, id).is_ok()
            }
            (Target::Copy(check), Kind::Duplicate, false) if initialized => check
                .retained()
                .is_some_and(|_retained| recycle(&check.path, &check.stamp).is_ok()),
            (Target::Bin(d, n), Kind::Bin, false)
                if initialized
                    && items.len() == 1
                    && bin(*d) == Some((e.size, n.count))
                    && bin_state(*d, n.count) == Some(*n) =>
            {
                unsafe { SHEmptyRecycleBinW(None, PCWSTR(wide(&root(*d)).as_ptr()), 0) }.is_ok()
                    && bin(*d).is_some_and(|(_, c)| c == 0)
            }
            (Target::Delivery, Kind::Delivery, true) => {
                delivery(Some(e.size)).is_some_and(|n| n < e.size)
            }
            _ => false,
        };
        if ok {
            done.push(i);
            reasons.push("done")
        } else {
            let why = match &e.target {
                Target::File(path, id)
                    if open(path, false).and_then(|f| stamp(&f)).as_ref() != Some(id) =>
                {
                    "changed"
                }
                Target::File(path, _)
                    if open(path, true).is_none() || e.kind == Kind::Browser && !closed =>
                {
                    "blocked"
                }
                Target::Bin(_, _) | Target::Copy(_) => "uncertain",
                _ => "skipped",
            };
            reasons.push(why)
        }
    }
    if initialized {
        unsafe { CoUninitialize() }
    }
    (done, reasons)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cleanup_browser_cache_requires_exact_root_idle_index_and_unchanged_identity() {
        let base = std::env::temp_dir().join(format!(
            "argus-web-cache-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&base).unwrap();
        let entry = base.join("0011223344556677_0");
        let index = base.join("index");
        fs::write(&entry, b"data").unwrap();
        fs::write(&index, b"index").unwrap();
        let old = SystemTime::now() - Duration::from_secs(8 * 86400);
        let make_old = || {
            File::options()
                .write(true)
                .open(&entry)
                .unwrap()
                .set_modified(old)
                .unwrap()
        };
        make_old();
        let id = stamp(&open(&entry, false).unwrap()).unwrap();
        let roots = [(base.clone(), Kind::Browser)];
        assert!(drop_generated(&entry, &id, Kind::Browser, &[]).is_none());
        let guard = File::open(&index).unwrap();
        assert!(drop_generated(&entry, &id, Kind::Browser, &roots).is_none());
        drop(guard);
        let saved = base.join("held");
        fs::rename(&entry, &saved).unwrap();
        fs::write(&entry, b"data").unwrap();
        make_old();
        assert!(drop_generated(&entry, &id, Kind::Browser, &roots).is_none());
        let current = stamp(&open(&entry, false).unwrap()).unwrap();
        assert!(drop_generated(&entry, &current, Kind::Browser, &roots).is_some());
        assert!(saved.exists() && index.exists());
        fs::remove_file(index).unwrap();
        fs::remove_file(saved).unwrap();
        fs::remove_dir(base).unwrap()
    }
    #[test]
    fn cleanup_classification_and_duplicate_recheck() {
        let root = std::env::temp_dir().join(format!(
            "argus-cleanup-v2-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        let nested = root.join("CMakeFiles");
        fs::create_dir(&nested).unwrap();
        let obj = nested.join("demo.obj");
        fs::write(&obj, b"work").unwrap();
        let class =
            |p: &Path, k| rules::classify(p, k, &obj.metadata().unwrap(), SystemTime::now());
        assert_eq!(class(&obj, Kind::Temp), Some(Kind::Project));
        fs::write(root.join("CMakeCache.txt"), "generated").unwrap();
        assert_eq!(class(&obj, Kind::Temp), Some(Kind::Project));
        fs::write(root.join("build.ninja"), "generated").unwrap();
        assert_eq!(class(&obj, Kind::Temp), Some(Kind::Build));
        for name in [
            "release.elf",
            "esp.bin",
            "device.map",
            "app.py",
            "sdk/core.zip",
            "Downloads/demo.vhdx",
            "wechat files/attachments/a.mp4",
            "drivers/setup.exe",
            "Customer/report.pptx",
        ] {
            assert!(class(&root.join(name), Kind::Downloads).unwrap().group() >= 2);
        }
        assert_eq!(
            class(&root.join("unknown.tmp"), Kind::Temp),
            Some(Kind::Temp)
        );
        let stop = AtomicBool::new(false);
        for (name, b) in [("a.mp4", 7), ("b.mp4", 7), ("c.mp4", 9)] {
            fs::write(root.join(name), vec![b; 1 << 20]).unwrap()
        }
        let mut scan = Scan::default();
        walk(&mut scan, &root, Kind::Downloads, &stop, &[]);
        let n = scan.rows.len();
        walk(&mut scan, &root, Kind::Downloads, &stop, &[]);
        assert_eq!(scan.rows.len(), n);
        rules::duplicates(&mut scan, &stop);
        assert_eq!(
            scan.rows
                .iter()
                .filter(|e| e.kind == Kind::Duplicate)
                .count(),
            1
        );
        let c = scan
            .rows
            .iter()
            .find_map(|e| {
                if let Target::Copy(c) = &e.target {
                    Some(c)
                } else {
                    None
                }
            })
            .unwrap();
        assert!(c.retained().is_some());
        fs::write(&c.keep, b"modified").unwrap();
        assert!(c.retained().is_none());
        assert!(c.path.exists());
        let mut capped = Scan {
            visited: VISIT_LIMIT,
            ..Default::default()
        };
        walk(&mut capped, &root, Kind::Downloads, &stop, &[]);
        assert!(capped.skipped > 0 && capped.rows.is_empty());
        for name in [
            "a.mp4",
            "b.mp4",
            "c.mp4",
            "CMakeCache.txt",
            "build.ninja",
            "CMakeFiles/demo.obj",
        ] {
            fs::remove_file(root.join(name)).unwrap()
        }
        fs::remove_dir(nested).unwrap();
        fs::remove_dir(root).unwrap()
    }
    #[test]
    fn cleanup_cache_only_deletes_an_unchanged_old_unlocked_cache_file() {
        let dir = std::env::temp_dir().join(format!(
            "argus-cleanup-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("shader.bin");
        let old = SystemTime::now() - Duration::from_secs(8 * 86400);
        fs::write(&path, b"test").unwrap();
        let fresh = stamp(&open(&path, false).unwrap()).unwrap();
        assert!(drop_cache(&path, &fresh, &dir).is_none());
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(old)
            .unwrap();
        let id = stamp(&open(&path, false).unwrap()).unwrap();
        let m = path.metadata().unwrap();
        assert!(!cache(
            &dir.join("unknown/old.bin"),
            &dir,
            &m,
            SystemTime::now()
        ));
        assert!(!cache(&dir.join("work.docx"), &dir, &m, SystemTime::now()));
        assert!(drop_cache(&path, &fresh, &dir).is_none());
        assert!(drop_cache(&path, &id, &dir.join("other")).is_none());
        let guard = File::open(&path).unwrap();
        assert!(drop_cache(&path, &id, &dir).is_none());
        drop(guard);
        let alias = dir.join("link.bin");
        fs::hard_link(&path, &alias).unwrap();
        assert!(drop_cache(&path, &id, &dir).is_none());
        fs::remove_file(&alias).unwrap();
        let mut scan = Scan::default();
        walk(&mut scan, &dir, Kind::Cache, &AtomicBool::new(true), &[]);
        assert!(scan.rows.is_empty());
        walk(&mut scan, &dir, Kind::Cache, &AtomicBool::new(false), &[]);
        assert_eq!(scan.rows.len(), 1);
        assert!(drop_cache(&path, &id, &dir).is_some());
        assert!(!path.exists());
        fs::remove_dir(dir).unwrap();
    }
}
