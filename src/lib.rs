pub mod cache;
pub mod error;
pub mod route_op;
pub mod source;
pub mod target;

use std::{str::FromStr, time::Duration};

pub use error::{Error, Result};
use ipnet::IpNet;
use log::warn;
pub use source::Source;
pub use target::Target;

use crate::cache::Cache;

/// Cache key prefix of the prefixes applied by the last successful [`up`].
const APPLIED_ROUTES_SNAPSHOT_PREFIX: &str = "applied-routes";

fn snapshot_cache_name(source: Source) -> String {
    format!("{APPLIED_ROUTES_SNAPSHOT_PREFIX}-{source}")
}

/// Cache holding the prefixes applied by [`up`] for `source`.
///
/// The snapshot never expires: it describes which routes are currently in the
/// routing table, independent of the source cache lifetime.
fn snapshot_cache(source: Source) -> Cache {
    Cache::new(snapshot_cache_name(source), Duration::MAX)
}

fn serialize_routes(routes: &[IpNet]) -> String {
    routes
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

fn parse_routes(data: &str) -> Vec<IpNet> {
    data.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() {
                return None;
            }
            if let Ok(route) = IpNet::from_str(line) {
                Some(route)
            } else {
                warn!("Ignoring malformed prefix in applied routes snapshot: {line}");
                None
            }
        })
        .collect()
}

fn load_applied_routes(source: Source) -> Option<Vec<IpNet>> {
    let cache = snapshot_cache(source);
    match cache.load() {
        Ok(Some(bytes)) => {
            let routes = parse_routes(&String::from_utf8_lossy(&bytes));
            if routes.is_empty() {
                warn!("Applied routes snapshot is empty, ignoring it");
                None
            } else {
                Some(routes)
            }
        },
        Ok(None) => None,
        Err(err) => {
            warn!("Failed to load applied routes snapshot: {err}");
            None
        },
    }
}

fn save_applied_routes(source: Source, routes: &[IpNet]) {
    let data = serialize_routes(routes);
    if let Err(err) = snapshot_cache(source).save_str(&data) {
        warn!("Failed to save applied routes snapshot: {err}");
    }
}

fn clear_applied_routes(source: Source) {
    snapshot_cache(source).discard();
}

/// Add the routes of `source` (IPv4 and IPv6) to the system routing table.
///
/// The applied prefixes are recorded so a later [`down`] can remove them even
/// after the source data has changed.
pub async fn up(source: &Source) -> Result<()> {
    let routes = source.get_cn_ips().await?;
    route_op::add_routes(&routes).await?;
    save_applied_routes(*source, &routes);
    Ok(())
}

/// Remove the routes of `source` (IPv4 and IPv6) from the system routing table.
///
/// Uses the prefixes recorded by the last successful [`up`] for `source`, and
/// falls back to the current source list when no snapshot exists.
pub async fn down(source: &Source) -> Result<()> {
    let routes = match load_applied_routes(*source) {
        Some(routes) => routes,
        None => source.get_cn_ips().await?,
    };
    route_op::del_routes(&routes).await?;
    clear_applied_routes(*source);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_routes() -> Vec<IpNet> {
        vec![
            IpNet::from_str("1.0.1.0/24").unwrap(),
            IpNet::from_str("2001:250::/35").unwrap(),
        ]
    }

    #[test]
    fn test_route_snapshot_roundtrip() {
        let routes = sample_routes();
        let encoded = serialize_routes(&routes);
        assert_eq!(encoded, "1.0.1.0/24\n2001:250::/35");
        assert_eq!(parse_routes(&encoded), routes);
    }

    #[test]
    fn test_parse_routes_skips_blank_and_malformed_lines() {
        let routes = parse_routes("1.0.1.0/24\n\nnot-a-prefix\n  2001:250::/35  \n");
        assert_eq!(routes, sample_routes());
    }

    #[test]
    fn test_snapshot_cache_name_contains_source() {
        assert_eq!(snapshot_cache_name(Source::Apnic), "applied-routes-apnic");
    }
}
