use crate::routes::{
    self, Card, Route, Snapshot,
    defaults::{Interface, Metric, Plan},
};
use std::{
    collections::{HashMap, HashSet},
    net::Ipv4Addr,
};

pub(super) const DESTINATION: &str = "0.0.0.0/0";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Role {
    #[default]
    None,
    Preferred,
    PreferredTied,
    Tied,
    Disconnected,
    Unknown,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Analysis {
    roles: HashMap<String, Role>,
    totals: HashMap<String, Option<u64>>,
    interfaces: HashMap<u32, Interface>,
    pub preferred: Option<Route>,
    pub preferred_tied: bool,
    pub lowest_total: Option<u64>,
    pub uncertain: bool,
}

fn is_default(route: &Route) -> bool {
    route.dest == DESTINATION
}

fn unicast(address: Ipv4Addr) -> bool {
    !matches!(address.octets()[0], 0 | 127 | 224..=255) && !address.is_unspecified()
}

fn total_for(
    route: &Route,
    interfaces: &HashMap<u32, Interface>,
    unknown: &HashSet<u32>,
) -> Option<u64> {
    if !is_default(route) {
        return Some(u64::from(route.metric));
    }
    if unknown.contains(&route.index) {
        return None;
    }
    interfaces
        .get(&route.index)
        .map(|interface| u64::from(route.metric) + u64::from(interface.metric))
}

impl Analysis {
    pub(super) fn compute(
        snapshot: &Snapshot,
        unknown: &HashSet<u32>,
        previous: Option<&Route>,
    ) -> Self {
        let interfaces = snapshot
            .interfaces
            .iter()
            .cloned()
            .map(|interface| (interface.index, interface))
            .collect::<HashMap<_, _>>();
        let mut analysis = Self {
            interfaces,
            ..Self::default()
        };
        let mut incomplete = false;
        let mut connected = Vec::new();
        for route in &snapshot.rows {
            let total = total_for(route, &analysis.interfaces, unknown);
            analysis.totals.insert(route.key(), total);
            if !is_default(route) {
                continue;
            }
            let Some(interface) = analysis.interfaces.get(&route.index) else {
                analysis.roles.insert(route.key(), Role::Unknown);
                incomplete = true;
                continue;
            };
            if !interface.connected {
                analysis.roles.insert(route.key(), Role::Disconnected);
                continue;
            }
            let Some(total) = total else {
                analysis.roles.insert(route.key(), Role::Unknown);
                incomplete = true;
                continue;
            };
            connected.push((route.clone(), total));
        }
        analysis.uncertain = incomplete;
        if incomplete || connected.is_empty() {
            return analysis;
        }
        let minimum = connected
            .iter()
            .map(|(_, total)| *total)
            .min()
            .unwrap_or_default();
        analysis.lowest_total = Some(minimum);
        let lowest = connected
            .iter()
            .filter(|(_, total)| *total == minimum)
            .map(|(route, _)| route)
            .collect::<Vec<_>>();
        if lowest.len() == 1 {
            analysis.preferred = Some(lowest[0].clone());
            analysis.roles.insert(lowest[0].key(), Role::Preferred);
        } else {
            analysis.preferred_tied = true;
            let retained = previous.and_then(|previous| {
                lowest
                    .iter()
                    .find(|route| route.key() == previous.key())
                    .copied()
            });
            for route in lowest {
                let role = if retained.is_some_and(|kept| kept.key() == route.key()) {
                    Role::PreferredTied
                } else {
                    Role::Tied
                };
                analysis.roles.insert(route.key(), role);
            }
            analysis.preferred = retained.cloned();
        }
        analysis
    }

    pub(super) fn role(&self, route: &Route) -> Role {
        self.roles.get(&route.key()).copied().unwrap_or_default()
    }

    pub(super) fn total(&self, route: &Route) -> Option<u64> {
        self.totals.get(&route.key()).copied().flatten()
    }

    pub(super) fn interface(&self, index: u32) -> Option<&Interface> {
        self.interfaces.get(&index)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InterfaceMode {
    Auto,
    Manual,
}

#[derive(Clone, Debug)]
pub(super) struct Draft {
    pub original: Option<Route>,
    pub card: Option<Card>,
    pub gateway: String,
    pub route_metric: String,
    pub interface_mode: InterfaceMode,
    pub interface_metric: String,
    pub keep: bool,
    pub note: String,
}

fn parse_metric(text: &str, min: u32, max: u32) -> Option<u32> {
    let raw = text.trim();
    if raw.is_empty() || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    raw.parse::<u32>()
        .ok()
        .filter(|value| (min..=max).contains(value))
}

fn find_interface(snapshot: &Snapshot, index: u32) -> Result<&Interface, &'static str> {
    snapshot
        .interfaces
        .iter()
        .find(|interface| interface.index == index)
        .ok_or("metricUnknown")
}

fn validate_gateway(snapshot: &Snapshot, card: &Card, raw: &str) -> Result<Ipv4Addr, &'static str> {
    if raw.is_empty() {
        return Err("gatewayEmpty");
    }
    let gateway = raw.parse::<Ipv4Addr>().map_err(|_| "gatewayInvalid")?;
    if card.prefix == 0 || card.prefix > 32 {
        return Err("adapter");
    }
    if !unicast(gateway) || snapshot.cards.iter().any(|item| item.ip == gateway) {
        return Err("gatewayInvalid");
    }
    if routes::network(gateway, card.prefix) != routes::network(card.ip, card.prefix) {
        return Err("gatewaySubnet");
    }
    if card.prefix < 31
        && (gateway == routes::network(gateway, card.prefix)
            || gateway == routes::end(gateway, card.prefix))
    {
        return Err("gatewayEndpoint");
    }
    Ok(gateway)
}

impl Draft {
    pub(super) fn plan(
        &self,
        snapshot: &Snapshot,
        unknown: &HashSet<u32>,
    ) -> Result<Plan, &'static str> {
        if let Some(original) = &self.original {
            if !is_default(original) {
                return Err("invalid");
            }
            if !snapshot.rows.contains(original) {
                return Err("stale");
            }
            if !original.manual {
                return Err("protected");
            }
        }
        let card = self.card.as_ref().ok_or("adapter")?;
        if !snapshot.cards.contains(card) {
            return Err("adapter");
        }
        let interface = find_interface(snapshot, card.index)?.clone();
        let gateway = validate_gateway(snapshot, card, self.gateway.trim())?;
        if snapshot.rows.iter().any(|route| {
            is_default(route)
                && Some(route) != self.original.as_ref()
                && route.index == card.index
                && route.gateway == gateway
        }) {
            return Err("duplicate");
        }
        let route_metric = parse_metric(&self.route_metric, 0, 9999).ok_or("metricRange")?;
        if self.note.trim().chars().count() > 60 {
            return Err("noteTooLong");
        }
        let new_metric = match self.interface_mode {
            InterfaceMode::Auto if interface.automatic => Metric::Unchanged,
            InterfaceMode::Auto => Metric::Auto,
            InterfaceMode::Manual => {
                let value =
                    parse_metric(&self.interface_metric, 1, 9999).ok_or("interfaceMetricRange")?;
                if !interface.automatic
                    && !unknown.contains(&interface.index)
                    && interface.metric == value
                {
                    Metric::Unchanged
                } else {
                    Metric::Manual(value)
                }
            }
        };
        let after = Route {
            dest: DESTINATION.into(),
            gateway,
            index: card.index,
            metric: route_metric as u16,
            keep: self.keep,
            manual: true,
            alias: card.name.clone(),
        };
        Ok(Plan {
            before: self.original.clone(),
            after: Some(after),
            card: Some(card.clone()),
            interface,
            new_metric,
        })
    }
}

pub(super) fn adjust_metric_plan(
    snapshot: &Snapshot,
    route: &Route,
    mode: InterfaceMode,
    manual: &str,
    unknown: &HashSet<u32>,
) -> Result<Plan, &'static str> {
    if !is_default(route) {
        return Err("invalid");
    }
    if !snapshot.rows.contains(route) {
        return Err("stale");
    }
    let interface = find_interface(snapshot, route.index)?.clone();
    let new_metric = match mode {
        InterfaceMode::Auto => {
            if interface.automatic {
                return Err("alreadyAuto");
            }
            Metric::Auto
        }
        InterfaceMode::Manual => {
            let value = parse_metric(manual, 1, 9999).ok_or("interfaceMetricRange")?;
            if !interface.automatic
                && !unknown.contains(&interface.index)
                && interface.metric == value
            {
                return Err("unchanged");
            }
            Metric::Manual(value)
        }
    };
    Ok(Plan {
        before: Some(route.clone()),
        after: Some(route.clone()),
        card: None,
        interface,
        new_metric,
    })
}

pub(super) fn preferred_plan(
    snapshot: &Snapshot,
    target: &Route,
    unknown: &HashSet<u32>,
) -> Result<Plan, &'static str> {
    if !is_default(target) {
        return Err("invalid");
    }
    if !snapshot.rows.contains(target) {
        return Err("stale");
    }
    let interface = find_interface(snapshot, target.index)?.clone();
    if !interface.connected {
        return Err("notConnected");
    }
    if unknown.contains(&interface.index) {
        return Err("metricUnknown");
    }
    let analysis = Analysis::compute(snapshot, unknown, None);
    if analysis.preferred.as_ref() == Some(target) && analysis.role(target) == Role::Preferred {
        return Err("alreadyPreferred");
    }
    let mut other_minimum = None;
    for route in snapshot
        .rows
        .iter()
        .filter(|route| is_default(route) && *route != target)
    {
        let other_interface = find_interface(snapshot, route.index)?;
        if route.index == target.index {
            if other_interface.connected && route.metric <= target.metric {
                return Err("sameNic");
            }
            continue;
        }
        if !other_interface.connected {
            continue;
        }
        if unknown.contains(&other_interface.index) {
            return Err("metricUnknown");
        }
        let total = u64::from(route.metric) + u64::from(other_interface.metric);
        other_minimum = Some(other_minimum.map_or(total, |current: u64| current.min(total)));
    }
    let target_total = u64::from(target.metric) + u64::from(interface.metric);
    let new_metric = match other_minimum {
        Some(minimum) if target_total >= minimum => {
            let needed = minimum as i64 - 1 - i64::from(target.metric);
            if !(1..=9999).contains(&needed) {
                return Err("cannotReach");
            }
            Metric::Manual(needed as u32)
        }
        _ => Metric::Unchanged,
    };
    Ok(Plan {
        before: Some(target.clone()),
        after: Some(target.clone()),
        card: None,
        interface,
        new_metric,
    })
}

fn usable(route: &Route, snapshot: &Snapshot) -> bool {
    is_default(route)
        && (route.gateway.is_unspecified() || unicast(route.gateway))
        && snapshot
            .interfaces
            .iter()
            .any(|interface| interface.index == route.index && interface.connected)
}

pub(super) fn delete_plan(snapshot: &Snapshot, target: &Route) -> Result<Plan, &'static str> {
    if !is_default(target) {
        return Err("invalid");
    }
    if !snapshot.rows.contains(target) {
        return Err("stale");
    }
    if !target.manual {
        return Err("protected");
    }
    if snapshot
        .rows
        .iter()
        .filter(|route| is_default(route))
        .count()
        <= 1
    {
        return Err("lastDefault");
    }
    if usable(target, snapshot)
        && !snapshot
            .rows
            .iter()
            .any(|route| route != target && usable(route, snapshot))
    {
        return Err("lastDefault");
    }
    let interface = find_interface(snapshot, target.index)?.clone();
    Ok(Plan {
        before: Some(target.clone()),
        after: None,
        card: None,
        interface,
        new_metric: Metric::Unchanged,
    })
}

#[derive(Clone, Debug)]
pub(super) struct Preview {
    pub snapshot: Snapshot,
    pub unknown: HashSet<u32>,
}

pub(super) fn preview(snapshot: &Snapshot, unknown: &HashSet<u32>, plan: &Plan) -> Preview {
    let mut snapshot = snapshot.clone();
    let mut unknown = unknown.clone();
    if plan.before != plan.after {
        match (&plan.before, &plan.after) {
            (Some(before), Some(after)) => {
                if let Some(index) = snapshot.rows.iter().position(|route| route == before) {
                    snapshot.rows[index] = after.clone();
                } else {
                    snapshot.rows.push(after.clone());
                }
            }
            (Some(before), None) => {
                snapshot.rows.retain(|route| route != before);
            }
            (None, Some(after)) => snapshot.rows.push(after.clone()),
            (None, None) => {}
        }
    }
    if let Some(interface) = snapshot
        .interfaces
        .iter_mut()
        .find(|interface| interface.index == plan.interface.index)
    {
        match plan.new_metric {
            Metric::Unchanged => {}
            Metric::Auto => {
                interface.automatic = true;
                if !plan.interface.automatic {
                    unknown.insert(interface.index);
                }
            }
            Metric::Manual(value) => {
                interface.automatic = false;
                interface.metric = value;
                unknown.remove(&interface.index);
            }
        }
    }
    Preview { snapshot, unknown }
}

#[cfg(test)]
mod tests {
    use super::{
        Analysis, DESTINATION, Draft, InterfaceMode, Role, adjust_metric_plan, delete_plan,
        preferred_plan, preview,
    };
    use crate::routes::{
        Card, Route, Snapshot,
        defaults::{Interface, Metric},
    };
    use std::collections::HashSet;

    fn card(index: u32) -> Card {
        Card {
            index,
            name: format!("Adapter {index}"),
            prefix: 24,
            ip: format!("192.0.{index}.10").parse().unwrap(),
        }
    }

    fn default(index: u32, metric: u16) -> Route {
        Route {
            dest: DESTINATION.into(),
            gateway: format!("192.0.{index}.1").parse().unwrap(),
            index,
            metric,
            keep: true,
            manual: true,
            alias: format!("Adapter {index}"),
        }
    }

    fn interface(index: u32, metric: u32, connected: bool) -> Interface {
        Interface {
            index,
            metric,
            automatic: false,
            connected,
        }
    }

    fn snapshot() -> Snapshot {
        Snapshot {
            cards: vec![card(1), card(2), card(3)],
            rows: vec![default(1, 5), default(2, 5), default(3, 50)],
            interfaces: vec![
                interface(1, 25, true),
                interface(2, 25, true),
                interface(3, 1, false),
            ],
        }
    }

    #[test]
    fn preferred_uses_only_connected_totals_and_marks_ties() {
        let snapshot = snapshot();
        let analysis = Analysis::compute(&snapshot, &HashSet::new(), None);
        assert_eq!(analysis.lowest_total, Some(30));
        assert!(analysis.preferred.is_none());
        assert_eq!(analysis.role(&snapshot.rows[0]), Role::Tied);
        assert_eq!(analysis.role(&snapshot.rows[1]), Role::Tied);
        assert_eq!(analysis.role(&snapshot.rows[2]), Role::Disconnected);

        let retained = Analysis::compute(&snapshot, &HashSet::new(), Some(&snapshot.rows[1]));
        assert_eq!(retained.preferred.as_ref(), Some(&snapshot.rows[1]));
        assert_eq!(retained.role(&snapshot.rows[1]), Role::PreferredTied);
        assert_eq!(retained.role(&snapshot.rows[0]), Role::Tied);
    }

    #[test]
    fn unique_connected_minimum_is_preferred_and_disconnected_lowest_is_ignored() {
        let mut snapshot = snapshot();
        snapshot.rows[0].metric = 1;
        snapshot.rows[1].metric = 5;
        snapshot.rows[2].metric = 1;
        let analysis = Analysis::compute(&snapshot, &HashSet::new(), None);
        assert_eq!(analysis.lowest_total, Some(26));
        assert_eq!(analysis.preferred.as_ref(), Some(&snapshot.rows[0]));
        assert_eq!(analysis.role(&snapshot.rows[0]), Role::Preferred);
        assert_eq!(analysis.role(&snapshot.rows[2]), Role::Disconnected);
        assert_eq!(
            preferred_plan(&snapshot, &snapshot.rows[0], &HashSet::new()).unwrap_err(),
            "alreadyPreferred"
        );
    }

    #[test]
    fn unknown_metric_never_becomes_a_preferred_route() {
        let snapshot = snapshot();
        let unknown = HashSet::from([1]);
        let analysis = Analysis::compute(&snapshot, &unknown, None);
        assert!(analysis.preferred.is_none());
        assert_eq!(analysis.lowest_total, None);
        assert_eq!(analysis.role(&snapshot.rows[0]), Role::Unknown);
        assert_eq!(analysis.total(&snapshot.rows[0]), None);
    }

    #[test]
    fn address_validation_rejects_bad_gateways_and_duplicates() {
        let snapshot = snapshot();
        let base = Draft {
            original: None,
            card: Some(card(1)),
            gateway: "192.0.1.1".into(),
            route_metric: "20".into(),
            interface_mode: InterfaceMode::Manual,
            interface_metric: "25".into(),
            keep: true,
            note: String::new(),
        };
        assert_eq!(
            base.plan(&snapshot, &HashSet::new()).unwrap_err(),
            "duplicate"
        );
        let mut invalid = base;
        invalid.gateway = "127.0.0.1".into();
        assert_eq!(
            invalid.plan(&snapshot, &HashSet::new()).unwrap_err(),
            "gatewayInvalid"
        );
        invalid.gateway = "192.0.2.1".into();
        assert_eq!(
            invalid.plan(&snapshot, &HashSet::new()).unwrap_err(),
            "gatewaySubnet"
        );
        invalid.gateway = "192.0.1.0".into();
        assert_eq!(
            invalid.plan(&snapshot, &HashSet::new()).unwrap_err(),
            "gatewayEndpoint"
        );
        invalid.gateway = "192.0.1.2".into();
        invalid.route_metric = "0".into();
        assert!(invalid.plan(&snapshot, &HashSet::new()).is_ok());
        invalid.route_metric = "10000".into();
        assert_eq!(
            invalid.plan(&snapshot, &HashSet::new()).unwrap_err(),
            "metricRange"
        );
    }

    #[test]
    fn automatic_preview_keeps_the_new_metric_unknown() {
        let snapshot = snapshot();
        let route = snapshot.rows[0].clone();
        let plan = adjust_metric_plan(&snapshot, &route, InterfaceMode::Auto, "", &HashSet::new())
            .unwrap();
        let preview = preview(&snapshot, &HashSet::new(), &plan);
        assert!(preview.unknown.contains(&1));
        let analysis = Analysis::compute(&preview.snapshot, &preview.unknown, None);
        assert_eq!(analysis.total(&route), None);
    }

    #[test]
    fn preferred_plan_lowers_the_interface_below_other_connected_routes() {
        let mut snapshot = snapshot();
        snapshot.rows[0].metric = 10;
        snapshot.rows[1].metric = 5;
        snapshot.interfaces[1].metric = 7;
        let plan = preferred_plan(&snapshot, &snapshot.rows[0], &HashSet::new()).unwrap();
        assert_eq!(plan.new_metric, Metric::Manual(1));
        assert_eq!(plan.before, plan.after);
        assert!(plan.card.is_none());

        snapshot.rows[0].metric = 1;
        snapshot.interfaces[1].metric = 1;
        snapshot.rows[1].metric = 1;
        let impossible = preferred_plan(&snapshot, &snapshot.rows[0], &HashSet::new()).unwrap_err();
        assert_eq!(impossible, "cannotReach");

        snapshot.rows[1].index = 1;
        snapshot.rows[1].gateway = "192.0.1.2".parse().unwrap();
        snapshot.rows[1].metric = 1;
        assert_eq!(
            preferred_plan(&snapshot, &snapshot.rows[0], &HashSet::new()).unwrap_err(),
            "sameNic"
        );
    }

    #[test]
    fn preferred_plan_refuses_an_unknown_connected_metric() {
        let snapshot = snapshot();
        let unknown = HashSet::from([2]);
        assert_eq!(
            preferred_plan(&snapshot, &snapshot.rows[0], &unknown).unwrap_err(),
            "metricUnknown"
        );
    }

    #[test]
    fn delete_refuses_protected_and_last_usable_defaults() {
        let mut snapshot = snapshot();
        snapshot.rows[1].manual = false;
        assert_eq!(
            delete_plan(&snapshot, &snapshot.rows[1]).unwrap_err(),
            "protected"
        );
        snapshot.rows[1].manual = true;
        snapshot.rows.truncate(1);
        assert_eq!(
            delete_plan(&snapshot, &snapshot.rows[0]).unwrap_err(),
            "lastDefault"
        );
    }

    #[test]
    fn add_plan_uses_the_selected_card_and_keeps_unchanged_metrics() {
        let mut snapshot = snapshot();
        snapshot.rows.clear();
        snapshot.interfaces[0].automatic = true;
        let draft = Draft {
            original: None,
            card: Some(card(1)),
            gateway: "192.0.1.2".into(),
            route_metric: "10".into(),
            interface_mode: InterfaceMode::Auto,
            interface_metric: String::new(),
            keep: true,
            note: "Office".into(),
        };
        let plan = draft.plan(&snapshot, &HashSet::new()).unwrap();
        assert_eq!(plan.card.as_ref().map(|card| card.index), Some(1));
        assert_eq!(plan.new_metric, Metric::Unchanged);
        assert_eq!(plan.after.unwrap().dest, DESTINATION);
    }

    #[test]
    fn plan_selects_the_exact_card_for_a_second_subnet_on_the_same_interface() {
        let mut snapshot = snapshot();
        snapshot.rows.clear();
        let second = Card {
            index: 1,
            name: "Adapter 1".into(),
            prefix: 24,
            ip: "192.0.2.10".parse().unwrap(),
        };
        snapshot.cards.push(second.clone());
        let draft = Draft {
            original: None,
            card: Some(second.clone()),
            gateway: "192.0.2.2".into(),
            route_metric: "10".into(),
            interface_mode: InterfaceMode::Manual,
            interface_metric: "25".into(),
            keep: true,
            note: String::new(),
        };
        let plan = draft.plan(&snapshot, &HashSet::new()).unwrap();
        assert_eq!(plan.card, Some(second));
    }

    #[test]
    fn plan_rejects_a_disappeared_selected_card_without_falling_back_by_index() {
        let mut snapshot = snapshot();
        snapshot.rows.clear();
        let selected = Card {
            index: 1,
            name: "Adapter 1".into(),
            prefix: 24,
            ip: "192.0.1.20".parse().unwrap(),
        };
        snapshot.cards.push(selected.clone());
        let draft = Draft {
            original: None,
            card: Some(selected),
            gateway: "192.0.1.2".into(),
            route_metric: "10".into(),
            interface_mode: InterfaceMode::Manual,
            interface_metric: "25".into(),
            keep: true,
            note: String::new(),
        };
        snapshot.cards.pop();
        assert_eq!(
            draft.plan(&snapshot, &HashSet::new()).unwrap_err(),
            "adapter"
        );
    }
}
