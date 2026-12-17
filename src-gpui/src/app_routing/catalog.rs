//! Catalogs are created on demand and dropped with the picker.
use super::{MAX_PATHS, Target, valid_path};
use std::{
    collections::HashSet,
    fs,
    os::windows::fs::MetadataExt,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

pub(crate) fn installer(path: &str) -> bool {
    let name = path
        .rsplit('\\')
        .next()
        .unwrap_or(path)
        .to_ascii_lowercase();
    name.starts_with("unins")
        || name.starts_with("setup")
        || name.starts_with("install")
        || name.contains("_install")
        || name.contains("-install")
        || name.contains("_uninstall")
        || name.contains("-uninstall")
}

#[derive(Default)]
pub(crate) struct Catalog {
    pub rows: Vec<Target>,
    pub warning: Option<&'static str>,
}

impl Catalog {
    pub fn files(paths: impl IntoIterator<Item = String>) -> Self {
        let mut out = Self::default();
        let mut seen = HashSet::new();
        for path in paths {
            if !valid_path(&path) {
                out.warning = Some("skipped");
                continue;
            }
            if !seen.insert(path.to_lowercase()) {
                continue;
            }
            if out.rows.len() >= MAX_PATHS {
                out.warning = Some("limit");
                break;
            }
            out.rows.push(Target::file(path));
        }
        out
    }
    pub fn scan(folder: &str, cancel: &AtomicBool) -> Self {
        let root = Path::new(folder);
        let mut pending = vec![root.to_owned()];
        let mut paths = Vec::new();
        let mut warning = None;
        let mut visited = 0;
        const REPARSE: u32 = 0x400;
        'walk: while let Some(dir) = pending.pop() {
            if cancel.load(Ordering::Relaxed) {
                return Self::default();
            }
            if !fs::symlink_metadata(&dir)
                .is_ok_and(|m| m.is_dir() && m.file_attributes() & REPARSE == 0)
            {
                warning = Some("skipped");
                continue;
            }
            let Ok(entries) = fs::read_dir(dir) else {
                warning = Some("skipped");
                continue;
            };
            for entry in entries {
                if cancel.load(Ordering::Relaxed) {
                    return Self::default();
                }
                visited += 1;
                if visited > 250_000 || pending.len() > 16384 {
                    warning = Some("limit");
                    break 'walk;
                }
                let Ok(entry) = entry else {
                    warning = Some("skipped");
                    continue;
                };
                let Ok(meta) = entry.metadata() else {
                    warning = Some("skipped");
                    continue;
                };
                if meta.file_attributes() & REPARSE != 0 {
                    warning = Some("skipped");
                    continue;
                }
                if meta.is_dir() {
                    pending.push(entry.path());
                    continue;
                }
                if !meta.is_file()
                    || !entry
                        .path()
                        .extension()
                        .is_some_and(|x| x.eq_ignore_ascii_case("exe"))
                {
                    continue;
                }
                let Ok(path) = entry.path().into_os_string().into_string() else {
                    warning = Some("skipped");
                    continue;
                };
                if paths.len() >= MAX_PATHS {
                    warning = Some("limit");
                    break 'walk;
                }
                paths.push(path);
            }
        }
        paths.sort_by_cached_key(|p| (p.matches('\\').count(), p.to_lowercase()));
        let mut found = Self::files(paths);
        found.warning = warning.or(found.warning);
        found
    }
    pub fn system() -> Self {
        use windows::Win32::System::SystemInformation::GetWindowsDirectoryW;
        let mut out = Self::default();
        let mut seen = HashSet::new();
        let mut dir = [0u16; 260];
        // SAFETY: the binding passes the slice's length to the OS.
        let size = unsafe { GetWindowsDirectoryW(Some(&mut dir)) } as usize;
        if size > 0 && size < dir.len() {
            let root = String::from_utf16_lossy(&dir[..size]);
            for (label, rel) in [
                ("explorer", r"explorer.exe"),
                ("rdp", r"System32\mstsc.exe"),
                ("cmd", r"System32\cmd.exe"),
                (
                    "powershell",
                    r"System32\WindowsPowerShell\v1.0\powershell.exe",
                ),
                ("monitor", r"System32\resmon.exe"),
                ("taskmgr", r"System32\Taskmgr.exe"),
                ("notepad", r"System32\notepad.exe"),
                ("control", r"System32\control.exe"),
                ("registry", r"regedit.exe"),
                ("narrator", r"System32\Narrator.exe"),
                ("magnify", r"System32\Magnify.exe"),
                ("keyboard", r"System32\osk.exe"),
            ] {
                let path = format!(r"{root}\{rel}");
                if valid_path(&path) && Path::new(&path).is_file() {
                    seen.insert(path.to_lowercase());
                    out.rows.push(Target {
                        path,
                        label: label.into(),
                        ..Default::default()
                    });
                }
            }
        }
        match argus_core::startup::package_apps() {
            Ok(apps) => {
                for app in apps {
                    if valid_path(&app.path) && seen.insert(app.path.to_lowercase()) {
                        out.rows.push(Target {
                            path: app.path,
                            name: app.name,
                            package: app.id,
                            ..Default::default()
                        });
                    }
                }
            }
            Err(_) => out.warning = Some("skipped"),
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn files_and_recursive_scan() {
        let tmp = std::env::temp_dir().join(format!("argus-scan-{}", std::process::id()));
        fs::create_dir(&tmp).unwrap();
        fs::create_dir(tmp.join("a")).unwrap();
        for f in ["app.exe", "a/app.EXE", "a/Uninstall.exe", "a/other.dll"] {
            fs::write(tmp.join(f), []).unwrap();
        }
        let dir = tmp.to_str().unwrap();
        let found = Catalog::scan(dir, &AtomicBool::new(false));
        assert_eq!(found.rows.len(), 3);
        assert_eq!(found.rows.iter().filter(|r| installer(&r.path)).count(), 1);
        assert!(Catalog::scan(dir, &AtomicBool::new(true)).rows.is_empty());
        fs::remove_dir_all(tmp).unwrap();
    }
    #[test]
    #[ignore = "reads current user's package registrations"]
    fn local_catalog() {
        let start = std::time::Instant::now();
        let list = Catalog::system();
        let n = list.rows.iter().filter(|r| !r.package.is_empty()).count();
        eprintln!(
            "desktop {} packaged {n}, {:?}, warning {:?}",
            list.rows.len() - n,
            start.elapsed(),
            list.warning
        );
        assert!(n > 0);
        assert!(list.rows.iter().any(|r| r.label == "explorer"));
        assert!(list.rows.iter().all(|r| valid_path(&r.path)));
    }
}
