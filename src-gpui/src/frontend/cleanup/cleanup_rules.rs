//! Rules with location and producer evidence. Neither age nor extension alone grants deletion.
use super::*;
use sha2::{Digest, Sha256};
use std::{collections::HashMap, io::Read};

pub(super) fn manual_file(k: Kind) -> bool {
    matches!(
        k,
        Kind::Large
            | Kind::Downloads
            | Kind::Build
            | Kind::Dev
            | Kind::Dump
            | Kind::Duplicate
            | Kind::Installer
            | Kind::Backup
    )
}
fn under(path: &Path, names: &[&str]) -> bool {
    path.ancestors().skip(1).any(|p| {
        p.file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|n| names.iter().any(|v| v.eq_ignore_ascii_case(n)))
    })
}
pub(super) fn leftovers(scan: &mut Scan, local: &Path, stop: &AtomicBool) {
    if !directory(local) {
        return;
    }
    let Ok(entries) = fs::read_dir(local) else {
        scan.skipped += 1;
        return;
    };
    // A Squirrel marker is insufficient evidence to remove an entire application tree.
    for e in entries.take(512).flatten() {
        if stop.load(Ordering::Relaxed) || scan.rows.len() >= LIMIT {
            return;
        }
        let p = e.path();
        if e.metadata()
            .is_ok_and(|m| m.is_dir() && m.file_attributes() & UNSAFE == 0)
            && regular(&p.join(".dead"))
            && directory(&p)
            && regular(&p.join("Update.exe"))
        {
            scan.rows
                .push(Entry::locked(Kind::Leftover, p.display().to_string(), 0));
        }
    }
}
fn regular(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| m.is_file() && m.file_attributes() & UNSAFE == 0)
}
fn build(p: &Path, ext: &str, name: &str) -> bool {
    if ext != "obj" && !(ext == "a" && name.starts_with("lib")) {
        return false;
    }
    p.ancestors().skip(1).take(12).any(|base| {
        if !regular(&base.join("build.ninja")) || !regular(&base.join("CMakeCache.txt")) {
            return false;
        }
        let Ok(rel) = p.strip_prefix(base) else {
            return false;
        };
        (ext == "obj" && under(rel, &["CMakeFiles"]))
            || (ext == "a"
                && rel.starts_with("esp-idf")
                && regular(&base.join("project_description.json")))
    })
}
fn old(m: &fs::Metadata, now: SystemTime) -> bool {
    m.modified()
        .ok()
        .and_then(|v| now.duration_since(v).ok())
        .is_some_and(|v| v >= Duration::from_secs(7 * 86400))
}
fn browser_file(name: &str) -> bool {
    (name.len() == 18 && name.ends_with("_0") && name[..16].bytes().all(|c| c.is_ascii_hexdigit()))
        || (name.len() == 8
            && name.starts_with("f_")
            && name[2..].bytes().all(|c| c.is_ascii_hexdigit()))
}
pub(super) fn classify(p: &Path, k: Kind, m: &fs::Metadata, now: SystemTime) -> Option<Kind> {
    let name = p.file_name()?.to_str()?.to_ascii_lowercase();
    let ext = p
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let ext = ext.as_str();
    if under(
        p,
        &[
            "wechat files",
            "weixin files",
            "xwechat_files",
            "tencent files",
            "qq",
            "wechat",
            "telegram desktop",
            "telegram files",
            "codex",
            ".codex",
            ".orca",
            "customer",
            "customers",
            "attachments",
            "FileStorage",
            "OneDrive",
            "Dropbox",
            "iCloudDrive",
        ],
    ) {
        return Some(Kind::Private);
    }
    if matches!(
        ext,
        "vhd"
            | "vhdx"
            | "vmdk"
            | "vdi"
            | "avhdx"
            | "qcow2"
            | "elf"
            | "map"
            | "bin"
            | "hex"
            | "uf2"
            | "pem"
            | "key"
            | "pfx"
            | "kicad_pcb"
            | "c"
            | "cpp"
            | "h"
            | "rs"
            | "py"
            | "js"
            | "ts"
            | "sh"
            | "ps1"
            | "bat"
            | "cmd"
            | "onnx"
            | "pt"
            | "gguf"
            | "ppt"
            | "pptx"
            | "db"
            | "sqlite"
            | "log"
            | "patch"
            | "git"
            | "ino"
            | "part"
            | "crdownload"
            | "partial"
    ) && !matches!(k, Kind::Cache | Kind::Thumb)
    {
        return Some(Kind::Project);
    }
    if matches!(ext, "inf" | "cat" | "sys")
        || under(
            p,
            &[
                "drivers",
                "driverstore",
                "swsetup",
                "driver",
                "nvidia",
                "amd",
            ],
        )
    {
        return Some(Kind::Driver);
    }
    if matches!(ext, "bak" | "old" | "backup") || under(p, &["backup", "backups", "rollback"]) {
        return Some(Kind::Backup);
    }
    if matches!(k, Kind::Temp | Kind::Large | Kind::Downloads) && build(p, ext, &name) {
        return Some(Kind::Build);
    }
    if under(
        p,
        &[
            ".git",
            ".svn",
            "src",
            "sdk",
            "firmware",
            "projects",
            "workspace",
            "node_modules",
            "OTA",
            "recovery",
            "tools",
            "venv",
        ],
    ) {
        return Some(Kind::Project);
    }
    match k {
        Kind::Cache => Some(k),
        Kind::Browser if name.is_ascii() && browser_file(&name) && old(m, now) => Some(k),
        Kind::Thumb if name.starts_with("thumbcache_") && ext == "db" && old(m, now) => Some(k),
        Kind::Dev
            if matches!(ext, "whl" | "body" | "nupkg" | "dat" | "tgz" | "crate")
                || name.len() == 118 && name.bytes().all(|v| v.is_ascii_hexdigit()) =>
        {
            Some(k)
        }
        Kind::Dump if matches!(ext, "dmp" | "mdmp" | "wer" | "hdmp") => Some(k),
        Kind::Downloads if matches!(ext, "msi" | "msix" | "msixbundle" | "appx" | "exe") => {
            Some(Kind::Installer)
        }
        Kind::Temp if matches!(ext, "obj" | "a" | "lib") => Some(Kind::Project),
        Kind::Temp if matches!(ext, "dmp" | "mdmp") => Some(Kind::Dump),
        Kind::Downloads | Kind::Large | Kind::Temp => Some(k),
        _ => None,
    }
}
pub(super) fn roots(local: &Path) -> Vec<(PathBuf, Kind)> {
    let mut v = vec![
        (local.join(r"Microsoft\Windows\Explorer"), Kind::Thumb),
        (local.join("CrashDumps"), Kind::Dump),
        (
            local.join(r"Microsoft\Windows\WER\ReportArchive"),
            Kind::Dump,
        ),
        (local.join(r"pip\Cache\wheels"), Kind::Dev),
        (local.join(r"pip\Cache\http-v2"), Kind::Dev),
        (local.join(r"NuGet\v3-cache"), Kind::Dev),
        (
            local.join(r"npm-cache\_cacache\content-v2\sha512"),
            Kind::Dev,
        ),
    ];
    for browser in [r"Microsoft\Edge\User Data", r"Google\Chrome\User Data"] {
        let dir = local.join(browser);
        if !directory(&dir) {
            continue;
        }
        if let Ok(items) = fs::read_dir(dir) {
            for item in items.flatten().take(256) {
                let n = item.file_name();
                let Some(s) = n.to_str() else { continue };
                if s == "Default"
                    || s.strip_prefix("Profile ")
                        .is_some_and(|n| n.parse::<u32>().is_ok())
                {
                    let path = item.path().join(r"Cache\Cache_Data");
                    if directory(&path) && regular(&path.join("index")) {
                        v.push((path, Kind::Browser))
                    }
                }
            }
        }
    }
    v
}
pub(super) fn digest(p: &Path, id: &Stamp, stop: &AtomicBool) -> Option<([u8; 32], File)> {
    if !directory(p.parent()?) {
        return None;
    }
    let mut f = OpenOptions::new()
        .read(true)
        .share_mode(1)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0 | FILE_FLAG_SEQUENTIAL_SCAN.0)
        .open(p)
        .ok()?;
    if stamp(&f)?.ne(id) {
        return None;
    }
    let mut hash = Sha256::new();
    let mut buf = vec![0; 128 * 1024];
    loop {
        if stop.load(Ordering::Relaxed) {
            return None;
        }
        let n = f.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    Some((hash.finalize().into(), f))
}
pub(super) fn duplicates(scan: &mut Scan, stop: &AtomicBool) {
    // Keep one readable media copy outside the selection, never hash arbitrary user documents.
    let mut by_size = HashMap::<u64, Vec<usize>>::new();
    for (i, e) in scan.rows.iter().enumerate() {
        if e.kind == Kind::Downloads
            && let Target::File(p, id) = &e.target
            && matches!(
                p.extension().and_then(|s| s.to_str()),
                Some("mp4" | "jpg" | "png" | "mov" | "mkv" | "wav" | "mp3")
            )
            && (1 << 20..=256 << 20).contains(&id.bytes)
        {
            by_size.entry(id.bytes).or_default().push(i)
        }
    }
    let mut budget = 512u64 << 20;
    for (size, ids) in by_size.into_iter().filter(|(_, v)| v.len() > 1) {
        let mut keep = HashMap::new();
        for i in ids {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            if size > budget {
                scan.skipped += 1;
                continue;
            }
            budget -= size;
            let Target::File(p, id) = &scan.rows[i].target else {
                continue;
            };
            let Some((hash, _)) = digest(p, id, stop) else {
                scan.skipped += 1;
                continue;
            };
            let first = *keep.entry(hash).or_insert(i);
            if first == i {
                continue;
            }
            let Target::File(other, orig) = &scan.rows[first].target else {
                continue;
            };
            if id.volume == orig.volume && id.index == orig.index {
                continue;
            }
            let new = Target::Copy(Box::new(CopyCheck {
                path: p.clone(),
                stamp: id.clone(),
                keep: other.clone(),
                orig: orig.clone(),
                hash,
            }));
            scan.rows[i].target = new;
            scan.rows[i].kind = Kind::Duplicate;
            scan.rows[first].kind = Kind::Kept;
        }
    }
}
#[derive(Clone)]
pub(crate) struct CopyCheck {
    pub path: PathBuf,
    pub stamp: Stamp,
    pub keep: PathBuf,
    pub orig: Stamp,
    pub hash: [u8; 32],
}
impl CopyCheck {
    pub(super) fn retained(&self) -> Option<File> {
        let stop = AtomicBool::new(false);
        let (a, keep) = digest(&self.keep, &self.orig, &stop)?;
        let (b, _) = digest(&self.path, &self.stamp, &stop)?;
        (a == b && b == self.hash && self.orig.index != self.stamp.index).then_some(keep)
    }
}
