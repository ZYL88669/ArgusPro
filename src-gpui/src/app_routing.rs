//! The UI owns only the rules. The optional worker lives exactly as long as its
//! stdin pipe. All paths passed to it are data, never executable commands.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::windows::{fs::OpenOptionsExt, process::CommandExt},
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

pub(crate) mod catalog;
pub(crate) const MAX_PATHS: usize = 4096;
#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Target {
    pub path: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub package: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub label: String,
}
impl Target {
    pub fn file(path: String) -> Self {
        Self {
            path,
            ..Default::default()
        }
    }
}
#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct Rule {
    pub exe: String, // first path retained for single-EXE settings
    pub targets: Vec<Target>,
    pub folder: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub excluded: Vec<String>,
    pub recursive: bool,
    pub adapter: String,
    pub alias: String,
    pub protocol: usize, // Both, TCP, UDP
    pub family: usize,   // Dual, IPv4, IPv6
    pub system_dns: bool,
    pub fallback: bool,
    pub children: bool,
    pub enabled: bool,
}
impl Rule {
    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.targets
            .iter()
            .map(|x| x.path.as_str())
            .chain(self.targets.is_empty().then_some(self.exe.as_str()))
    }
    pub fn entries(&self) -> Vec<Target> {
        if self.targets.is_empty() {
            vec![Target::file(self.exe.clone())]
        } else {
            self.targets.clone()
        }
    }
    pub fn validate(&self, others: &[Rule], pos: Option<usize>) -> Result<(), &'static str> {
        let mut seen = std::collections::HashSet::new();
        let mut ids = std::collections::HashSet::new();
        let mut total = 0;
        for rule in others
            .iter()
            .enumerate()
            .filter(|(i, _)| Some(*i) != pos)
            .map(|(_, r)| r)
            .chain([self])
        {
            for path in rule.paths() {
                total += 1;
                if !valid_path(path) {
                    return Err("invalid");
                }
                if total > MAX_PATHS {
                    return Err("limit");
                }
                if !seen.insert(path.to_lowercase()) {
                    return Err("duplicate");
                }
            }
            for target in &rule.targets {
                if !target.package.is_empty() && !ids.insert(&target.package) {
                    return Err("duplicate");
                }
            }
        }
        Ok(())
    }
}
pub(crate) fn valid_path(path: &str) -> bool {
    let b = path.as_bytes();
    path.len() <= 32767
        && b.len() > 7
        && b[0].is_ascii_alphabetic()
        && b[1..3] == *b":\\"
        && path.to_ascii_lowercase().ends_with(".exe")
        && path[3..].split('\\').all(|s| {
            !s.is_empty()
                && !s.ends_with(['.', ' '])
                && !s.contains(['/', ':', '*', '?', '"', '<', '>', '|'])
                && !s.chars().any(char::is_control)
        })
}
fn encode(rules: &[Rule]) -> Option<Vec<u8>> {
    let mut buf = String::from("ARGUS-ROUTES/1\n");
    let mut seen = std::collections::HashSet::new();
    let mut apps = std::collections::HashMap::new();
    if rules
        .iter()
        .any(|r| r.enabled && r.targets.iter().any(|t| !t.package.is_empty()))
    {
        for app in argus_core::startup::package_apps().ok()? {
            apps.insert(app.id, app.path);
        }
    }
    for r in rules.iter().filter(|r| r.enabled) {
        for (i, path) in r.paths().enumerate() {
            let path = match r.targets.get(i) {
                Some(t) if !t.package.is_empty() => apps.get(&t.package)?.as_str(),
                _ => path,
            };
            if !valid_path(path)
                || !seen.insert(path.to_lowercase())
                || seen.len() > MAX_PATHS
                || r.protocol > 2
                || r.family > 2
                || r.adapter.is_empty()
                || r.adapter.len() > 128
                || !r
                    .adapter
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() || b"{}-".contains(&b))
            {
                return None;
            }
            buf.push_str(&format!(
                "{}{}{}{}{}\t{}\t{}\n",
                r.protocol,
                r.family,
                r.system_dns as u8,
                r.fallback as u8,
                r.children as u8,
                r.adapter,
                path
            ));
        }
    }
    buf.push_str("END\n");
    (!seen.is_empty()).then(|| buf.into_bytes())
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Error {
    Invalid,
    Missing,
    Integrity,
    Driver,
    Stopped,
    Admin,
}
pub(crate) struct Worker(Child);
impl Drop for Worker {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        // Emergency cleanup if the worker never acknowledged startup.
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}
impl Worker {
    pub(crate) fn stop(mut self) {
        drop(self.0.stdin.take());
        let deadline = Instant::now() + Duration::from_millis(1500);
        while self.running() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    pub(crate) fn running(&mut self) -> bool {
        matches!(self.0.try_wait(), Ok(None))
    }
}
fn verify(path: &Path, hash: &str) -> Result<File, Error> {
    let mut f = OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(path)
        .map_err(|_| Error::Missing)?;
    let mut data = Vec::new();
    (&mut f)
        .take(8 * 1024 * 1024)
        .read_to_end(&mut data)
        .map_err(|_| Error::Integrity)?;
    if data.len() >= 8 * 1024 * 1024
        || !Sha256::digest(data)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
            .eq_ignore_ascii_case(hash)
    {
        return Err(Error::Integrity);
    }
    Ok(f)
}

/// The digest of the separately built companion is pinned at compile time.
/// No PATH search, automatic downloads, service installation or elevation.
pub(crate) fn start(rules: &[Rule]) -> Result<Worker, Error> {
    let request = encode(rules).ok_or(Error::Invalid)?;
    let dir = std::env::current_exe()
        .map_err(|_| Error::Missing)?
        .with_file_name("app-routing");
    let worker = dir.join("ArgusRouting.exe");
    let _binary = verify(
        &worker,
        option_env!("ARGUS_ROUTING_SHA256").ok_or(Error::Missing)?,
    )?;
    let _dll = verify(
        &dir.join("WinDivert.dll"),
        "c1e060ee19444a259b2162f8af0f3fe8c4428a1c6f694dce20de194ac8d7d9a2",
    )?;
    let _sys = verify(
        &dir.join("WinDivert64.sys"),
        "8da085332782708d8767bcace5327a6ec7283c17cfb85e40b03cd2323a90ddc2",
    )?;
    let child = Command::new(worker)
        .current_dir(&dir)
        .arg("--stdio")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(0x08000000)
        .spawn()
        .map_err(|_| Error::Missing)?;
    let mut proc = Worker(child);
    let mut input = proc.0.stdin.take().ok_or(Error::Driver)?;
    let mut output = proc.0.stdout.take().ok_or(Error::Driver)?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut ready = [0; 3];
        if input.write_all(&request).is_ok()
            && output.read_exact(&mut ready).is_ok()
            && &ready == b"OK\n"
        {
            let _ = tx.send(input);
        }
    });
    proc.0.stdin = Some(
        rx.recv_timeout(Duration::from_secs(10))
            .map_err(|_| Error::Driver)?,
    );
    Ok(proc)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn legacy_and_groups() {
        let old: Rule =
            serde_json::from_str(r#"{"exe":"C:\\QQ\\QQ.exe","adapter":"{AE}","enabled":true}"#)
                .unwrap();
        assert_eq!(old.paths().count(), 1);
        let mut group = old.clone();
        group.targets = (0..260)
            .map(|n| Target::file(format!(r"C:\QQ\{n}\app.exe")))
            .collect();
        group.exe = group.targets[0].path.clone();
        group.folder = r"C:\QQ".into();
        let saved: Rule = serde_json::from_slice(&serde_json::to_vec(&group).unwrap()).unwrap();
        assert!(saved.validate(&[old], None).is_ok());
        assert_eq!(
            String::from_utf8(encode(&[saved]).unwrap())
                .unwrap()
                .lines()
                .count(),
            262
        );
        group.targets[2].path = group.exe.to_uppercase();
        assert_eq!(group.validate(&[], None), Err("duplicate"));
        assert!(encode(&[group]).is_none());
    }
    #[test]
    fn rules_are_bounded_and_cannot_inject_control_lines() {
        let mut r = Rule {
            exe: r"C:\Apps\浏览器 1.exe".into(),
            adapter: "{1234-ABC}".into(),
            enabled: true,
            ..Default::default()
        };
        assert!(encode(&[r.clone()]).is_some());
        assert!(encode(&[r.clone(), r.clone()]).is_none());
        r.enabled = false;
        assert!(encode(&[r]).is_none());
        for bad in [
            "foo.exe",
            r"C:\..\bad.exe",
            r"\\host\temp\test.exe",
            "C:\\x\nEND\\f.exe",
            "C:\\x.exe:ads.exe",
            "C:\\\\x.exe",
            "C:\\a.dll",
        ] {
            assert!(!valid_path(bad));
        }
    }
}
