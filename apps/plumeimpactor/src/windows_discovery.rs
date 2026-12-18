//! Windows uses the local Apple mux as the discovery authority. Never scan an IP
//! range, create a pairing record, or change wireless settings here.
use idevice::usbmuxd::{Connection, UsbmuxdDevice};
use plume_utils::Device;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Probe {
    #[default]
    Idle,
    Checking,
    Answered,
    Failed,
}

/// An explicit selection authorizes only this generation, not a mutable slot.
#[derive(Clone, Debug)]
pub(crate) struct RouteLease {
    current: std::sync::Arc<std::sync::atomic::AtomicU64>,
    value: u64,
}

impl RouteLease {
    pub fn valid(&self) -> bool {
        self.current.load(std::sync::atomic::Ordering::Acquire) == self.value
    }
}

#[derive(Default)]
pub(crate) struct Recovery {
    authority: std::sync::Arc<std::sync::atomic::AtomicU64>,
    preferred_udid: Option<String>,
    needs_choice: bool,
    epoch: u64,
    pub online: Option<bool>,
    pub probe: Probe,
}

fn raw(device: &Device) -> Option<&UsbmuxdDevice> {
    device.usbmuxd_device.as_ref()
}

pub(crate) fn is_usb(device: &Device) -> bool {
    raw(device).is_some_and(|d| d.connection_type == Connection::Usb)
}

pub(crate) fn is_network(device: &Device) -> bool {
    raw(device).is_some_and(|d| matches!(&d.connection_type, Connection::Network(_)))
}

fn matches_route(left: &UsbmuxdDevice, right: &UsbmuxdDevice) -> bool {
    left.device_id == right.device_id
        && left.udid == right.udid
        && left.connection_type == right.connection_type
}

fn same_route(left: &Device, right: &Device) -> bool {
    raw(left)
        .zip(raw(right))
        .is_some_and(|(a, b)| matches_route(a, b))
}

#[derive(Default)]
struct Retry(u8);

impl Retry {
    fn failed(&mut self) -> Duration {
        let seconds = (1u64 << self.0).min(30);
        self.0 = self.0.saturating_add(1).min(5);
        Duration::from_secs(seconds)
    }

    fn healthy(&mut self) -> Duration {
        self.0 = 0;
        Duration::from_secs(5)
    }
}

fn supported_routes(mut routes: Vec<UsbmuxdDevice>) -> Vec<UsbmuxdDevice> {
    let mut ids = HashSet::new();
    let mut duplicates = HashSet::new();
    for route in &routes {
        if !ids.insert(route.device_id) {
            duplicates.insert(route.device_id);
        }
    }
    routes.retain(|route| {
        !duplicates.contains(&route.device_id)
            && !route.udid.trim().is_empty()
            && matches!(
                &route.connection_type,
                Connection::Usb | Connection::Network(_)
            )
    });
    routes.sort_by_key(|r| r.device_id);
    routes
}

impl Recovery {
    pub fn lease(&self) -> RouteLease {
        RouteLease {
            current: self.authority.clone(),
            value: self.authority.load(std::sync::atomic::Ordering::Acquire),
        }
    }
    fn retire_authority(&mut self) {
        self.authority
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        self.invalidate();
    }
    fn invalidate(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.probe = Probe::Idle;
    }

    pub fn remember(&mut self, device: &Device) {
        self.preferred_udid = Some(device.udid.clone());
        self.needs_choice = false;
        self.retire_authority();
    }

    pub fn apply(
        &mut self,
        online: bool,
        available: &[Device],
        selected: Option<&Device>,
    ) -> (Option<Device>, HashMap<String, Device>) {
        self.online = Some(online);
        let mut preferred = HashMap::<String, Device>::new();
        if !online {
            self.retire_authority();
            return (None, preferred);
        }
        // USB first for the existing per-device daemon map. Removing either
        // handle cannot erase another live transport for the same identity.
        for device in available {
            let slot = preferred
                .entry(device.udid.clone())
                .or_insert_with(|| device.clone());
            if is_usb(device) && !is_usb(slot) {
                *slot = device.clone();
            }
        }
        if self.preferred_udid.is_none() {
            if preferred.len() > 1 {
                self.needs_choice = true;
            } else if !self.needs_choice {
                self.preferred_udid = preferred.keys().next().cloned();
            }
        }
        let current = self.preferred_udid.as_ref().and_then(|id| {
            selected
                .filter(|old| &old.udid == id)
                .and_then(|old| available.iter().find(|new| same_route(old, new)))
                .or_else(|| preferred.get(id))
                .cloned()
        });
        // Unplugging an unrelated phone must not revoke a long-running package operation.
        // The wireless probe still restarts on every changed inventory.
        if selected
            .zip(current.as_ref())
            .is_some_and(|(old, new)| same_route(old, new))
        {
            self.invalidate();
        } else {
            self.retire_authority();
        }
        (current, preferred)
    }

    pub fn can_probe(&self, selected: &Device, available: &[Device]) -> bool {
        self.online == Some(true)
            && self.preferred_udid.as_ref() == Some(&selected.udid)
            && is_network(selected)
            && available.iter().any(|d| same_route(selected, d))
            && !available
                .iter()
                .any(|d| d.udid == selected.udid && is_usb(d))
    }

    pub fn begin(&mut self, selected: &Device, available: &[Device]) -> Option<u64> {
        if self.probe == Probe::Checking || !self.can_probe(selected, available) {
            return None;
        }
        self.invalidate();
        self.probe = Probe::Checking;
        Some(self.epoch)
    }

    pub fn finish(&mut self, epoch: u64, matches: bool) {
        if self.epoch == epoch && self.probe == Probe::Checking {
            self.probe = if matches {
                Probe::Answered
            } else {
                Probe::Failed
            };
        }
    }
}

#[cfg(windows)]
pub(crate) async fn run(tx: iced::futures::channel::mpsc::UnboundedSender<crate::screen::Message>) {
    use crate::screen::Message;
    use futures::{StreamExt, stream};
    use idevice::usbmuxd::UsbmuxdConnection;
    use tokio::time::{sleep, timeout};

    let mut previous: Vec<Device> = Vec::new();
    let mut was_online = None;
    let mut retry = Retry::default();
    while !tx.is_closed() {
        // This is a fixed localhost mux, not an address from a device/setting.
        let listed = timeout(Duration::from_secs(4), async {
            UsbmuxdConnection::default().await?.get_devices().await
        })
        .await;
        let (online, routes, delay) = match listed {
            Ok(Ok(list)) if list.len() <= plume_utils::windows_route::MAX_RECORDS => {
                (true, supported_routes(list), retry.healthy())
            }
            _ => (false, Vec::new(), retry.failed()),
        };
        let same = was_online == Some(online)
            && routes.len() == previous.len()
            && routes
                .iter()
                .zip(&previous)
                .all(|(a, b)| raw(b).is_some_and(|old| matches_route(a, old)));
        if !same {
            let cached = &previous;
            let mut fresh: Vec<_> = stream::iter(routes.into_iter().map(|route| async move {
                if let Some(device) = cached
                    .iter()
                    .find(|dev| raw(dev).is_some_and(|old| matches_route(old, &route)))
                {
                    return device.clone();
                }
                // The picker needs a name, not the complete device properties.
                let read = plume_utils::windows_route::read_property(
                    &route,
                    plume_utils::windows_route::Property::Name,
                );
                let name = timeout(Duration::from_secs(2), read)
                    .await
                    .ok()
                    .flatten()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "Apple device".into());
                Device {
                    name,
                    udid: route.udid.clone(),
                    device_id: route.device_id,
                    usbmuxd_device: Some(route),
                    is_mac: false,
                }
            }))
            .buffer_unordered(4)
            .collect()
            .await;
            fresh.sort_by_key(|d| d.device_id);
            previous = fresh;
            was_online = Some(online);
            if tx
                .unbounded_send(Message::WindowsSnapshot(online, previous.clone()))
                .is_err()
            {
                return;
            }
        }
        sleep(delay).await;
    }
}

fn matching_reply(expected: &str, observed: Option<&str>) -> bool {
    !expected.is_empty() && observed == Some(expected)
}

#[cfg(windows)]
pub(crate) async fn probe(device: Device) -> bool {
    // Iced's executor is not guaranteed to be Tokio. Do not block a UI worker
    // with thread::join or use a previously stored pairing record for this read.
    let (tx, rx) = futures::channel::oneshot::channel();
    if std::thread::Builder::new()
        .spawn(move || {
            let result = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .ok()
                .is_some_and(|rt| {
                    rt.block_on(async {
                        tokio::time::timeout(Duration::from_secs(5), async {
                            let route = raw(&device)?;
                            let value = plume_utils::windows_route::read_property(
                                route,
                                plume_utils::windows_route::Property::Identity,
                            )
                            .await;
                            Some(matching_reply(&device.udid, value.as_deref()))
                        })
                        .await
                        .ok()
                        .flatten()
                            == Some(true)
                    })
                });
            let _ = tx.send(result);
        })
        .is_err()
    {
        return false;
    }
    rx.await.unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn wifi(last: u8) -> Connection {
        Connection::Network(Ipv4Addr::new(192, 0, 2, last).into())
    }

    fn device(identity: &str, handle: u32, kind: Connection) -> Device {
        Device {
            name: "test phone".into(),
            udid: identity.into(),
            device_id: handle,
            usbmuxd_device: Some(UsbmuxdDevice {
                udid: identity.into(),
                device_id: handle,
                connection_type: kind,
            }),
            is_mac: false,
        }
    }

    #[test]
    fn usb_disconnect_uses_same_phone_on_wifi_even_with_another_phone_first() {
        let cable = device("a", 9, Connection::Usb);
        let wireless = device("a", 1, wifi(10));
        let other = device("b", 2, Connection::Usb);
        let mut recovery = Recovery::default();
        recovery.remember(&cable);
        let initial = [wireless.clone(), other.clone(), cable.clone()];
        let (current, map) = recovery.apply(true, &initial, Some(&cable));
        assert_eq!(map["a"].device_id, 9);
        assert!(is_usb(current.as_ref().unwrap()));
        assert!(recovery.begin(&wireless, &initial).is_none());
        let next = [other, wireless.clone()];
        let (current, map) = recovery.apply(true, &next, current.as_ref());
        assert_eq!(current.unwrap().device_id, 1);
        assert_eq!(map["a"].device_id, 1);
        assert_eq!(map["b"].device_id, 2);
        assert!(recovery.begin(&wireless, &next).is_some());
    }

    #[test]
    fn changing_selection_or_transport_revokes_even_a_previously_authorized_target() {
        let a = device("a", 3, wifi(3));
        let b = device("b", 4, wifi(4));
        let mut recovery = Recovery::default();
        recovery.remember(&a);
        let before = recovery.lease();
        assert!(before.valid());
        recovery.remember(&b);
        assert!(!before.valid());
        let next = recovery.lease();
        recovery.apply(false, &[], Some(&b));
        assert!(!next.valid());
    }

    #[test]
    fn outage_and_address_change_never_select_a_different_identity() {
        let first = device("a", 1, wifi(10));
        let replacement = device("b", 1, wifi(10));
        let returned = device("a", 90, wifi(11));
        let mut recovery = Recovery::default();
        let initial = [first.clone()];
        let (selected, _) = recovery.apply(true, &initial, None);
        let epoch = recovery
            .begin(selected.as_ref().unwrap(), &initial)
            .unwrap();
        let (selected, map) = recovery.apply(false, &[], selected.as_ref());
        assert!(selected.is_none() && map.is_empty());
        recovery.finish(epoch, true);
        assert_eq!(recovery.probe, Probe::Idle);
        let (selected, _) = recovery.apply(true, std::slice::from_ref(&replacement), None);
        assert!(selected.is_none());
        let all = [replacement, returned];
        let (selected, map) = recovery.apply(true, &all, None);
        assert_eq!(selected.unwrap().device_id, 90);
        assert_eq!(map["a"].device_id, 90);
    }

    #[test]
    fn ambiguous_startup_and_duplicate_names_require_explicit_selection() {
        let a = device("a", 3, wifi(3));
        let b = device("b", 4, wifi(4));
        let all = [a.clone(), b.clone()];
        let mut recovery = Recovery::default();
        assert!(recovery.apply(true, &all, None).0.is_none());
        assert!(recovery.apply(true, &all[..1], None).0.is_none());
        let first = crate::screen::DeviceChoice::from(&a);
        let second = crate::screen::DeviceChoice::from(&b);
        assert_eq!(first.to_string(), second.to_string());
        assert_ne!(first, second);
        assert!(first.matches(&a));
        assert!(!first.matches(&b));
        assert!(!first.matches(&device("a", 3, wifi(9))));
        recovery.remember(&b);
        let (selected, _) = recovery.apply(true, &all, None);
        assert_eq!(selected.unwrap().udid, "b");
    }

    #[test]
    fn unrelated_phone_does_not_cancel_the_selected_route_but_its_replacement_does() {
        let a = device("a", 3, wifi(3));
        let b = device("b", 7, Connection::Usb);
        let mut recovery = Recovery::default();
        recovery.apply(true, std::slice::from_ref(&a), None);
        let active = recovery.lease();
        recovery.apply(true, &[a.clone(), b.clone()], Some(&a));
        assert!(active.valid());
        recovery.apply(true, &[device("a", 3, wifi(4)), b], Some(&a));
        assert!(!active.valid());
    }

    #[test]
    fn wired_or_stale_route_cannot_complete_a_wireless_check() {
        let phone = device("a", 3, wifi(3));
        let new_address = device("a", 3, wifi(4));
        let others = [phone.clone()];
        let mut recovery = Recovery::default();
        recovery.apply(true, &others, None);
        assert!(recovery.begin(&new_address, &others).is_none());
        let attempt = recovery.begin(&phone, &others).unwrap();
        assert!(recovery.begin(&phone, &others).is_none());
        recovery.finish(attempt, false);
        assert_eq!(recovery.probe, Probe::Failed);
        let retried = recovery.begin(&phone, &others).unwrap();
        recovery.finish(attempt, true);
        assert_eq!(recovery.probe, Probe::Checking);
        recovery.finish(retried, true);
        assert_eq!(recovery.probe, Probe::Answered);
        let both = [phone.clone(), device("a", 4, Connection::Usb)];
        recovery.apply(true, &both, Some(&phone));
        assert!(recovery.begin(&phone, &both).is_none());
        assert_eq!(recovery.probe, Probe::Idle);
    }

    #[test]
    fn unknown_ambiguous_and_empty_mux_records_are_not_routable() {
        let items = [
            device("a", 1, Connection::Usb),
            device("b", 1, wifi(1)),
            device(" ", 2, Connection::Usb),
            device("c", 3, Connection::Unknown("other".into())),
            device("a", 5, wifi(2)),
            device("a", 4, Connection::Usb),
        ];
        let raw = items.into_iter().filter_map(|x| x.usbmuxd_device).collect();
        let safe = supported_routes(raw);
        let ids: Vec<_> = safe.iter().map(|d| d.device_id).collect();
        assert_eq!(ids, [4, 5]);
    }

    #[test]
    fn only_a_matching_nonempty_reply_counts_and_retry_backoff_is_bounded() {
        assert!(matching_reply("a", Some("a")));
        assert!(!matching_reply("a", Some("b")));
        assert!(!matching_reply("", Some("")));
        assert!(!matching_reply("a", None));
        let mut timing = Retry::default();
        for seconds in [1, 2, 4, 8, 16, 30, 30, 30] {
            assert_eq!(timing.failed().as_secs(), seconds);
        }
        assert_eq!(timing.healthy().as_secs(), 5);
        assert_eq!(timing.failed().as_secs(), 1);
    }
}
