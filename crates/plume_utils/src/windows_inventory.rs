//! The new Windows paths only need the local mux's read-only ListDevices reply.
//! Bound the XML frame before allocating memory, and never log the payload.
use idevice::ReadWrite;
use idevice::usbmuxd::{Connection, UsbmuxdAddr, UsbmuxdConnection, UsbmuxdDevice};
use plist::{Dictionary, Value};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub(super) const MAX_RECORDS: usize = 64;
const HEADER_BYTES: u32 = 16;
const MAX_INVENTORY_BYTES: u32 = 128 * 1024;
const REQUEST_TAG: u32 = 1;

fn header(payload_len: u32) -> [u8; HEADER_BYTES as usize] {
    let words = [
        HEADER_BYTES + payload_len,
        UsbmuxdConnection::XML_PLIST_VERSION,
        UsbmuxdConnection::PLIST_MESSAGE_TYPE,
        REQUEST_TAG,
    ];
    let mut bytes = [0; HEADER_BYTES as usize];
    for (out, word) in bytes.chunks_exact_mut(4).zip(words) {
        out.copy_from_slice(&word.to_le_bytes());
    }
    bytes
}

fn payload_len(bytes: &[u8; HEADER_BYTES as usize]) -> Option<usize> {
    let word = |offset| u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap());
    if word(4) != UsbmuxdConnection::XML_PLIST_VERSION
        || word(8) != UsbmuxdConnection::PLIST_MESSAGE_TYPE
        || word(12) != REQUEST_TAG
    {
        return None;
    }
    let size = word(0).checked_sub(HEADER_BYTES)?;
    (1..=MAX_INVENTORY_BYTES)
        .contains(&size)
        .then_some(size as usize)
}

// Apple mux represents network addresses as a sockaddr. Use it as a route
// discriminator only; never dial the reported address directly.
fn network_address(bytes: &[u8]) -> Option<Connection> {
    match bytes {
        [2, 0, ..] | [16, 2, ..] if bytes.len() == 16 => Some(Connection::Network(
            Ipv4Addr::new(bytes[4], bytes[5], bytes[6], bytes[7]).into(),
        )),
        [23, 0, ..] | [28, 23, ..] if bytes.len() == 28 => {
            let ip = Ipv6Addr::from(<[u8; 16]>::try_from(&bytes[8..24]).ok()?);
            Some(Connection::Network(ip.into()))
        }
        _ => None,
    }
}

fn routes(reply: Dictionary) -> Option<Vec<UsbmuxdDevice>> {
    let list = reply.get("DeviceList")?.as_array()?;
    if list.len() > MAX_RECORDS {
        return None;
    }
    list.iter()
        .map(|value| {
            let entry = value.as_dictionary()?;
            let device_id = u32::try_from(entry.get("DeviceID")?.as_unsigned_integer()?).ok()?;
            let props = entry.get("Properties")?.as_dictionary()?;
            let udid = props.get("SerialNumber")?.as_string()?;
            if udid.trim().is_empty() || udid.len() > 128 {
                return None;
            }
            let connection_type = match props.get("ConnectionType")?.as_string()? {
                "USB" => Connection::Usb,
                "Network" => props
                    .get("NetworkAddress")
                    .and_then(Value::as_data)
                    .and_then(network_address)
                    .unwrap_or_else(|| Connection::Unknown("Network".into())),
                _ => Connection::Unknown("Unsupported".into()),
            };
            // Keep unknown entries in the inventory so their handles cannot
            // ambiguously overlap a supported route during the caller's checks.
            Some(UsbmuxdDevice {
                connection_type,
                udid: udid.into(),
                device_id,
            })
        })
        .collect()
}

async fn list_on_stream(socket: &mut (impl ReadWrite + ?Sized)) -> Option<Vec<UsbmuxdDevice>> {
    let mut request = Dictionary::new();
    request.insert("MessageType".into(), "ListDevices".into());
    request.insert("ClientVersionString".into(), "BeyGramDiscovery".into());
    request.insert("kLibUSBMuxVersion".into(), 3.into());
    let mut encoded = Vec::new();
    Value::Dictionary(request)
        .to_writer_xml(&mut encoded)
        .ok()?;
    socket.write_all(&header(encoded.len() as u32)).await.ok()?;
    socket.write_all(&encoded).await.ok()?;
    socket.flush().await.ok()?;

    let mut response = [0u8; HEADER_BYTES as usize];
    socket.read_exact(&mut response).await.ok()?;
    let size = payload_len(&response)?;
    let mut body = vec![0; size];
    socket.read_exact(&mut body).await.ok()?;
    // Only the expected XML plist format is needed for this operation.
    routes(plist::from_reader_xml(body.as_slice()).ok()?)
}

/// The Windows OS mux endpoint is fixed (loopback), not provided by a setting,
/// environment override, discovered address, or device reply.
pub async fn list_local_devices() -> Option<Vec<UsbmuxdDevice>> {
    tokio::time::timeout(Duration::from_secs(4), async {
        let mut stream = UsbmuxdAddr::default().to_socket().await.ok()?;
        list_on_stream(stream.as_mut()).await
    })
    .await
    .ok()
    .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_entry(device_id: u32, kind: &str, address: Option<Vec<u8>>) -> Value {
        let mut properties = Dictionary::new();
        properties.insert("SerialNumber".into(), format!("fixture-{device_id}").into());
        properties.insert("ConnectionType".into(), kind.into());
        if let Some(address) = address {
            properties.insert("NetworkAddress".into(), Value::Data(address));
        }
        let mut entry = Dictionary::new();
        entry.insert("DeviceID".into(), device_id.into());
        entry.insert("Properties".into(), Value::Dictionary(properties));
        Value::Dictionary(entry)
    }

    fn fixture_reply(items: Vec<Value>) -> Dictionary {
        let mut reply = Dictionary::new();
        reply.insert("DeviceList".into(), Value::Array(items));
        reply
    }

    async fn assert_inventory_request(peer: &mut tokio::io::DuplexStream) {
        let mut raw = [0u8; HEADER_BYTES as usize];
        peer.read_exact(&mut raw).await.unwrap();
        let wanted = payload_len(&raw).expect("well-formed local inventory request");
        assert!(wanted < 4096);
        let mut data = vec![0u8; wanted];
        peer.read_exact(&mut data).await.unwrap();
        let request: Dictionary = plist::from_reader_xml(data.as_slice()).unwrap();
        assert_eq!(
            request.get("MessageType").and_then(Value::as_string),
            Some("ListDevices")
        );
    }

    async fn exchange(
        response_header: [u8; HEADER_BYTES as usize],
        response: &[u8],
    ) -> Option<Vec<UsbmuxdDevice>> {
        let (mut client, mut peer) = tokio::io::duplex(8192);
        let reply = async {
            assert_inventory_request(&mut peer).await;
            peer.write_all(&response_header).await.unwrap();
            peer.write_all(response).await.unwrap();
            // The producer stays open: the consumer must finish as soon as the
            // complete reply is read or its header is rejected.
            std::future::pending::<()>().await;
        };
        let capture = tokio::time::timeout(Duration::from_secs(3), list_on_stream(&mut client));
        futures::pin_mut!(reply, capture);
        match futures::future::select(capture, reply).await {
            futures::future::Either::Left((result, _)) => {
                result.expect("inventory frame finishes without waiting for close")
            }
            futures::future::Either::Right(_) => unreachable!(),
        }
    }

    #[test]
    fn bounded_inventory_wire_maps_usb_and_network_routes() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let ipv4 = [2, 0, 0, 0, 192, 0, 2, 3, 0, 0, 0, 0, 0, 0, 0, 0];
            let mut ipv6 = [0u8; 28];
            ipv6[0] = 28;
            ipv6[1] = 23;
            ipv6[8..24].copy_from_slice(&"2001:db8::3".parse::<Ipv6Addr>().unwrap().octets());
            let items = vec![
                fixture_entry(1, "USB", None),
                fixture_entry(2, "Network", Some(ipv4.to_vec())),
                fixture_entry(3, "Network", Some(ipv6.to_vec())),
                fixture_entry(4, "Unknown", None),
            ];
            let mut body = Vec::new();
            Value::Dictionary(fixture_reply(items))
                .to_writer_xml(&mut body)
                .unwrap();
            let list = exchange(header(body.len() as u32), &body).await.unwrap();
            assert_eq!(list.len(), 4);
            assert_eq!(list[0].udid, "fixture-1");
            assert_eq!(list[0].device_id, 1);
            assert_eq!(list[0].connection_type, Connection::Usb);
            assert_eq!(
                list[1].connection_type,
                Connection::Network("192.0.2.3".parse().unwrap())
            );
            assert_eq!(
                list[2].connection_type,
                Connection::Network("2001:db8::3".parse().unwrap())
            );
            assert!(matches!(list[3].connection_type, Connection::Unknown(_)));
        });
    }

    #[test]
    fn header_bounds_and_request_correlation_are_checked_before_reading_the_body() {
        assert_eq!(payload_len(&header(1)), Some(1));
        assert_eq!(
            payload_len(&header(MAX_INVENTORY_BYTES)),
            Some(MAX_INVENTORY_BYTES as usize)
        );
        assert_eq!(payload_len(&header(0)), None);
        let mut short = header(1);
        short[..4].copy_from_slice(&(HEADER_BYTES - 1).to_le_bytes());
        assert_eq!(payload_len(&short), None);
        let mut different_tag = header(32);
        different_tag[12..].copy_from_slice(&(REQUEST_TAG + 1).to_le_bytes());
        let mut other_kind = header(32);
        other_kind[8..12].copy_from_slice(&UsbmuxdConnection::RESULT_MESSAGE_TYPE.to_le_bytes());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            for invalid in [header(MAX_INVENTORY_BYTES + 1), different_tag, other_kind] {
                assert!(exchange(invalid, &[]).await.is_none());
            }
        });
    }

    #[test]
    fn inventory_record_limit_is_applied_before_collecting_routes() {
        let fixture_set = |count: usize| {
            fixture_reply(
                (0..count)
                    .map(|n| fixture_entry(n as u32 + 1, "USB", None))
                    .collect(),
            )
        };
        assert!(routes(fixture_set(0)).unwrap().is_empty());
        assert_eq!(routes(fixture_set(MAX_RECORDS)).unwrap().len(), MAX_RECORDS);
        assert!(routes(fixture_set(MAX_RECORDS + 1)).is_none());
    }
}
