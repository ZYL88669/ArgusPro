//! Transactional IPv4 default-route changes. Validation is pure; Windows is
//! touched only through one-shot elevated children and the embedded script.
use super::{Card, Route, Snapshot};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use windows::Win32::{
    Foundation::{
        CloseHandle, ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_PIPE_CONNECTED,
        ERROR_PIPE_NOT_CONNECTED, GENERIC_READ, GENERIC_WRITE, HANDLE, HLOCAL, LocalFree,
        WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    Security::{
        Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1},
        Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom},
        PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
    },
    Storage::FileSystem::{
        CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_SHARE_NONE,
        OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, SECURITY_ANONYMOUS, SECURITY_SQOS_PRESENT,
        WriteFile,
    },
    System::{
        IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
        Pipes::{
            ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId,
            GetNamedPipeServerProcessId, PIPE_READMODE_MESSAGE, PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_TYPE_MESSAGE, PIPE_WAIT,
        },
        Threading::{
            CreateEventW, GetCurrentProcessId, GetExitCodeProcess, GetProcessId, OpenProcess,
            PROCESS_SYNCHRONIZE, WaitForMultipleObjects, WaitForSingleObject,
        },
    },
    UI::{
        Shell::{SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW},
        WindowsAndMessaging::SW_HIDE,
    },
};
use windows::core::{HSTRING, PCWSTR};

const DESTINATION: &str = "0.0.0.0/0";
const CHILD_ARG: &str = "--arguspro-route-default";
const PIPE_PREFIX: &str = r"\\.\pipe\ArgusPro.Route.";
const PIPE_SDDL: &str = "D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGW;;;OW)";
const MAX_MESSAGE: usize = 64 * 1024;
const HOLD_MS: u32 = 15_000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Interface {
    pub index: u32,
    pub metric: u32,
    pub automatic: bool,
    pub connected: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Plan {
    pub before: Option<Route>,
    pub after: Option<Route>,
    pub card: Option<Card>,
    pub interface: Interface,
    pub new_metric: Metric,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Metric {
    Unchanged,
    Auto,
    Manual(u32),
}

fn route_metric_valid(metric: u16) -> bool {
    metric <= 9999
}

fn metric_changes(metric: Metric, interface: &Interface) -> bool {
    match metric {
        Metric::Unchanged => false,
        Metric::Auto => !interface.automatic,
        Metric::Manual(value) => interface.automatic || interface.metric != value,
    }
}

fn route_changed(plan: &Plan) -> bool {
    plan.before != plan.after
}

fn interface_changed(plan: &Plan) -> bool {
    metric_changes(plan.new_metric, &plan.interface)
}

fn card_matches(card: &Card, route: &Route, interface: &Interface, snapshot: &Snapshot) -> bool {
    card.index == route.index
        && card.index == interface.index
        && card.name == route.alias
        && snapshot.cards.iter().filter(|item| *item == card).count() == 1
        && card.prefix > 0
        && card.prefix <= 32
        && super::unicast(route.gateway)
        && !snapshot.cards.iter().any(|item| item.ip == route.gateway)
        && super::network(route.gateway, card.prefix) == super::network(card.ip, card.prefix)
        && !(card.prefix < 31
            && (route.gateway == super::network(route.gateway, card.prefix)
                || route.gateway == super::end(route.gateway, card.prefix)))
}

fn egress_gateway(gateway: std::net::Ipv4Addr) -> bool {
    gateway.is_unspecified() || super::unicast(gateway)
}

fn snapshot_interface(snapshot: &Snapshot, index: u32) -> Option<&Interface> {
    let mut interfaces = snapshot
        .interfaces
        .iter()
        .filter(|interface| interface.index == index);
    let interface = interfaces.next()?;
    interfaces.next().is_none().then_some(interface)
}

fn usable_in_snapshot(route: &Route, snapshot: &Snapshot) -> bool {
    route.dest == DESTINATION
        && egress_gateway(route.gateway)
        && snapshot_interface(snapshot, route.index).is_some_and(|interface| interface.connected)
}

pub(crate) fn local_connected(snapshot: &Snapshot) -> bool {
    snapshot
        .rows
        .iter()
        .any(|route| usable_in_snapshot(route, snapshot))
}

pub fn check(plan: &Plan, snapshot: &Snapshot) -> Result<(), &'static str> {
    let before = plan.before.as_ref();
    let after = plan.after.as_ref();
    if before.is_none() && after.is_none() {
        return Err("invalid");
    }
    if before.is_some_and(|route| route.dest != DESTINATION)
        || after.is_some_and(|route| route.dest != DESTINATION)
    {
        return Err("invalid");
    }
    if let Metric::Manual(value) = plan.new_metric
        && !(1..=9999).contains(&value)
    {
        return Err("invalid");
    }

    let changed = route_changed(plan);
    let interface_changed = interface_changed(plan);
    if !changed && !interface_changed {
        return Err("invalid");
    }

    let target = after.or(before).ok_or("invalid")?;
    if plan.interface.index != target.index {
        return Err("adapter");
    }
    if snapshot_interface(snapshot, plan.interface.index) != Some(&plan.interface) {
        return Err("stale");
    }

    if let Some(original) = before {
        let matching = snapshot
            .rows
            .iter()
            .filter(|route| route.key() == original.key())
            .collect::<Vec<_>>();
        if matching.len() > 1 {
            return Err("duplicate");
        }
        if matching.first().is_none_or(|route| *route != original) {
            return Err("stale");
        }
    }

    if changed {
        if let Some(original) = before {
            if !original.manual {
                return Err("protected");
            }
            if !route_metric_valid(original.metric) {
                return Err("invalid");
            }
        }
        if let Some(next) = after {
            if !next.manual
                || next.index == 0
                || !route_metric_valid(next.metric)
                || !super::unicast(next.gateway)
            {
                return Err("invalid");
            }
            let needs_card = before.is_none_or(|original| {
                original.index != next.index
                    || original.gateway != next.gateway
                    || original.alias != next.alias
            });
            if needs_card && plan.card.is_none() {
                return Err("adapter");
            }
            if let Some(card) = &plan.card
                && !card_matches(card, next, &plan.interface, snapshot)
            {
                return Err("adapter");
            }
        } else if plan.card.is_some() {
            return Err("invalid");
        }
        if let Some(next) = after
            && snapshot
                .rows
                .iter()
                .any(|route| Some(route) != before && route.key() == next.key())
        {
            return Err("duplicate");
        }
    } else if let Some(card) = &plan.card {
        let current = after.ok_or("invalid")?;
        if !card_matches(card, current, &plan.interface, snapshot) {
            return Err("adapter");
        }
    }

    if changed {
        let was_usable = before.is_some_and(|route| usable_in_snapshot(route, snapshot));
        let another_usable = snapshot
            .rows
            .iter()
            .any(|route| Some(route) != before && usable_in_snapshot(route, snapshot));
        let will_be_usable =
            after.is_some_and(|route| plan.interface.connected && egress_gateway(route.gateway));
        if was_usable && !another_usable && !will_be_usable {
            return Err("protected");
        }
    }
    Ok(())
}

fn interface_is_applied(plan: &Plan, interface: &Interface) -> bool {
    match plan.new_metric {
        Metric::Unchanged => {
            interface.automatic == plan.interface.automatic
                && interface.metric == plan.interface.metric
        }
        Metric::Auto => interface.automatic,
        Metric::Manual(value) => !interface.automatic && interface.metric == value,
    }
}

fn route_is_applied(plan: &Plan, snapshot: &Snapshot) -> bool {
    if plan.before == plan.after {
        return plan.before.as_ref().is_some_and(|route| {
            snapshot
                .rows
                .iter()
                .filter(|item| item.key() == route.key())
                .count()
                == 1
                && snapshot.rows.contains(route)
        });
    }
    match (&plan.before, &plan.after) {
        (_, Some(next)) => {
            let count = snapshot
                .rows
                .iter()
                .filter(|route| route.key() == next.key())
                .count();
            let old_absent = plan.before.as_ref().is_none_or(|original| {
                original.key() == next.key()
                    || !snapshot
                        .rows
                        .iter()
                        .any(|route| route.key() == original.key())
            });
            count == 1 && snapshot.rows.contains(next) && old_absent
        }
        (Some(original), None) => !snapshot
            .rows
            .iter()
            .any(|route| route.key() == original.key()),
        (None, None) => false,
    }
}

pub(crate) fn verify_applied(plan: &Plan, snapshot: &Snapshot) -> bool {
    let interface_ok = !interface_changed(plan)
        || snapshot_interface(snapshot, plan.interface.index)
            .is_some_and(|interface| interface_is_applied(plan, interface));
    let route_ok = !route_changed(plan) || route_is_applied(plan, snapshot);
    interface_ok && route_ok
}

fn route_is_restored(plan: &Plan, snapshot: &Snapshot) -> bool {
    match (&plan.before, &plan.after) {
        (Some(original), _) => {
            let count = snapshot
                .rows
                .iter()
                .filter(|route| route.key() == original.key())
                .count();
            let replacement_absent = plan.after.as_ref().is_none_or(|next| {
                next.key() == original.key()
                    || !snapshot.rows.iter().any(|route| route.key() == next.key())
            });
            count == 1 && snapshot.rows.contains(original) && replacement_absent
        }
        (None, Some(next)) => !snapshot.rows.iter().any(|route| route.key() == next.key()),
        (None, None) => false,
    }
}

pub(crate) fn verify_restored(plan: &Plan, snapshot: &Snapshot) -> bool {
    let interface_ok = !interface_changed(plan)
        || snapshot_interface(snapshot, plan.interface.index).is_some_and(|interface| {
            interface.automatic == plan.interface.automatic
                && interface.metric == plan.interface.metric
        });
    let route_ok = !route_changed(plan) || route_is_restored(plan, snapshot);
    interface_ok && route_ok
}

#[derive(Serialize, Deserialize)]
struct Decision {
    keep: bool,
}

#[derive(Deserialize, Serialize)]
struct Reply {
    ok: bool,
    #[serde(default)]
    connected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Deserialize)]
struct FinishReply {
    result: String,
}

fn map_error(error: Option<&str>) -> &'static str {
    match error.unwrap_or("writeError") {
        "invalid" => "invalid",
        "adapter" => "adapter",
        "stale" => "stale",
        "duplicate" => "duplicate",
        "readError" => "readError",
        "writeError" => "writeError",
        "cancelled" => "cancelled",
        "protected" => "protected",
        "timeout" => "timeout",
        "rollbackError" => "rollbackError",
        _ => "writeError",
    }
}

fn finish_result(result: &str, keep: bool) -> Result<(), &'static str> {
    match result {
        "ok" => Ok(()),
        "timeout" if keep => Err("timeout"),
        "timeout" => Ok(()),
        "rollbackError" => Err("rollbackError"),
        "stale" => Err("stale"),
        "writeError" => Err("writeError"),
        _ => Err(if keep { "writeError" } else { "rollbackError" }),
    }
}

fn script_request(action: &str, plan: &Plan) -> Result<String, &'static str> {
    let encoded = STANDARD.encode(serde_json::to_vec(plan).map_err(|_| "invalid")?);
    Ok(format!(
        "$argusAction='{action}'; $argusPlan=[Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('{encoded}')) | ConvertFrom-Json;"
    ))
}

fn run_default_action(action: &str, plan: &Plan) -> Result<Reply, &'static str> {
    let setup = script_request(action, plan)?;
    let output = super::run_script(&setup).map_err(|_| "writeError")?;
    let reply: Reply = serde_json::from_slice(&output.stdout).map_err(|_| "writeError")?;
    if output.status.success() && reply.ok {
        Ok(reply)
    } else {
        Err(map_error(reply.error.as_deref()))
    }
}

fn perform_rollback(plan: &Plan) -> bool {
    let _ = run_default_action("default-rollback", plan);
    super::read().is_ok_and(|snapshot| verify_restored(plan, &snapshot))
}

struct Owned(HANDLE);

impl Drop for Owned {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

unsafe impl Send for Owned {}

pub struct Guard {
    pipe: Owned,
    process: Owned,
    plan: Plan,
    pub connected: bool,
}

fn wait_process(process: HANDLE, timeout_ms: u32) -> Result<u32, &'static str> {
    if unsafe { WaitForSingleObject(process, timeout_ms) } != WAIT_OBJECT_0 {
        return Err("timeout");
    }
    let mut code = 0;
    unsafe { GetExitCodeProcess(process, &mut code) }.map_err(|_| "writeError")?;
    Ok(code)
}

fn generate_pipe_name() -> Result<String, &'static str> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut random = [0u8; 32];
    unsafe { BCryptGenRandom(None, &mut random, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }
        .ok()
        .map_err(|_| "writeError")?;
    let mut name = String::with_capacity(PIPE_PREFIX.len() + random.len() * 2);
    name.push_str(PIPE_PREFIX);
    for byte in random {
        name.push(HEX[(byte >> 4) as usize] as char);
        name.push(HEX[(byte & 0x0f) as usize] as char);
    }
    Ok(name)
}

struct Descriptor(PSECURITY_DESCRIPTOR);

impl Drop for Descriptor {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            let _ = unsafe { LocalFree(Some(HLOCAL(self.0.0))) };
        }
    }
}

fn create_pipe(pipe_name: &str) -> Result<Owned, &'static str> {
    let sddl = PIPE_SDDL.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
    let mut raw = PSECURITY_DESCRIPTOR::default();
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl.as_ptr()),
            SDDL_REVISION_1,
            &mut raw,
            None,
        )
    }
    .map_err(|_| "writeError")?;
    let descriptor = Descriptor(raw);
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0.0,
        bInheritHandle: false.into(),
    };
    let name = pipe_name.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
    let pipe = unsafe {
        CreateNamedPipeW(
            PCWSTR(name.as_ptr()),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED,
            PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            MAX_MESSAGE as u32,
            MAX_MESSAGE as u32,
            0,
            Some(&attributes),
        )
    };
    if pipe.is_invalid() {
        return Err("writeError");
    }
    Ok(Owned(pipe))
}

fn launch_elevated(pipe_name: &str) -> Result<Owned, &'static str> {
    let executable = HSTRING::from(
        std::env::current_exe()
            .map_err(|_| "writeError")?
            .as_os_str(),
    );
    let parameters = HSTRING::from(format!("{CHILD_ARG} {} {pipe_name}", unsafe {
        GetCurrentProcessId()
    }));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC | SEE_MASK_NOCLOSEPROCESS,
        lpVerb: windows::core::w!("runas"),
        lpFile: PCWSTR(executable.as_ptr()),
        lpParameters: PCWSTR(parameters.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info) }.map_err(|error| {
        if error.code().0 as u32 == 0x800704c7 {
            "cancelled"
        } else {
            "writeError"
        }
    })?;
    if info.hProcess.is_invalid() {
        return Err("writeError");
    }
    Ok(Owned(info.hProcess))
}

fn drain_pending(pipe: HANDLE, overlapped: &OVERLAPPED) {
    unsafe {
        let _ = CancelIoEx(pipe, Some(overlapped));
        let mut transferred = 0;
        let _ = GetOverlappedResult(pipe, overlapped, &mut transferred, true);
    }
}

fn closed_pipe(code: u32) -> bool {
    code == ERROR_BROKEN_PIPE.0 || code == ERROR_PIPE_NOT_CONNECTED.0 || code == ERROR_NO_DATA.0
}

fn win32_code(error: &windows::core::Error) -> u32 {
    error.code().0 as u32 & 0xffff
}

fn accept_child(pipe: &Owned, process: &Owned) -> Result<(), &'static str> {
    let event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
        .map(Owned)
        .map_err(|_| "writeError")?;
    let mut overlapped = OVERLAPPED {
        hEvent: event.0,
        ..Default::default()
    };
    match unsafe { ConnectNamedPipe(pipe.0, Some(&mut overlapped)) } {
        Ok(()) => {}
        Err(error) if error.code() == ERROR_IO_PENDING.to_hresult() => {
            let handles = [event.0, process.0];
            let waited = unsafe { WaitForMultipleObjects(&handles, false, 15_000) };
            if waited != WAIT_OBJECT_0 {
                drain_pending(pipe.0, &overlapped);
                return Err("writeError");
            }
            let mut transferred = 0;
            if unsafe { GetOverlappedResult(pipe.0, &overlapped, &mut transferred, false) }.is_err()
            {
                return Err("writeError");
            }
        }
        Err(error) if error.code() == ERROR_PIPE_CONNECTED.to_hresult() => {}
        Err(_) => return Err("writeError"),
    }
    let child_pid = unsafe { GetProcessId(process.0) };
    let mut client_pid = 0;
    if child_pid == 0
        || unsafe { GetNamedPipeClientProcessId(pipe.0, &mut client_pid) }.is_err()
        || client_pid != child_pid
    {
        return Err("writeError");
    }
    Ok(())
}

enum ReadOutcome {
    Message(Vec<u8>),
    Closed,
    Stopped,
    Timeout,
    Error,
}

fn read_message(pipe: HANDLE, timeout_ms: u32, stop: Option<HANDLE>) -> ReadOutcome {
    let Ok(event) = (unsafe { CreateEventW(None, true, false, PCWSTR::null()) }) else {
        return ReadOutcome::Error;
    };
    let event = Owned(event);
    let mut overlapped = OVERLAPPED {
        hEvent: event.0,
        ..Default::default()
    };
    let mut buffer = vec![0u8; MAX_MESSAGE];
    let mut read = 0;
    if let Err(error) = unsafe {
        ReadFile(
            pipe,
            Some(&mut buffer),
            Some(&mut read),
            Some(&mut overlapped),
        )
    } {
        if error.code() != ERROR_IO_PENDING.to_hresult() {
            return if closed_pipe(win32_code(&error)) {
                ReadOutcome::Closed
            } else {
                ReadOutcome::Error
            };
        }
        let handles = match stop {
            Some(other) => vec![event.0, other],
            None => vec![event.0],
        };
        let waited = unsafe { WaitForMultipleObjects(&handles, false, timeout_ms) };
        if waited != WAIT_OBJECT_0 {
            drain_pending(pipe, &overlapped);
            return if waited == WAIT_TIMEOUT {
                ReadOutcome::Timeout
            } else if stop.is_some() && waited.0 == WAIT_OBJECT_0.0 + 1 {
                ReadOutcome::Stopped
            } else {
                ReadOutcome::Error
            };
        }
        if let Err(error) = unsafe { GetOverlappedResult(pipe, &overlapped, &mut read, false) } {
            return if closed_pipe(win32_code(&error)) {
                ReadOutcome::Closed
            } else {
                ReadOutcome::Error
            };
        }
    }
    if read == 0 {
        ReadOutcome::Closed
    } else {
        buffer.truncate(read as usize);
        ReadOutcome::Message(buffer)
    }
}

fn write_message(pipe: HANDLE, bytes: &[u8], timeout_ms: u32) -> bool {
    let Ok(event) = (unsafe { CreateEventW(None, true, false, PCWSTR::null()) }) else {
        return false;
    };
    let event = Owned(event);
    let mut overlapped = OVERLAPPED {
        hEvent: event.0,
        ..Default::default()
    };
    let mut written = 0;
    if let Err(error) =
        unsafe { WriteFile(pipe, Some(bytes), Some(&mut written), Some(&mut overlapped)) }
    {
        if error.code() != ERROR_IO_PENDING.to_hresult() {
            return false;
        }
        if unsafe { WaitForSingleObject(event.0, timeout_ms) } != WAIT_OBJECT_0 {
            drain_pending(pipe, &overlapped);
            return false;
        }
        if unsafe { GetOverlappedResult(pipe, &overlapped, &mut written, false) }.is_err() {
            return false;
        }
    }
    written as usize == bytes.len()
}

fn send_reply(pipe: HANDLE, reply: &Reply) -> bool {
    let Ok(bytes) = serde_json::to_vec(reply) else {
        return false;
    };
    write_message(pipe, &bytes, 5_000)
}

fn send_finish(pipe: HANDLE, result: &str) -> bool {
    let Ok(bytes) = serde_json::to_vec(&serde_json::json!({ "result": result })) else {
        return false;
    };
    write_message(pipe, &bytes, 5_000)
}

fn fail_begin(pipe: HANDLE, error: &'static str) -> Result<(), &'static str> {
    let _ = send_reply(
        pipe,
        &Reply {
            ok: false,
            connected: false,
            error: Some(error.into()),
        },
    );
    Err(error)
}

fn wait_decision(pipe: HANDLE, parent: HANDLE) -> ReadOutcome {
    read_message(pipe, HOLD_MS, Some(parent))
}

fn finish_rollback(pipe: HANDLE, plan: &Plan, timed_out: bool) -> Result<(), &'static str> {
    if perform_rollback(plan) {
        let _ = send_finish(pipe, if timed_out { "timeout" } else { "ok" });
        if timed_out { Err("timeout") } else { Ok(()) }
    } else {
        let _ = send_finish(pipe, "rollbackError");
        Err("rollbackError")
    }
}

fn finish_keep(pipe: HANDLE, plan: &Plan) -> Result<(), &'static str> {
    if super::read().is_ok_and(|snapshot| verify_applied(plan, &snapshot)) {
        let _ = send_finish(pipe, "ok");
        return Ok(());
    }
    if perform_rollback(plan) {
        let _ = send_finish(pipe, "stale");
        Err("stale")
    } else {
        let _ = send_finish(pipe, "rollbackError");
        Err("rollbackError")
    }
}

fn valid_pipe_name(name: &str) -> bool {
    name.strip_prefix(PIPE_PREFIX).is_some_and(|suffix| {
        suffix.len() == 64 && suffix.bytes().all(|byte| byte.is_ascii_hexdigit())
    })
}

pub(super) fn run_mode(args: &[OsString]) -> i32 {
    if args.len() != 2 {
        return 87;
    }
    let Some(parent_pid) = args[0].to_str().and_then(|value| value.parse::<u32>().ok()) else {
        return 87;
    };
    let Some(pipe_name) = args[1].to_str() else {
        return 87;
    };
    if parent_pid == 0 || !valid_pipe_name(pipe_name) {
        return 87;
    }
    if !argus_core::privilege::is_elevated() {
        return 740;
    }
    match run_child(parent_pid, pipe_name) {
        Ok(()) => 0,
        Err(_) => 1,
    }
}

fn run_child(parent_pid: u32, pipe_name: &str) -> Result<(), &'static str> {
    let name = pipe_name.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
    let raw = unsafe {
        CreateFileW(
            PCWSTR(name.as_ptr()),
            GENERIC_READ.0 | GENERIC_WRITE.0,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            SECURITY_SQOS_PRESENT | SECURITY_ANONYMOUS | FILE_FLAG_OVERLAPPED,
            None,
        )
    }
    .map_err(|_| "writeError")?;
    let pipe = Owned(raw);
    let mut server_pid = 0;
    if unsafe { GetNamedPipeServerProcessId(pipe.0, &mut server_pid) }.is_err()
        || server_pid != parent_pid
    {
        return Err("writeError");
    }
    let parent = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, parent_pid) }
        .map(Owned)
        .map_err(|_| "writeError")?;

    let plan = match read_message(pipe.0, 5_000, Some(parent.0)) {
        ReadOutcome::Message(bytes) => {
            serde_json::from_slice::<Plan>(&bytes).map_err(|_| "invalid")?
        }
        _ => return Err("writeError"),
    };
    let snapshot = match super::read() {
        Ok(snapshot) => snapshot,
        Err(error) => return fail_begin(pipe.0, error),
    };
    if let Err(error) = check(&plan, &snapshot) {
        return fail_begin(pipe.0, error);
    }
    if let Err(error) = run_default_action("default-apply", &plan) {
        if !perform_rollback(&plan) {
            return fail_begin(pipe.0, "rollbackError");
        }
        return fail_begin(pipe.0, error);
    }
    let applied = match super::read() {
        Ok(snapshot) if verify_applied(&plan, &snapshot) => snapshot,
        Ok(_) => {
            if perform_rollback(&plan) {
                return fail_begin(pipe.0, "stale");
            }
            return fail_begin(pipe.0, "rollbackError");
        }
        Err(error) => {
            if perform_rollback(&plan) {
                return fail_begin(pipe.0, error);
            }
            return fail_begin(pipe.0, "rollbackError");
        }
    };
    let connected = local_connected(&applied);
    if !send_reply(
        pipe.0,
        &Reply {
            ok: true,
            connected,
            error: None,
        },
    ) {
        let _ = perform_rollback(&plan);
        return Err("writeError");
    }

    match wait_decision(pipe.0, parent.0) {
        ReadOutcome::Message(bytes) => {
            let keep = serde_json::from_slice::<Decision>(&bytes)
                .map(|decision| decision.keep)
                .unwrap_or(false);
            if keep {
                finish_keep(pipe.0, &plan)
            } else {
                finish_rollback(pipe.0, &plan, false)
            }
        }
        ReadOutcome::Timeout => finish_rollback(pipe.0, &plan, true),
        ReadOutcome::Closed | ReadOutcome::Stopped | ReadOutcome::Error => {
            if perform_rollback(&plan) {
                Ok(())
            } else {
                Err("rollbackError")
            }
        }
    }
}

pub fn begin(plan: &Plan) -> Result<Guard, &'static str> {
    let snapshot = super::read()?;
    check(plan, &snapshot)?;
    let pipe_name = generate_pipe_name()?;
    let pipe = create_pipe(&pipe_name)?;
    let process = launch_elevated(&pipe_name)?;
    if accept_child(&pipe, &process).is_err() {
        drop(pipe);
        let _ = wait_process(process.0, 5_000);
        return Err("writeError");
    }
    let encoded = serde_json::to_vec(plan).map_err(|_| "invalid")?;
    if encoded.len() > MAX_MESSAGE || !write_message(pipe.0, &encoded, 10_000) {
        drop(pipe);
        let _ = wait_process(process.0, HOLD_MS);
        return Err("writeError");
    }
    let reply = match read_message(pipe.0, 30_000, Some(process.0)) {
        ReadOutcome::Message(bytes) => serde_json::from_slice::<Reply>(&bytes).ok(),
        _ => None,
    };
    let Some(reply) = reply else {
        drop(pipe);
        return if wait_process(process.0, HOLD_MS).is_ok() && perform_rollback(plan) {
            Err("writeError")
        } else {
            Err("rollbackError")
        };
    };
    if !reply.ok {
        let error = map_error(reply.error.as_deref());
        drop(pipe);
        let _ = wait_process(process.0, 5_000);
        return Err(error);
    }
    Ok(Guard {
        pipe,
        process,
        plan: plan.clone(),
        connected: reply.connected,
    })
}

impl Guard {
    pub fn finish(self, keep: bool) -> Result<(), &'static str> {
        let Guard {
            pipe,
            process,
            plan,
            ..
        } = self;
        let decision = match serde_json::to_vec(&Decision { keep }) {
            Ok(decision) if decision.len() <= MAX_MESSAGE => decision,
            _ => return Err(if keep { "writeError" } else { "rollbackError" }),
        };
        let sent = write_message(pipe.0, &decision, 5_000);
        let reply = match read_message(pipe.0, 30_000, Some(process.0)) {
            ReadOutcome::Message(bytes) => serde_json::from_slice::<FinishReply>(&bytes).ok(),
            _ => None,
        };
        let Some(reply) = reply else {
            drop(pipe);
            if wait_process(process.0, HOLD_MS).is_err() {
                return Err(if keep { "writeError" } else { "rollbackError" });
            }
            let Ok(snapshot) = super::read() else {
                return Err(if keep { "writeError" } else { "rollbackError" });
            };
            if verify_restored(&plan, &snapshot) {
                return if keep { Err("writeError") } else { Ok(()) };
            }
            if keep && verify_applied(&plan, &snapshot) {
                return Ok(());
            }
            if !keep && perform_rollback(&plan) {
                return Ok(());
            }
            return Err("rollbackError");
        };
        let outcome = finish_result(&reply.result, keep);
        drop(pipe);
        let exit = wait_process(process.0, HOLD_MS);
        if exit.is_err() {
            return Err(if keep { "writeError" } else { "rollbackError" });
        }
        let expected_timeout = !keep && reply.result == "timeout";
        if exit.unwrap() != 0 && !expected_timeout {
            return match outcome {
                Ok(()) => Err(if keep { "writeError" } else { "rollbackError" }),
                Err(error) => Err(error),
            };
        }
        if !sent {
            return match outcome {
                Ok(()) | Err("timeout") if !keep => Ok(()),
                other => other,
            };
        }
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::{Interface, Metric, Plan, check, local_connected, verify_applied, verify_restored};
    use crate::routes::{Card, Route, Snapshot};
    use std::time::{Duration, Instant};
    use windows::Win32::{
        Foundation::{
            ERROR_IO_PENDING, ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE, WAIT_OBJECT_0,
        },
        Storage::FileSystem::{
            CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_NONE, OPEN_EXISTING, SECURITY_ANONYMOUS,
            SECURITY_SQOS_PRESENT,
        },
        System::{
            IO::{GetOverlappedResult, OVERLAPPED},
            Pipes::ConnectNamedPipe,
            Threading::{CreateEventW, WaitForSingleObject},
        },
    };
    use windows::core::PCWSTR;

    fn card(index: u32) -> Card {
        Card {
            index,
            name: format!("Adapter {index}"),
            ip: if index == 11 {
                "192.0.2.8".parse().unwrap()
            } else {
                "198.51.100.8".parse().unwrap()
            },
            prefix: 24,
        }
    }

    fn route(index: u32, gateway: &str) -> Route {
        Route {
            dest: "0.0.0.0/0".into(),
            gateway: gateway.parse().unwrap(),
            index,
            metric: 20,
            keep: true,
            manual: true,
            alias: format!("Adapter {index}"),
        }
    }

    fn interface(index: u32) -> Interface {
        Interface {
            index,
            metric: 25,
            automatic: false,
            connected: true,
        }
    }

    fn base() -> (Snapshot, Route, Card) {
        let adapter = card(11);
        let default = route(11, "192.0.2.1");
        (
            Snapshot {
                cards: vec![adapter.clone()],
                rows: vec![default.clone()],
                interfaces: vec![interface(11)],
            },
            default,
            adapter,
        )
    }

    #[test]
    fn add_edit_delete_and_interface_only() {
        let (mut snapshot, original, adapter) = base();
        let mut added = original.clone();
        added.gateway = "192.0.2.2".parse().unwrap();
        added.metric = 30;
        let add = Plan {
            before: None,
            after: Some(added.clone()),
            card: Some(adapter.clone()),
            interface: interface(11),
            new_metric: Metric::Unchanged,
        };
        assert_eq!(check(&add, &snapshot), Ok(()));

        let mut edited = original.clone();
        edited.metric = 40;
        let edit = Plan {
            before: Some(original.clone()),
            after: Some(edited.clone()),
            card: None,
            interface: interface(11),
            new_metric: Metric::Unchanged,
        };
        assert_eq!(check(&edit, &snapshot), Ok(()));

        let mut other = route(12, "198.51.100.1");
        other.manual = false;
        snapshot.cards.push(card(12));
        snapshot.rows.push(other);
        snapshot.interfaces.push(interface(12));
        let delete = Plan {
            before: Some(original.clone()),
            after: None,
            card: None,
            interface: interface(11),
            new_metric: Metric::Unchanged,
        };
        assert_eq!(check(&delete, &snapshot), Ok(()));

        let interface_only = Plan {
            before: Some(original.clone()),
            after: Some(original),
            card: None,
            interface: interface(11),
            new_metric: Metric::Manual(50),
        };
        assert_eq!(check(&interface_only, &snapshot), Ok(()));
    }

    #[test]
    fn system_routes_are_protected_except_interface_metric() {
        let (mut snapshot, original, adapter) = base();
        snapshot.rows[0].manual = false;
        let system = snapshot.rows[0].clone();
        let mut changed = system.clone();
        changed.metric = 50;
        let edit = Plan {
            before: Some(system.clone()),
            after: Some(changed),
            card: None,
            interface: interface(11),
            new_metric: Metric::Unchanged,
        };
        assert_eq!(check(&edit, &snapshot), Err("protected"));
        let delete = Plan {
            before: Some(system.clone()),
            after: None,
            card: None,
            interface: interface(11),
            new_metric: Metric::Unchanged,
        };
        assert_eq!(check(&delete, &snapshot), Err("protected"));

        let metric = Plan {
            before: Some(system.clone()),
            after: Some(system),
            card: None,
            interface: interface(11),
            new_metric: Metric::Auto,
        };
        assert_eq!(check(&metric, &snapshot), Ok(()));

        snapshot.rows = vec![original.clone()];
        snapshot.interfaces = vec![interface(11)];
        let last = Plan {
            before: Some(original),
            after: None,
            card: None,
            interface: interface(11),
            new_metric: Metric::Unchanged,
        };
        assert_eq!(check(&last, &snapshot), Err("protected"));
        let _ = adapter;
    }

    #[test]
    fn disconnected_interface_does_not_block_route_changes() {
        let (mut snapshot, original, _) = base();
        snapshot.interfaces[0].connected = false;
        let delete = Plan {
            before: Some(original.clone()),
            after: None,
            card: None,
            interface: snapshot.interfaces[0].clone(),
            new_metric: Metric::Unchanged,
        };
        assert_eq!(check(&delete, &snapshot), Ok(()));
        assert!(!local_connected(&snapshot));
    }

    #[test]
    fn rejects_duplicate_stale_adapter_and_invalid_values() {
        let (mut snapshot, original, adapter) = base();
        snapshot.cards.push(adapter.clone());
        let duplicate_card = Plan {
            before: None,
            after: Some(original.clone()),
            card: Some(adapter.clone()),
            interface: interface(11),
            new_metric: Metric::Unchanged,
        };
        assert_eq!(check(&duplicate_card, &snapshot), Err("adapter"));
        snapshot.cards.truncate(1);
        snapshot.interfaces.push(interface(11));
        let duplicate_interface = Plan {
            before: None,
            after: Some(original.clone()),
            card: Some(adapter.clone()),
            interface: interface(11),
            new_metric: Metric::Unchanged,
        };
        assert_eq!(check(&duplicate_interface, &snapshot), Err("stale"));
        snapshot.interfaces.truncate(1);
        let interface_only = Plan {
            before: Some(original.clone()),
            after: Some(original.clone()),
            card: None,
            interface: interface(11),
            new_metric: Metric::Manual(25),
        };
        assert_eq!(check(&interface_only, &snapshot), Err("invalid"));

        let mut duplicate = original.clone();
        duplicate.metric = 99;
        snapshot.rows.push(duplicate);
        let bad_dest = Plan {
            before: None,
            after: Some(Route {
                dest: "198.51.100.0/24".into(),
                ..original.clone()
            }),
            card: Some(adapter.clone()),
            interface: interface(11),
            new_metric: Metric::Unchanged,
        };
        assert_eq!(check(&bad_dest, &snapshot), Err("invalid"));

        snapshot.rows.truncate(1);
        let mut bad = original.clone();
        bad.index = 12;
        bad.alias = "Adapter 12".into();
        let missing_card = Plan {
            before: Some(original.clone()),
            after: Some(bad.clone()),
            card: None,
            interface: {
                let mut target = interface(11);
                target.index = 12;
                target
            },
            new_metric: Metric::Unchanged,
        };
        assert_eq!(check(&missing_card, &snapshot), Err("stale"));

        snapshot.interfaces.push(interface(12));
        assert_eq!(check(&missing_card, &snapshot), Err("adapter"));
        let mut wrong_card = card(12);
        wrong_card.name = "Different".into();
        let adapter_mismatch = Plan {
            card: Some(wrong_card),
            ..missing_card.clone()
        };
        assert_eq!(check(&adapter_mismatch, &snapshot), Err("adapter"));

        let stale = Plan {
            before: Some(Route {
                metric: 21,
                ..original.clone()
            }),
            after: Some(original.clone()),
            card: None,
            interface: interface(11),
            new_metric: Metric::Unchanged,
        };
        assert_eq!(check(&stale, &snapshot), Err("stale"));

        let invalid_metric = Plan {
            before: Some(original.clone()),
            after: Some(original.clone()),
            card: None,
            interface: interface(11),
            new_metric: Metric::Manual(10_000),
        };
        assert_eq!(check(&invalid_metric, &snapshot), Err("invalid"));

        snapshot.rows.push(original.clone());
        let duplicate_add = Plan {
            before: None,
            after: Some(original),
            card: Some(adapter),
            interface: interface(11),
            new_metric: Metric::Unchanged,
        };
        assert_eq!(check(&duplicate_add, &snapshot), Err("duplicate"));
    }

    #[test]
    fn default_metric_bounds_are_zero_through_9999() {
        assert!(super::route_metric_valid(0));
        assert!(super::route_metric_valid(9_999));
        assert!(!super::route_metric_valid(10_000));

        let (mut snapshot, original, _) = base();
        snapshot.interfaces[0].automatic = true;
        for metric in [0, 9_999] {
            let mut route = original.clone();
            route.metric = metric;
            let route_plan = Plan {
                before: Some(original.clone()),
                after: Some(route),
                card: None,
                interface: snapshot.interfaces[0].clone(),
                new_metric: Metric::Unchanged,
            };
            assert_eq!(check(&route_plan, &snapshot), Ok(()));
        }

        for metric in [1, 9_999] {
            let interface_plan = Plan {
                before: Some(original.clone()),
                after: Some(original.clone()),
                card: None,
                interface: snapshot.interfaces[0].clone(),
                new_metric: Metric::Manual(metric),
            };
            assert_eq!(check(&interface_plan, &snapshot), Ok(()));
        }

        let mut oversized_route = original.clone();
        oversized_route.metric = 10_000;
        let invalid_route = Plan {
            before: Some(original.clone()),
            after: Some(oversized_route),
            card: None,
            interface: snapshot.interfaces[0].clone(),
            new_metric: Metric::Unchanged,
        };
        assert_eq!(check(&invalid_route, &snapshot), Err("invalid"));

        for metric in [0, 10_000] {
            let invalid_interface = Plan {
                before: Some(original.clone()),
                after: Some(original.clone()),
                card: None,
                interface: snapshot.interfaces[0].clone(),
                new_metric: Metric::Manual(metric),
            };
            assert_eq!(check(&invalid_interface, &snapshot), Err("invalid"));
        }
    }

    #[test]
    fn automatic_metric_is_not_fabricated() {
        let (mut snapshot, original, adapter) = base();
        snapshot.interfaces[0].automatic = true;
        snapshot.interfaces[0].metric = 7;
        let mut next = original.clone();
        next.gateway = "192.0.2.2".parse().unwrap();
        let plan = Plan {
            before: Some(original.clone()),
            after: Some(next.clone()),
            card: Some(adapter),
            interface: snapshot.interfaces[0].clone(),
            new_metric: Metric::Auto,
        };
        assert_eq!(check(&plan, &snapshot), Ok(()));
        let mut applied = snapshot.clone();
        applied.rows[0] = next;
        applied.interfaces[0].metric = 999;
        assert!(verify_applied(&plan, &applied));
        assert!(!verify_restored(&plan, &applied));
        assert!(verify_restored(&plan, &snapshot));
    }

    #[test]
    fn apply_rollback_and_concurrent_failure_are_exact() {
        let (mut snapshot, original, adapter) = base();
        let mut next = original.clone();
        next.metric = 60;
        let plan = Plan {
            before: Some(original.clone()),
            after: Some(next.clone()),
            card: Some(adapter.clone()),
            interface: interface(11),
            new_metric: Metric::Manual(80),
        };
        assert_eq!(check(&plan, &snapshot), Ok(()));
        let mut applied = snapshot.clone();
        applied.rows[0] = next.clone();
        applied.interfaces[0].metric = 80;
        assert!(verify_applied(&plan, &applied));
        assert!(!verify_restored(&plan, &applied));
        assert!(verify_restored(&plan, &snapshot));

        let mut concurrent_route = applied.clone();
        concurrent_route.rows[0].metric = 61;
        assert!(!verify_applied(&plan, &concurrent_route));
        assert!(!verify_restored(&plan, &concurrent_route));

        let mut concurrent_interface = applied.clone();
        concurrent_interface.interfaces[0].metric = 81;
        assert!(!verify_applied(&plan, &concurrent_interface));
        assert!(!verify_restored(&plan, &concurrent_interface));

        snapshot.rows.clear();
        let added_route = original.clone();
        let add = Plan {
            before: None,
            after: Some(added_route.clone()),
            card: Some(adapter.clone()),
            interface: interface(11),
            new_metric: Metric::Unchanged,
        };
        let mut added = snapshot.clone();
        added.rows.push(added_route);
        assert!(verify_applied(&add, &added));
        assert!(verify_restored(&add, &snapshot));
        assert!(!verify_restored(&add, &applied));
    }

    #[test]
    fn connected_means_a_local_default_egress_only() {
        let (snapshot, _, _) = base();
        assert!(local_connected(&snapshot));
        let mut disconnected = snapshot.clone();
        disconnected.interfaces[0].connected = false;
        assert!(!local_connected(&disconnected));
        let mut no_default = snapshot.clone();
        no_default.rows[0].dest = "198.51.100.0/24".into();
        assert!(!local_connected(&no_default));
    }

    #[test]
    fn unrelated_concurrent_changes_are_preserved() {
        let (snapshot, original, _) = base();
        let mut next = original.clone();
        next.metric = 60;
        let route_only = Plan {
            before: Some(original.clone()),
            after: Some(next.clone()),
            card: None,
            interface: interface(11),
            new_metric: Metric::Unchanged,
        };
        let mut applied = snapshot.clone();
        applied.rows[0] = next;
        applied.interfaces[0].metric = 70;
        assert!(verify_applied(&route_only, &applied));
        assert!(!verify_restored(&route_only, &applied));
        applied.rows[0] = original.clone();
        assert!(verify_restored(&route_only, &applied));

        let interface_only = Plan {
            before: Some(original),
            after: snapshot.rows.first().cloned(),
            card: None,
            interface: interface(11),
            new_metric: Metric::Manual(80),
        };
        let mut applied = snapshot.clone();
        applied.interfaces[0].metric = 80;
        applied.rows[0].metric = 90;
        assert!(verify_applied(&interface_only, &applied));
        assert!(!verify_restored(&interface_only, &applied));
        applied.interfaces[0].metric = 25;
        assert!(verify_restored(&interface_only, &applied));
    }

    #[test]
    fn finish_results_map_timeout_and_rollback() {
        assert_eq!(super::finish_result("ok", true), Ok(()));
        assert_eq!(super::finish_result("timeout", true), Err("timeout"));
        assert_eq!(super::finish_result("timeout", false), Ok(()));
        assert_eq!(
            super::finish_result("rollbackError", true),
            Err("rollbackError")
        );
        assert_eq!(
            super::finish_result("rollbackError", false),
            Err("rollbackError")
        );
        assert_eq!(super::finish_result("stale", true), Err("stale"));
        assert_eq!(
            super::finish_result("unexpected", false),
            Err("rollbackError")
        );
    }

    #[test]
    fn guard_is_send() {
        fn assert_send<T: Send>() {}
        assert_send::<super::Guard>();
    }

    #[test]
    fn pipe_messages_round_trip_and_short_timeout_expires() {
        let name = super::generate_pipe_name().unwrap();
        let server = super::create_pipe(&name).unwrap();
        let client = std::thread::spawn(move || {
            let name = name.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
            let handle = unsafe {
                CreateFileW(
                    PCWSTR(name.as_ptr()),
                    GENERIC_READ.0 | GENERIC_WRITE.0,
                    FILE_SHARE_NONE,
                    None,
                    OPEN_EXISTING,
                    SECURITY_SQOS_PRESENT | SECURITY_ANONYMOUS | FILE_FLAG_OVERLAPPED,
                    None,
                )
            }
            .expect("connect test pipe");
            super::Owned(handle)
        })
        .join()
        .expect("client thread");

        let event = super::Owned(
            unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.expect("connect event"),
        );
        let mut overlapped = OVERLAPPED {
            hEvent: event.0,
            ..Default::default()
        };
        match unsafe { ConnectNamedPipe(server.0, Some(&mut overlapped)) } {
            Ok(()) => {}
            Err(error) if error.code() == ERROR_PIPE_CONNECTED.to_hresult() => {}
            Err(error) if error.code() == ERROR_IO_PENDING.to_hresult() => {
                if unsafe { WaitForSingleObject(event.0, 5_000) } != WAIT_OBJECT_0 {
                    super::drain_pending(server.0, &overlapped);
                    panic!("test pipe connect timed out");
                }
                let mut transferred = 0;
                unsafe { GetOverlappedResult(server.0, &overlapped, &mut transferred, false) }
                    .expect("complete test pipe connect");
            }
            Err(error) => panic!("connect test pipe: {error:?}"),
        }

        let started = Instant::now();
        assert!(matches!(
            super::read_message(server.0, 40, None),
            super::ReadOutcome::Timeout
        ));
        assert!(started.elapsed() < Duration::from_secs(2));

        assert!(super::write_message(client.0, b"request", 1_000));
        assert!(matches!(
            super::read_message(server.0, 1_000, None),
            super::ReadOutcome::Message(message) if message.as_slice() == &b"request"[..]
        ));
        assert!(super::write_message(server.0, b"reply", 1_000));
        assert!(matches!(
            super::read_message(client.0, 1_000, None),
            super::ReadOutcome::Message(message) if message.as_slice() == &b"reply"[..]
        ));

        drop(client);
        assert!(matches!(
            super::read_message(server.0, 1_000, None),
            super::ReadOutcome::Closed
        ));
    }
}
