use std::{
    future::Future,
    net::{Ipv4Addr, Ipv6Addr},
    pin::Pin,
    time::Duration,
};

use ipnet::{IpNet, Ipv4Net, Ipv6Net};
use log::warn;

use super::{IpSource, fetch_text, fetch_with_cache};
use crate::error;

const APNIC_URL: &str = "https://ftp.apnic.net/apnic/stats/apnic/delegated-apnic-latest";
const APNIC_CACHE_TTL: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// APNIC delegated statistics, with the build-time snapshot as offline fallback.
pub(crate) struct ApnicSource;

impl IpSource for ApnicSource {
    fn cache_key(&self) -> &'static str {
        "apnic"
    }

    fn cache_ttl(&self) -> Duration {
        APNIC_CACHE_TTL
    }

    fn bundled_snapshot(&self) -> Option<&'static [u8]> {
        Some(include_bytes!(concat!(env!("OUT_DIR"), "/apnic.zst")))
    }

    fn parse(&self, content: &str) -> Vec<IpNet> {
        parse_ip_data(content)
    }

    fn fetch_remote(&self) -> Pin<Box<dyn Future<Output = error::Result<String>> + Send + '_>> {
        Box::pin(fetch_text(APNIC_URL))
    }
}

/// Fetch IP data from apnic.net, add it to cache and return the parsed data.
pub async fn fetch_ip_data() -> error::Result<Vec<IpNet>> {
    fetch_with_cache(&ApnicSource).await
}

/// Parse IP data from str.
///
/// Only `apnic|CN|ipv4/ipv6` records are kept. Malformed records are skipped
/// with a warning instead of aborting the whole parse.
#[must_use]
pub fn parse_ip_data(content: &str) -> Vec<IpNet> {
    content
        .lines()
        .filter_map(|line| {
            let mut fields = line.split('|');
            let (Some(registry), Some(country), Some(kind), Some(start), Some(value)) = (
                fields.next(),
                fields.next(),
                fields.next(),
                fields.next(),
                fields.next(),
            ) else {
                return None;
            };
            if registry != "apnic" || country != "CN" || !matches!(kind, "ipv4" | "ipv6") {
                return None;
            }
            parse_cn_record(kind, start, value)
                .map_err(|reason| warn!("Skipping invalid apnic record {line:?}: {reason}"))
                .ok()
        })
        .collect()
}

/// Parse a single `apnic|CN|...` record into an [`IpNet`].
///
/// The delegated-apnic format encodes IPv4 ranges as `start|count` and IPv6
/// ranges as `start|prefix_len`. The record type must match the address family
/// and the start address must be aligned to the resulting network.
fn parse_cn_record(kind: &str, start: &str, value: &str) -> Result<IpNet, String> {
    match kind {
        "ipv4" => {
            let addr: Ipv4Addr = start.parse().map_err(|e| format!("invalid address: {e}"))?;
            let count: u32 = value
                .parse()
                .map_err(|e| format!("invalid address count: {e}"))?;
            // A range whose size is not a power of two cannot be a single CIDR
            // block; `ilog2` would silently round down and widen the prefix.
            if !count.is_power_of_two() {
                return Err(format!("address count {count} is not a power of two"));
            }
            let prefix_len =
                32 - u8::try_from(count.ilog2()).map_err(|e| format!("prefix overflow: {e}"))?;
            let net =
                Ipv4Net::new(addr, prefix_len).map_err(|e| format!("invalid network: {e}"))?;
            if addr != net.network() {
                return Err(format!(
                    "address {addr} is not aligned to a /{prefix_len} network"
                ));
            }
            Ok(IpNet::V4(net))
        },
        "ipv6" => {
            let addr: Ipv6Addr = start.parse().map_err(|e| format!("invalid address: {e}"))?;
            let prefix_len: u8 = value
                .parse()
                .map_err(|e| format!("invalid prefix length: {e}"))?;
            let net =
                Ipv6Net::new(addr, prefix_len).map_err(|e| format!("invalid network: {e}"))?;
            if addr != net.network() {
                return Err(format!(
                    "address {addr} is not aligned to a /{prefix_len} network"
                ));
            }
            Ok(IpNet::V6(net))
        },
        _ => Err(format!("unknown record type {kind:?}")),
    }
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use super::*;

    #[tokio::test]
    #[ignore = "requires network access"]
    async fn test_fetch_ip_data() {
        assert!(fetch_ip_data().await.is_ok());
    }

    #[test]
    fn test_parse_ip_data() {
        let results = parse_ip_data(
            std::fs::read_to_string("tests_assets/apnic.txt")
                .unwrap()
                .as_str(),
        );
        assert_eq!(results[0], IpNet::from_str("1.0.1.0/24").unwrap());
    }

    #[test]
    fn test_parse_ip_data_skips_invalid_records() {
        let content = "\
apnic|CN|ipv4|1.0.1.0|256|20110414|allocated
apnic|CN|ipv6|2001:250::|35|20040810|allocated
apnic|JP|ipv4|1.0.16.0|4096|20110414|allocated
apnic|CN|asn|9394|2|20010719|allocated
apnic|CN|ipv4|2.0.0.0|0|20110414|allocated
apnic|CN|ipv4|3.0.0.0|1000|20110414|allocated
apnic|CN|ipv4|not-an-ip|256|20110414|allocated
apnic|CN|ipv6|2001:251::|not-a-number|20040810|allocated
apnic|CN|ipv6|2001:252::|200|20040810|allocated
apnic|CN|ipv4|1.0.1.1|256|20110414|allocated
apnic|CN|ipv4|2001:250::|256|20110414|allocated
apnic|CN|ipv6|1.0.1.0|24|20110414|allocated
apnic|CN|ipv6|2001:253::1|64|20110414|allocated
apnic|CN|ipv4
";
        let results = parse_ip_data(content);
        assert_eq!(results, vec![
            IpNet::from_str("1.0.1.0/24").unwrap(),
            IpNet::from_str("2001:250::/35").unwrap(),
        ]);
    }

    #[test]
    fn test_builtin_snapshot_parses() {
        let snapshot = ApnicSource.bundled_snapshot().unwrap();
        let data = zstd::stream::decode_all(snapshot).unwrap();
        let ips = parse_ip_data(&String::from_utf8(data).unwrap());
        assert!(ips.iter().any(|ip| matches!(ip, IpNet::V4(_))));
        assert!(ips.iter().any(|ip| matches!(ip, IpNet::V6(_))));
    }

    #[tokio::test]
    async fn test_fetch_text_rejects_error_status() {
        use std::{
            io::{Read, Write},
            net::TcpListener,
        };

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 2048];
            let _ = stream.read(&mut request);
            let _ = stream.write_all(
                b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 7\r\nConnection: close\r\n\r\n<html/>",
            );
        });
        let err = fetch_text(&format!("http://{addr}/apnic"))
            .await
            .unwrap_err();
        assert!(matches!(&err, crate::Error::NetworkError(e) if e.is_status()));
    }
}
