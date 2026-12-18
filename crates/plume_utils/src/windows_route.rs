//! Bound and bind the local Windows transport used by discovery and device actions.
use crate::{Device, Error};
use idevice::provider::IdeviceProvider;
use idevice::usbmuxd::{Connection, UsbmuxdAddr, UsbmuxdConnection, UsbmuxdDevice};
use idevice::{Idevice, ReadWrite, lockdown::LockdownClient};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub const MAX_RECORDS: usize = 64;
const MAX_PROPERTY_BYTES: usize = 16 * 1024;

#[derive(Clone, Copy)]
pub enum Property {
    Name,
    Identity,
}

impl Property {
    fn key(self) -> &'static str {
        match self {
            Self::Name => "DeviceName",
            Self::Identity => "UniqueDeviceID",
        }
    }
}

fn allowed_length(n: u32) -> Option<usize> {
    let n = usize::try_from(n).ok()?;
    (n > 0 && n <= MAX_PROPERTY_BYTES).then_some(n)
}

async fn property_on_stream(
    socket: &mut (impl ReadWrite + ?Sized),
    property: Property,
) -> Option<String> {
    let mut request = plist::Dictionary::new();
    request.insert("Label".into(), "BeyGramDiscovery".into());
    request.insert("Request".into(), "GetValue".into());
    request.insert("Key".into(), property.key().into());
    let mut encoded = Vec::new();
    plist::Value::Dictionary(request)
        .to_writer_xml(&mut encoded)
        .ok()?;
    socket.write_u32(encoded.len() as u32).await.ok()?;
    socket.write_all(&encoded).await.ok()?;
    socket.flush().await.ok()?;
    let size = allowed_length(socket.read_u32().await.ok()?)?;
    let mut response = vec![0; size];
    socket.read_exact(&mut response).await.ok()?;
    let dict: plist::Dictionary = plist::from_bytes(&response).ok()?;
    if dict.contains_key("Error") {
        return None;
    }
    let text = dict.get("Value")?.as_string()?;
    let max_value = match property {
        Property::Identity => 128,
        Property::Name => 256,
    };
    (!text.trim().is_empty() && text.len() <= max_value).then(|| text.to_owned())
}

async fn socket(route: &UsbmuxdDevice, label: &str) -> Option<Box<dyn ReadWrite>> {
    let provider = route.to_provider(UsbmuxdAddr::default(), label);
    provider
        .connect(LockdownClient::LOCKDOWND_PORT)
        .await
        .ok()?
        .get_socket()
}

pub async fn read_property(route: &UsbmuxdDevice, property: Property) -> Option<String> {
    tokio::time::timeout(Duration::from_secs(3), async {
        let mut stream = socket(route, "BeyGramDiscovery").await?;
        property_on_stream(stream.as_mut(), property).await
    })
    .await
    .ok()
    .flatten()
}

fn present(route: &UsbmuxdDevice, expected: &str, list: &[UsbmuxdDevice], usb: bool) -> bool {
    if list.len() > MAX_RECORDS
        || expected.trim().is_empty()
        || route.udid != expected
        || !matches!(
            &route.connection_type,
            Connection::Usb | Connection::Network(_)
        )
        || (usb && route.connection_type != Connection::Usb)
    {
        return false;
    }
    let mut by_handle = list.iter().filter(|d| d.device_id == route.device_id);
    by_handle
        .next()
        .is_some_and(|d| d.udid == expected && d.connection_type == route.connection_type)
        && by_handle.next().is_none()
}

fn changed() -> Error {
    Error::Other("Device route changed or could not be verified; select the device again".into())
}

/// Check the exact OS record and the peer on the actual local Lockdown socket.
/// Pairing continues on this same verified stream, never a new cached handle.
pub(crate) async fn verified_lockdown(
    device: &Device,
    label: &str,
    usb: bool,
) -> Result<LockdownClient, Error> {
    let verify = async {
        let route = device.usbmuxd_device.as_ref().ok_or_else(changed)?;
        if route.device_id != device.device_id {
            return Err(changed());
        }
        let mut mux = UsbmuxdConnection::default().await.map_err(|_| changed())?;
        let devices = mux.get_devices().await.map_err(|_| changed())?;
        if !present(route, &device.udid, &devices, usb) {
            return Err(changed());
        }
        let mut stream = socket(route, label).await.ok_or_else(changed)?;
        let answer = property_on_stream(stream.as_mut(), Property::Identity).await;
        if answer.as_deref() != Some(device.udid.as_str()) {
            return Err(changed());
        }
        Ok(LockdownClient::new(Idevice::new(stream, label)))
    };
    tokio::time::timeout(Duration::from_secs(5), verify)
        .await
        .map_err(|_| changed())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn bounded_normal_property_roundtrip_is_read_only() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let cases = [
                (Property::Identity, "fixture-a"),
                (Property::Name, "Fixture phone"),
            ];
            for (property, reply) in cases {
                let (mut client, mut peer) = tokio::io::duplex(8192);
                let exchange = async {
                    let len = peer.read_u32().await.unwrap();
                    assert!(len < 4096);
                    let mut bytes = vec![0; len as usize];
                    peer.read_exact(&mut bytes).await.unwrap();
                    let req: plist::Dictionary = plist::from_bytes(&bytes).unwrap();
                    let field = |key| req.get(key).and_then(plist::Value::as_string);
                    assert_eq!(field("Request"), Some("GetValue"));
                    assert_eq!(field("Key"), Some(property.key()));
                    assert_eq!(req.len(), 3);
                    let mut response = plist::Dictionary::new();
                    response.insert("Value".into(), reply.into());
                    let mut buf = Vec::new();
                    plist::Value::Dictionary(response)
                        .to_writer_xml(&mut buf)
                        .unwrap();
                    peer.write_u32(buf.len() as u32).await.unwrap();
                    peer.write_all(&buf).await.unwrap();
                };
                let (value, ()) =
                    futures::future::join(property_on_stream(&mut client, property), exchange)
                        .await;
                assert_eq!(value.as_deref(), Some(reply));
            }
        });
        let cap = MAX_PROPERTY_BYTES as u32;
        assert_eq!(allowed_length(cap), Some(MAX_PROPERTY_BYTES));
        assert_eq!(allowed_length(cap + 1), None);
        assert_eq!(allowed_length(0), None);
    }

    #[test]
    fn require_one_matching_record_on_exact_transport_not_its_name_or_handle_alone() {
        let usb = UsbmuxdDevice {
            udid: "a".into(),
            device_id: 7,
            connection_type: Connection::Usb,
        };
        let wifi = UsbmuxdDevice {
            connection_type: Connection::Network(Ipv4Addr::LOCALHOST.into()),
            ..usb.clone()
        };
        let other = UsbmuxdDevice {
            udid: "b".into(),
            ..usb.clone()
        };
        assert!(present(&usb, "a", std::slice::from_ref(&usb), true));
        assert!(!present(&usb, "a", &[], true));
        assert!(!present(&usb, "a", &[other], true));
        assert!(!present(&wifi, "a", std::slice::from_ref(&usb), false));
        assert!(!present(&wifi, "a", std::slice::from_ref(&wifi), true));
        assert!(!present(&usb, "a", &[usb.clone(), usb.clone()], true));
        assert!(!present(
            &usb,
            "a",
            &vec![usb.clone(); MAX_RECORDS + 1],
            true
        ));
    }
}
