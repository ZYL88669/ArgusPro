//! Read-only discovery and separately validated cleanup. Never traverse links.
use super::{Entry, Kind, Scan, Target};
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
            fs::symlink_metadata(p).is_ok_and(|m| m.is_dir() && m.file_attributes() & 0x400 == 0)
        })
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Stamp {
    volume: u32,
    index: u64,
    bytes: u64,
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
    Some(Stamp {
        volume: i.dwVolumeSerialNumber,
        index: (i.nFileIndexHigh as u64) << 32 | i.nFileIndexLow as u64,
        bytes: m.len(),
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
        size: m.len(),
        target: Target::File(path.to_owned(), id),
    })
}
const LIMIT: usize = 20000;
fn walk(scan: &mut Scan, base: &Path, kind: Kind, stop: &AtomicBool, excluded: &[PathBuf]) {
    if !directory(base) {
        return;
    }
    let now = SystemTime::now();
    let mut stack = vec![base.to_owned()];
    while let Some(dir) = stack.pop() {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            scan.skipped += 1;
            continue;
        };
        for item in entries {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            let Ok(item) = item else {
                scan.skipped += 1;
                continue;
            };
            let Ok(m) = item.metadata() else {
                scan.skipped += 1;
                continue;
            };
            if m.file_attributes() & UNSAFE != 0 {
                continue;
            }
            let path = item.path();
            if m.is_dir() {
                if kind == Kind::Cache {
                    continue;
                }
                if excluded.contains(&path)
                    || m.file_attributes() & 2 != 0
                    || path.components().count() > 64
                {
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
            if kind == Kind::Large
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
            if scan.rows.len() >= LIMIT {
                scan.skipped += 1;
                return;
            }
            if let Some(e) = candidate(&path, kind, &m) {
                scan.rows.push(e)
            }
        }
    }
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
pub(super) fn scan(d: char, stop: &AtomicBool) -> Scan {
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
        walk(&mut scan, &local.join("D3DSCache"), Kind::Cache, stop, &[]);
        walk(&mut scan, &local.join("Temp"), Kind::Temp, stop, &[]);
    }
    let downloads = known(&FOLDERID_Downloads)
        .filter(|p| same_drive(d, p) && p.parent().is_some() && p != &win_dir());
    if let Some(path) = &downloads {
        walk(&mut scan, path, Kind::Downloads, stop, &[])
    }
    if stop.load(Ordering::Relaxed) {
        return scan;
    }
    if let Some((size, n)) = bin(d).filter(|(_, n)| *n > 0) {
        scan.rows.push(Entry {
            kind: Kind::Bin,
            size,
            title: format!("{}:", d),
            target: Target::Bin(d, n),
        })
    }
    if d == system() {
        if let Some(size) = delivery(None).filter(|s| *s > 0) {
            scan.rows.push(Entry {
                kind: Kind::Delivery,
                title: "Windows".into(),
                size,
                target: Target::Delivery,
            })
        }
        scan.rows
            .push(Entry::locked(Kind::System, "WinSxS · Installer".into(), 0));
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
    let mut excluded: Vec<_> = downloads.into_iter().collect();
    if let Some(profile) = known(&FOLDERID_Profile).filter(|p| same_drive(d, p)) {
        walk(&mut scan, &profile, Kind::Large, stop, &excluded);
        excluded.push(profile);
    }
    if d != system() {
        walk(&mut scan, &base, Kind::Large, stop, &excluded)
    }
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
pub(super) fn execute(items: &[Entry], quick: bool) -> Vec<usize> {
    let mut done = Vec::new();
    let cache_dir = known(&FOLDERID_LocalAppData).map(|p| p.join("D3DSCache"));
    let initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
    // Process the original bin first so files just recycled can never be emptied.
    let mut ordered: Vec<_> = items.iter().enumerate().collect();
    ordered.sort_by_key(|(_, e)| e.kind != Kind::Bin);
    for (i, e) in ordered {
        let ok = match (&e.target, e.kind, quick) {
            (Target::File(p, id), Kind::Cache, true) => cache_dir
                .as_ref()
                .is_some_and(|base| drop_cache(p, id, base).is_some()),
            (Target::File(p, id), Kind::Large | Kind::Temp | Kind::Downloads, false)
                if initialized =>
            {
                recycle(p, id).is_ok()
            }
            (Target::Bin(d, n), Kind::Bin, false)
                if initialized && bin(*d) == Some((e.size, *n)) =>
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
            done.push(i)
        }
    }
    if initialized {
        unsafe { CoUninitialize() }
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;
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
