//! Stable native signatures and scheduling for automatic route updates.
use std::{
    ffi::c_void,
    net::Ipv4Addr,
    ptr,
    time::{Duration, Instant},
};
use windows::Win32::{
    NetworkManagement::{
        IpHelper::{
            FreeMibTable, GetIpForwardTable2, GetIpInterfaceTable, GetUnicastIpAddressTable,
            MIB_IPFORWARD_ROW2, MIB_IPFORWARD_TABLE2, MIB_IPINTERFACE_ROW, MIB_IPINTERFACE_TABLE,
            MIB_UNICASTIPADDRESS_ROW, MIB_UNICASTIPADDRESS_TABLE,
        },
        Ndis::NET_LUID_LH,
    },
    Networking::WinSock::{AF_INET, SOCKADDR_INET},
};

const CALIBRATION_INTERVAL: Duration = Duration::from_secs(60);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(60);

struct MibTable<T>(*mut T);

impl<T> MibTable<T> {
    fn new(ptr: *mut T) -> Option<Self> {
        (!ptr.is_null()).then_some(Self(ptr))
    }
}

impl<T> Drop for MibTable<T> {
    fn drop(&mut self) {
        unsafe { FreeMibTable(self.0.cast::<c_void>()) };
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct RouteStamp {
    destination: Ipv4Addr,
    prefix_length: u8,
    gateway: Ipv4Addr,
    interface_index: u32,
    metric: u32,
    protocol: i32,
    origin: i32,
    loopback: bool,
    autoconfigure_address: bool,
    immortal: bool,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct InterfaceStamp {
    luid: u64,
    interface_index: u32,
    metric: u32,
    connected: bool,
    automatic_metric: bool,
    managed_addresses: bool,
    disable_default_routes: bool,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct AddressStamp {
    luid: u64,
    interface_index: u32,
    address: Ipv4Addr,
    prefix_length: u8,
    prefix_origin: i32,
    suffix_origin: i32,
    dad_state: i32,
    skip_as_source: bool,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct Signature {
    routes: Vec<RouteStamp>,
    interfaces: Vec<InterfaceStamp>,
    addresses: Vec<AddressStamp>,
}

impl Signature {
    fn normalize(&mut self) {
        self.routes.sort_unstable();
        self.routes.dedup();
        self.interfaces.sort_unstable();
        self.interfaces.dedup();
        self.addresses.sort_unstable();
        self.addresses.dedup();
    }
}

fn ipv4(sockaddr: &SOCKADDR_INET) -> Result<Ipv4Addr, ()> {
    if unsafe { sockaddr.si_family } != AF_INET {
        return Err(());
    }
    let raw = unsafe { sockaddr.Ipv4.sin_addr.S_un.S_addr };
    Ok(Ipv4Addr::from(raw.to_ne_bytes()))
}

fn luid(luid: &NET_LUID_LH) -> u64 {
    unsafe { luid.Value }
}

fn route_stamp(row: &MIB_IPFORWARD_ROW2) -> Result<RouteStamp, ()> {
    Ok(RouteStamp {
        destination: ipv4(&row.DestinationPrefix.Prefix)?,
        prefix_length: row.DestinationPrefix.PrefixLength,
        gateway: ipv4(&row.NextHop)?,
        interface_index: row.InterfaceIndex,
        metric: row.Metric,
        protocol: row.Protocol.0,
        origin: row.Origin.0,
        loopback: row.Loopback != 0,
        autoconfigure_address: row.AutoconfigureAddress != 0,
        immortal: row.Immortal != 0,
    })
}

fn interface_stamp(row: &MIB_IPINTERFACE_ROW) -> Option<InterfaceStamp> {
    (row.Family == AF_INET).then(|| InterfaceStamp {
        luid: luid(&row.InterfaceLuid),
        interface_index: row.InterfaceIndex,
        metric: row.Metric,
        connected: row.Connected != 0,
        automatic_metric: row.UseAutomaticMetric != 0,
        managed_addresses: row.ManagedAddressConfigurationSupported != 0,
        disable_default_routes: row.DisableDefaultRoutes != 0,
    })
}

fn address_stamp(row: &MIB_UNICASTIPADDRESS_ROW) -> Result<AddressStamp, ()> {
    Ok(AddressStamp {
        luid: luid(&row.InterfaceLuid),
        interface_index: row.InterfaceIndex,
        address: ipv4(&row.Address)?,
        prefix_length: row.OnLinkPrefixLength,
        prefix_origin: row.PrefixOrigin.0,
        suffix_origin: row.SuffixOrigin.0,
        dad_state: row.DadState.0,
        skip_as_source: row.SkipAsSource != 0,
    })
}

fn routes() -> Result<Vec<RouteStamp>, ()> {
    let mut raw: *mut MIB_IPFORWARD_TABLE2 = ptr::null_mut();
    if unsafe { GetIpForwardTable2(AF_INET, &mut raw) }.is_err() {
        return Err(());
    }
    let _owned = MibTable::new(raw).ok_or(())?;
    let count = unsafe { (*raw).NumEntries as usize };
    let rows = unsafe {
        std::slice::from_raw_parts(
            ptr::addr_of!((*raw).Table).cast::<MIB_IPFORWARD_ROW2>(),
            count,
        )
    };
    rows.iter().map(route_stamp).collect()
}

fn interfaces() -> Result<Vec<InterfaceStamp>, ()> {
    let mut raw: *mut MIB_IPINTERFACE_TABLE = ptr::null_mut();
    if unsafe { GetIpInterfaceTable(AF_INET, &mut raw) }.is_err() {
        return Err(());
    }
    let _owned = MibTable::new(raw).ok_or(())?;
    let count = unsafe { (*raw).NumEntries as usize };
    let rows = unsafe {
        std::slice::from_raw_parts(
            ptr::addr_of!((*raw).Table).cast::<MIB_IPINTERFACE_ROW>(),
            count,
        )
    };
    Ok(rows.iter().filter_map(interface_stamp).collect())
}

fn addresses() -> Result<Vec<AddressStamp>, ()> {
    let mut raw: *mut MIB_UNICASTIPADDRESS_TABLE = ptr::null_mut();
    if unsafe { GetUnicastIpAddressTable(AF_INET, &mut raw) }.is_err() {
        return Err(());
    }
    let _owned = MibTable::new(raw).ok_or(())?;
    let count = unsafe { (*raw).NumEntries as usize };
    let rows = unsafe {
        std::slice::from_raw_parts(
            ptr::addr_of!((*raw).Table).cast::<MIB_UNICASTIPADDRESS_ROW>(),
            count,
        )
    };
    rows.iter().map(address_stamp).collect()
}

pub(super) fn read_signature() -> Result<Signature, ()> {
    let mut signature = Signature {
        routes: routes()?,
        interfaces: interfaces()?,
        addresses: addresses()?,
    };
    signature.normalize();
    Ok(signature)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Action {
    None,
    Changed,
    Calibration,
}

#[derive(Default)]
pub(super) struct PollState {
    baseline: Option<Signature>,
    calibrated_at: Option<Instant>,
    retry_at: Option<Instant>,
    failures: u32,
    in_flight: bool,
}

fn retry_delay(failures: u32) -> Duration {
    match failures {
        0 | 1 => Duration::from_secs(4),
        2 => Duration::from_secs(8),
        3 => Duration::from_secs(16),
        4 => Duration::from_secs(32),
        _ => MAX_RETRY_DELAY,
    }
}

impl PollState {
    pub(super) fn reset(&mut self) {
        self.baseline = None;
        self.calibrated_at = None;
        self.retry_at = None;
        self.failures = 0;
    }

    pub(super) fn begin(&mut self, now: Instant) -> bool {
        if self.in_flight || self.retry_at.is_some_and(|retry| now < retry) {
            return false;
        }
        self.in_flight = true;
        true
    }

    pub(super) fn finish(
        &mut self,
        now: Instant,
        result: Result<Signature, ()>,
        ready: bool,
    ) -> Action {
        self.in_flight = false;
        if !ready {
            return Action::None;
        }
        let signature = match result {
            Ok(signature) => signature,
            Err(()) => {
                self.failures = self.failures.saturating_add(1);
                self.retry_at = Some(now + retry_delay(self.failures));
                return Action::Calibration;
            }
        };
        self.failures = 0;
        self.retry_at = None;
        if self.baseline.as_ref() == Some(&signature) {
            if self
                .calibrated_at
                .is_none_or(|at| now.saturating_duration_since(at) >= CALIBRATION_INTERVAL)
            {
                self.calibrated_at = Some(now);
                return Action::Calibration;
            }
            return Action::None;
        }
        let initialized = self.baseline.is_none();
        self.baseline = Some(signature);
        self.calibrated_at = Some(now);
        if initialized {
            Action::None
        } else {
            Action::Changed
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Action, AddressStamp, InterfaceStamp, PollState, RouteStamp, Signature};
    use std::{
        net::Ipv4Addr,
        time::{Duration, Instant},
    };

    fn sample(metric: u32, connected: bool, address: Ipv4Addr) -> Signature {
        Signature {
            routes: vec![RouteStamp {
                destination: Ipv4Addr::new(0, 0, 0, 0),
                prefix_length: 0,
                gateway: Ipv4Addr::new(192, 0, 2, 1),
                interface_index: 7,
                metric,
                protocol: 3,
                origin: 0,
                loopback: false,
                autoconfigure_address: false,
                immortal: false,
            }],
            interfaces: vec![InterfaceStamp {
                luid: 7,
                interface_index: 7,
                metric: 25,
                connected,
                automatic_metric: true,
                managed_addresses: true,
                disable_default_routes: false,
            }],
            addresses: vec![AddressStamp {
                luid: 7,
                interface_index: 7,
                address,
                prefix_length: 24,
                prefix_origin: 1,
                suffix_origin: 2,
                dad_state: 4,
                skip_as_source: false,
            }],
        }
    }

    #[test]
    fn first_read_seeds_baseline_and_same_state_calibrates_every_sixty_seconds() {
        let start = Instant::now();
        let stable = sample(10, true, Ipv4Addr::new(192, 0, 2, 8));
        let mut poll = PollState::default();

        assert!(poll.begin(start));
        assert_eq!(poll.finish(start, Ok(stable.clone()), true), Action::None);

        let before_due = start + Duration::from_secs(59);
        assert!(poll.begin(before_due));
        assert_eq!(
            poll.finish(before_due, Ok(stable.clone()), true),
            Action::None
        );

        let due = start + Duration::from_secs(60);
        assert!(poll.begin(due));
        assert_eq!(poll.finish(due, Ok(stable), true), Action::Calibration);
    }

    #[test]
    fn steady_signature_sampled_every_second_calibrates_once_at_one_minute() {
        let start = Instant::now();
        let stable = sample(10, true, Ipv4Addr::new(192, 0, 2, 8));
        let mut poll = PollState::default();
        let mut calibrations = 0;

        assert!(poll.begin(start));
        assert_eq!(poll.finish(start, Ok(stable.clone()), true), Action::None);

        for second in 1..=60 {
            let now = start + Duration::from_secs(second);
            assert!(poll.begin(now));
            let action = poll.finish(now, Ok(stable.clone()), true);
            if second == 60 {
                assert_eq!(action, Action::Calibration);
                calibrations += 1;
            } else {
                assert_eq!(action, Action::None);
            }
        }
        assert_eq!(calibrations, 1);
    }

    #[test]
    fn changed_route_interface_or_address_requests_a_refresh() {
        let start = Instant::now();
        let original = sample(10, true, Ipv4Addr::new(192, 0, 2, 8));
        let mut poll = PollState::default();
        poll.begin(start);
        poll.finish(start, Ok(original.clone()), true);

        for (offset, changed) in [
            (1, sample(11, true, Ipv4Addr::new(192, 0, 2, 8))),
            (2, sample(10, false, Ipv4Addr::new(192, 0, 2, 8))),
            (3, sample(10, true, Ipv4Addr::new(192, 0, 2, 9))),
        ] {
            let now = start + Duration::from_secs(offset);
            assert!(poll.begin(now));
            assert_eq!(poll.finish(now, Ok(changed), true), Action::Changed);
        }
    }

    #[test]
    fn not_ready_results_do_not_consume_a_change_and_only_one_read_runs() {
        let start = Instant::now();
        let original = sample(10, true, Ipv4Addr::new(192, 0, 2, 8));
        let changed = sample(10, true, Ipv4Addr::new(192, 0, 2, 9));
        let mut poll = PollState::default();
        poll.begin(start);
        poll.finish(start, Ok(original), true);

        let first = start + Duration::from_secs(2);
        assert!(poll.begin(first));
        assert!(!poll.begin(first));
        assert_eq!(poll.finish(first, Ok(changed.clone()), false), Action::None);

        let later = first + Duration::from_secs(2);
        assert!(poll.begin(later));
        assert_eq!(poll.finish(later, Ok(changed), true), Action::Changed);
    }

    #[test]
    fn read_failures_fall_back_on_backoff_and_success_resets_the_delay() {
        let start = Instant::now();
        let mut poll = PollState::default();
        assert!(poll.begin(start));
        assert_eq!(poll.finish(start, Err(()), true), Action::Calibration);
        assert!(!poll.begin(start + Duration::from_secs(3)));
        assert!(poll.begin(start + Duration::from_secs(4)));
        assert_eq!(
            poll.finish(start + Duration::from_secs(4), Err(()), true),
            Action::Calibration
        );
        assert!(!poll.begin(start + Duration::from_secs(11)));
        assert!(poll.begin(start + Duration::from_secs(12)));

        let healthy = sample(10, true, Ipv4Addr::new(192, 0, 2, 8));
        assert_eq!(
            poll.finish(start + Duration::from_secs(12), Ok(healthy), true),
            Action::None
        );
        assert!(poll.begin(start + Duration::from_secs(14)));
        assert_eq!(
            poll.finish(start + Duration::from_secs(14), Err(()), true),
            Action::Calibration
        );
        assert!(!poll.begin(start + Duration::from_secs(17)));
        assert!(poll.begin(start + Duration::from_secs(18)));
    }

    #[test]
    fn leaving_the_page_resets_history_without_allowing_an_overlapping_read() {
        let start = Instant::now();
        let original = sample(10, true, Ipv4Addr::new(192, 0, 2, 8));
        let changed = sample(11, true, Ipv4Addr::new(192, 0, 2, 8));
        let mut poll = PollState::default();
        poll.begin(start);
        poll.finish(start, Ok(original), true);

        let pending = start + Duration::from_secs(2);
        assert!(poll.begin(pending));
        poll.reset();
        assert!(!poll.begin(pending + Duration::from_secs(2)));
        assert_eq!(
            poll.finish(pending + Duration::from_secs(2), Ok(changed.clone()), false),
            Action::None
        );

        let entered = pending + Duration::from_secs(4);
        assert!(poll.begin(entered));
        assert_eq!(poll.finish(entered, Ok(changed), true), Action::None);
    }

    #[test]
    fn signature_order_is_irrelevant_and_duplicates_are_removed() {
        let mut first = sample(10, true, Ipv4Addr::new(192, 0, 2, 8));
        let second = sample(20, false, Ipv4Addr::new(192, 0, 2, 9));
        first.routes.push(second.routes[0]);
        first.routes.push(second.routes[0]);
        first.interfaces.push(second.interfaces[0]);
        first.addresses.push(second.addresses[0]);
        let mut reordered = first.clone();
        reordered.routes.reverse();
        reordered.interfaces.reverse();
        reordered.addresses.reverse();

        first.normalize();
        reordered.normalize();
        assert_eq!(first, reordered);
        assert_eq!(first.routes.len(), 2);
        assert_eq!(first.interfaces.len(), 2);
        assert_eq!(first.addresses.len(), 2);
    }
}
