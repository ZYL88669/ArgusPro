//! ArgusPro IPv4 routes. Only typed, revalidated requests reach the privileged child.
pub mod defaults;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::{
    io::Write,
    net::Ipv4Addr as Ip,
    os::windows::process::CommandExt,
    process::{Command, Stdio},
};
const SCRIPT: &str = include_str!("routes.ps1");
const POWERSHELL_COMMAND: &str = r#"$ErrorActionPreference='Stop'; [Console]::InputEncoding=[Text.UTF8Encoding]::new($false); & ([ScriptBlock]::Create([Console]::In.ReadToEnd())); exit $LASTEXITCODE"#;
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Card {
    pub index: u32,
    pub name: String,
    pub ip: Ip,
    pub prefix: u8,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Route {
    pub dest: String,
    pub gateway: Ip,
    pub index: u32,
    pub metric: u16,
    pub keep: bool,
    pub manual: bool,
    pub alias: String,
}
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Snapshot {
    pub cards: Vec<Card>,
    pub rows: Vec<Route>,
    #[serde(default)]
    pub interfaces: Vec<defaults::Interface>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Change {
    pub before: Option<Route>,
    pub after: Option<Route>,
    pub card: Option<Card>,
    pub same_key: bool,
}
pub fn mask(p: u8) -> Ip {
    Ip::from(u32::MAX.checked_shl(32 - p.min(32) as u32).unwrap_or(0))
}
pub fn network(a: Ip, p: u8) -> Ip {
    Ip::from(u32::from(a) & u32::from(mask(p)))
}
pub fn end(a: Ip, p: u8) -> Ip {
    Ip::from(u32::from(a) | !u32::from(mask(p)))
}
pub fn parse(s: &str) -> Option<(Ip, u8)> {
    let (ip, p) = s.trim().split_once('/').unwrap_or((s.trim(), "32"));
    Some((ip.parse().ok()?, p.parse::<u8>().ok().filter(|v| *v <= 32)?))
}
fn unicast(a: Ip) -> bool {
    !matches!(a.octets()[0], 0 | 127 | 224..=255)
}
impl Route {
    pub fn key(&self) -> String {
        format!("{}|{}|{}", self.dest, self.index, self.gateway)
    }
    pub fn custom(&self) -> bool {
        self.manual
            && self.index > 0
            && unicast(self.gateway)
            && parse(&self.dest).is_some_and(|(a, p)| {
                p > 0 && unicast(a) && network(a, p) == a && format!("{a}/{p}") == self.dest
            })
    }
    pub fn special(&self) -> bool {
        parse(&self.dest).is_some_and(|(a, _)| a.is_multicast() || a.is_broadcast())
    }
    pub fn description(&self) -> String {
        format!(
            "{}  →  {}  ·  {}  ·  {}",
            self.dest, self.gateway, self.alias, self.metric
        )
    }
}
impl Snapshot {
    pub fn broadcast(&self, r: &Route) -> bool {
        parse(&r.dest).is_some_and(|(a, p)| {
            p == 32
                && self
                    .cards
                    .iter()
                    .any(|c| c.prefix < 31 && end(c.ip, c.prefix) == a)
        })
    }
    pub fn editable(&self, r: &Route) -> bool {
        r.custom()
            && !self.broadcast(r)
            && !self.cards.iter().any(|c| {
                r.dest == format!("{}/32", c.ip)
                    || r.dest == format!("{}/{}", network(c.ip, c.prefix), c.prefix)
            })
    }
    pub fn overlaps(&self, r: &Route, before: Option<&Route>) -> bool {
        self.rows.iter().any(|x|Some(x)!=before&&matches!((parse(&x.dest),parse(&r.dest)),(Some((a,p)),Some((d,q))) if p>0&&network(a,p.min(q))==network(d,p.min(q))))
    }
}
impl Change {
    pub fn new(before: Option<Route>, after: Option<Route>, card: Option<Card>) -> Self {
        let same_key = before
            .as_ref()
            .zip(after.as_ref())
            .is_some_and(|(a, b)| a.key() == b.key());
        Self {
            before,
            after,
            card,
            same_key,
        }
    }
    pub fn check(&self, s: &Snapshot) -> Result<(), &'static str> {
        if self.before.is_none() && self.after.is_none() {
            return Err("invalid");
        }
        if let Some(old) = &self.before
            && (!s.editable(old) || !s.rows.contains(old))
        {
            return Err("stale");
        }
        if let Some(r) = &self.after {
            if !s.editable(r) || !(1..=9999).contains(&r.metric) {
                return Err("invalid");
            }
            let c = self.card.as_ref().ok_or("adapter")?;
            let g = r.gateway;
            if !s.cards.contains(c)
                || r.index != c.index
                || r.alias != c.name
                || c.prefix == 0
                || c.prefix > 32
                || s.cards.iter().any(|v| v.ip == g)
                || network(g, c.prefix) != network(c.ip, c.prefix)
                || (c.prefix < 31 && (g == network(g, c.prefix) || g == end(g, c.prefix)))
            {
                return Err("adapter");
            }
            if s.rows
                .iter()
                .any(|x| x.dest == r.dest && Some(x) != self.before.as_ref())
            {
                return Err("duplicate");
            }
        }
        Ok(())
    }
    pub fn observed(&self, s: &Snapshot) -> bool {
        self.after.as_ref().is_none_or(|r| s.rows.contains(r))
            && self
                .before
                .as_ref()
                .is_none_or(|r| self.same_key || !s.rows.iter().any(|x| x.key() == r.key()))
    }
}
pub(super) fn run_script(setup: &str) -> Result<std::process::Output, &'static str> {
    let mut path = std::path::PathBuf::from(std::env::var_os("SystemRoot").ok_or("readError")?);
    path.push(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let mut child = Command::new(path)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            POWERSHELL_COMMAND,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(0x08000000)
        .spawn()
        .map_err(|_| "readError")?;
    if let Some(mut input) = child.stdin.take() {
        let script = format!("{setup}\n{SCRIPT}");
        if input.write_all(script.as_bytes()).is_err() {
            let _ = child.kill();
            let _ = child.wait();
            return Err("readError");
        }
    }
    child.wait_with_output().map_err(|_| "readError")
}
fn invoke(change: Option<&Change>) -> Result<Vec<u8>, &'static str> {
    let setup = match change {
        None => "$argusAction='snapshot';".to_string(),
        Some(c) => format!(
            "$argusAction='change'; $change=[Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('{}')) | ConvertFrom-Json;",
            STANDARD.encode(serde_json::to_vec(c).map_err(|_| "invalid")?)
        ),
    };
    let out = run_script(&setup)?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        Err(if change.is_none() {
            "readError"
        } else {
            "writeError"
        })
    }
}
pub fn read() -> Result<Snapshot, &'static str> {
    serde_json::from_slice(&invoke(None)?).map_err(|_| "readError")
}
fn apply(encoded: &str) -> Result<(), &'static str> {
    let bytes = STANDARD.decode(encoded).map_err(|_| "invalid")?;
    let req: Change = serde_json::from_slice(&bytes).map_err(|_| "invalid")?;
    let req = Change::new(req.before, req.after, req.card);
    req.check(&read()?)?;
    if req.before == req.after {
        return Ok(());
    }
    invoke(Some(&req))?;
    if req.observed(&read()?) {
        Ok(())
    } else {
        Err("writeError")
    }
}
pub fn run_mode() -> Option<i32> {
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    match args.first().and_then(|value| value.to_str())? {
        "--arguspro-route-change" => Some(
            match args.get(1).and_then(|value| value.to_str()).map(apply) {
                Some(Ok(())) => 0,
                Some(Err("stale" | "duplicate" | "adapter" | "invalid")) => 2,
                Some(Err(_)) | None => 1,
            },
        ),
        "--arguspro-route-default" => Some(defaults::run_mode(&args[1..])),
        _ => None,
    }
}
pub fn elevate(req: &Change) -> Result<(), &'static str> {
    use windows::{
        Win32::{
            Foundation::{CloseHandle, WAIT_OBJECT_0},
            System::Threading::{GetExitCodeProcess, WaitForSingleObject},
            UI::Shell::{
                SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
            },
        },
        core::{HSTRING, PCWSTR, w},
    };
    let exe = HSTRING::from(
        std::env::current_exe()
            .map_err(|_| "writeError")?
            .as_os_str(),
    );
    let encoded = STANDARD.encode(serde_json::to_vec(req).map_err(|_| "invalid")?);
    let args = HSTRING::from(format!("--arguspro-route-change {encoded}"));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(exe.as_ptr()),
        lpParameters: PCWSTR(args.as_ptr()),
        nShow: 1,
        ..Default::default()
    };
    // Both wide strings stay alive until ShellExecuteExW returns. Own the child handle once.
    unsafe {
        ShellExecuteExW(&mut info).map_err(|e| {
            if e.code().0 as u32 == 0x800704c7 {
                "cancelled"
            } else {
                "writeError"
            }
        })?;
        let handle = info.hProcess;
        if handle.is_invalid() {
            return Err("writeError");
        }
        let mut code = 1;
        let done = WaitForSingleObject(handle, u32::MAX) == WAIT_OBJECT_0
            && GetExitCodeProcess(handle, &mut code).is_ok();
        let _ = CloseHandle(handle);
        match (done, code) {
            (true, 0) => Ok(()),
            (true, 2) => Err("stale"),
            _ => Err("writeError"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> (Snapshot, Route, Card) {
        let card = Card {
            ip: "192.0.2.8".parse().unwrap(),
            index: 11,
            name: "Test".into(),
            prefix: 24,
        };
        let route = Route {
            dest: "198.51.100.0/24".into(),
            gateway: "192.0.2.1".parse().unwrap(),
            index: 11,
            alias: card.name.clone(),
            manual: true,
            keep: true,
            metric: 1,
        };
        (
            Snapshot {
                cards: vec![card.clone()],
                rows: vec![],
                interfaces: vec![defaults::Interface {
                    index: 11,
                    metric: 25,
                    automatic: true,
                    connected: true,
                }],
            },
            route,
            card,
        )
    }
    #[test]
    fn cidr() {
        let ip = "198.51.100.15".parse().unwrap();
        assert_eq!(network(ip, 24).to_string(), "198.51.100.0");
        assert_eq!(end(ip, 24).to_string(), "198.51.100.255");
        assert_eq!(end(ip, 32), ip);
        assert_eq!(mask(0).to_string(), "0.0.0.0");
        assert_eq!(parse("198.51.100.15"), Some((ip, 32)));
        assert!(parse("127.0.0.1/33").is_none());
        assert!(parse("1.2.3.4/24;echo").is_none());
    }
    #[test]
    fn protected_destinations() {
        let (s, mut r, c) = fixture();
        for t in [
            "0.0.0.0/0",
            "127.0.0.1/32",
            "224.0.0.0/4",
            "255.255.255.255/32",
            "192.0.2.0/24",
            "192.0.2.8/32",
            "192.0.2.255/32",
            "198.51.100.1/24",
            "198.51.100.0/33",
        ] {
            r.dest = t.into();
            assert!(!s.editable(&r));
            assert!(
                Change::new(None, Some(r.clone()), Some(c.clone()))
                    .check(&s)
                    .is_err()
            );
        }
    }
    #[test]
    fn adapter_and_gateway_checked() {
        let (s, mut r, mut c) = fixture();
        for t in [
            "192.0.2.8",
            "192.0.2.0",
            "192.0.2.255",
            "203.0.113.1",
            "0.0.0.0",
        ] {
            r.gateway = t.parse().unwrap();
            assert!(
                Change::new(None, Some(r.clone()), Some(c.clone()))
                    .check(&s)
                    .is_err()
            );
        }
        r.gateway = "192.0.2.1".parse().unwrap();
        c.name = "changed".into();
        assert!(Change::new(None, Some(r), Some(c)).check(&s).is_err());
    }
    #[test]
    fn lifecycle_and_stale_rows() {
        let (mut s, r, c) = fixture();
        let add = Change::new(None, Some(r.clone()), Some(c.clone()));
        assert!(add.check(&s).is_ok());
        assert!(!add.observed(&s));
        s.rows.push(r.clone());
        assert!(add.observed(&s));
        assert_eq!(add.check(&s), Err("duplicate"));
        let mut new = r.clone();
        new.metric = 7;
        new.keep = false;
        let edit = Change::new(Some(r.clone()), Some(new.clone()), Some(c));
        assert!(edit.same_key);
        assert!(edit.check(&s).is_ok());
        assert!(!edit.observed(&s));
        s.rows[0] = new.clone();
        assert!(edit.observed(&s));
        assert_eq!(edit.check(&s), Err("stale"));
        let del = Change::new(Some(new), None, None);
        assert!(del.check(&s).is_ok());
        assert!(!del.observed(&s));
        s.rows.clear();
        assert!(del.observed(&s));
    }
    #[test]
    fn no_system_removal_or_empty_write() {
        let (mut s, mut r, _) = fixture();
        r.manual = false;
        s.rows.push(r.clone());
        assert!(Change::new(Some(r), None, None).check(&s).is_err());
        assert!(Change::new(None, None, None).check(&s).is_err());
    }
    #[test]
    fn overlap_without_default() {
        let (mut s, mut r, _) = fixture();
        s.rows.push(r.clone());
        r.dest = "198.51.100.1/32".into();
        assert!(s.overlaps(&r, None));
        s.rows[0].dest = "0.0.0.0/0".into();
        assert!(!s.overlaps(&r, None));
    }
}
