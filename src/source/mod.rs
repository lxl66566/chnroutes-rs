use std::{
    future::Future,
    pin::Pin,
    sync::{Once, OnceLock},
    time::Duration,
};

use ipnet::{IpNet, Ipv4Net, Ipv6Net};
use log::{info, warn};

use crate::{
    cache::Cache,
    error::{Error, Result},
};

pub mod apnic;
pub mod cidr_list;

use cidr_list::TextListSource;

/// Connect timeout applied to every remote source request.
const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Total timeout applied to every remote source request.
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);

/// Cache TTL for lists that are regenerated hourly or daily.
const DAILY_CACHE_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// Choose a source to generate ip map.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(feature = "bin", derive(clap::ValueEnum))]
pub enum Source {
    #[default]
    Apnic,
    Chnroutes2,
    Geoip,
    ChinaOperatorIp,
}

impl std::fmt::Display for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

impl Source {
    fn name(self) -> &'static str {
        match self {
            Self::Apnic => "apnic",
            Self::Chnroutes2 => "chnroutes2",
            Self::Geoip => "geoip",
            Self::ChinaOperatorIp => "china-operator-ip",
        }
    }

    fn ip_source(self) -> Box<dyn IpSource> {
        match self {
            Self::Apnic => Box::new(apnic::ApnicSource),
            Self::Chnroutes2 => Box::new(TextListSource::new(
                self.name(),
                "https://raw.githubusercontent.com/misakaio/chnroutes2/master/chnroutes.txt",
            )),
            Self::Geoip => Box::new(TextListSource::new(
                self.name(),
                "https://raw.githubusercontent.com/Loyalsoldier/geoip/release/text/cn.txt",
            )),
            Self::ChinaOperatorIp => Box::new(TextListSource::new(
                self.name(),
                "https://raw.githubusercontent.com/gaoyifan/china-operator-ip/ip-lists/china.txt",
            )),
        }
    }

    /// Fetch CN prefixes from this source, sorted and aggregated.
    ///
    /// The returned prefixes are aggregated into disjoint CIDR blocks, so
    /// contained and adjacent networks are merged without changing the covered
    /// address set.
    pub async fn get_cn_ips(&self) -> Result<Vec<IpNet>> {
        let prefixes = fetch_with_cache(self.ip_source().as_ref()).await?;
        Ok(normalize_prefixes(prefixes))
    }
}

/// Crate-internal description of an IP source together with its fetch and parse
/// behavior.
pub(crate) trait IpSource {
    /// Cache file name; also identifies the source in logs.
    fn cache_key(&self) -> &'static str;

    /// Maximum age of a cached copy before it is refetched.
    fn cache_ttl(&self) -> Duration;

    /// Optional zstd-compressed UTF-8 snapshot used when remote fetch fails.
    fn bundled_snapshot(&self) -> Option<&'static [u8]> {
        None
    }

    /// Parse raw source content into prefixes.
    fn parse(&self, content: &str) -> Vec<IpNet>;

    /// Download raw source content, rejecting non-success HTTP statuses.
    fn fetch_remote(&self) -> Pin<Box<dyn Future<Output = Result<String>> + Send + '_>>;
}

/// Fetch, parse and validate a source through the shared cache path.
///
/// The cache is written only after a successful fetch that produced at least
/// one prefix. A fetch failure, including an empty parse result, falls back to
/// the bundled snapshot when the source provides one, without writing it to
/// the cache. Cache IO failures are logged and never abort the fetch.
pub(crate) async fn fetch_with_cache(source: &dyn IpSource) -> Result<Vec<IpNet>> {
    let cache = Cache::new(source.cache_key(), source.cache_ttl());
    match cache.load() {
        Ok(Some(bytes)) => match String::from_utf8(bytes) {
            Ok(text) => match parse_non_empty(source, &text) {
                Ok(prefixes) => {
                    info!("Loading {} data from cache ...", source.cache_key());
                    return Ok(prefixes);
                },
                Err(err) => {
                    warn!(
                        "Cached {} data is unusable ({err}), refetching ...",
                        source.cache_key()
                    );
                    cache.discard();
                },
            },
            Err(err) => {
                warn!(
                    "Cached {} data is not valid UTF-8 ({err}), refetching ...",
                    source.cache_key()
                );
                cache.discard();
            },
        },
        Ok(None) => {},
        Err(err) => {
            warn!("Failed to load {} cache: {err}", source.cache_key());
        },
    }

    info!("Fetching {} data ...", source.cache_key());
    let fetched = source
        .fetch_remote()
        .await
        .and_then(|text| parse_non_empty(source, &text).map(|prefixes| (text, prefixes)));
    match fetched {
        Ok((text, prefixes)) => {
            if let Err(err) = cache.save_str(&text) {
                warn!("Failed to cache {} data: {err}", source.cache_key());
            }
            Ok(prefixes)
        },
        Err(err) => fallback_to_snapshot(source, err),
    }
}

fn fallback_to_snapshot(source: &dyn IpSource, err: Error) -> Result<Vec<IpNet>> {
    let Some(snapshot) = source.bundled_snapshot() else {
        return Err(err);
    };
    warn!(
        "Fetching {} data failed, using bundled snapshot: {err}",
        source.cache_key()
    );
    let decoded = zstd::stream::decode_all(snapshot)?;
    let text = String::from_utf8(decoded).map_err(|err| {
        Error::InvalidSourceData(format!(
            "bundled snapshot for {} is not valid UTF-8: {err}",
            source.cache_key()
        ))
    })?;
    parse_non_empty(source, &text)
}

fn parse_non_empty(source: &dyn IpSource, content: &str) -> Result<Vec<IpNet>> {
    let prefixes = source.parse(content);
    if prefixes.is_empty() {
        return Err(Error::InvalidSourceData(format!(
            "source {} returned no IP prefixes",
            source.cache_key()
        )));
    }
    Ok(prefixes)
}

/// Sort and aggregate prefixes into the minimal set of disjoint CIDR blocks.
///
/// `ipnet` aggregation merges networks only when one contains another or they
/// are adjacent, so the union of covered addresses stays unchanged. The result
/// is aggregated and sorted with IPv4 prefixes before IPv6 prefixes.
#[must_use]
pub fn normalize_prefixes(prefixes: Vec<IpNet>) -> Vec<IpNet> {
    let mut v4: Vec<Ipv4Net> = Vec::new();
    let mut v6: Vec<Ipv6Net> = Vec::new();
    for prefix in prefixes {
        match prefix {
            IpNet::V4(net) => v4.push(net),
            IpNet::V6(net) => v6.push(net),
        }
    }
    let mut normalized: Vec<IpNet> = Ipv4Net::aggregate(&v4).into_iter().map(IpNet::V4).collect();
    normalized.extend(Ipv6Net::aggregate(&v6).into_iter().map(IpNet::V6));
    normalized
}

#[allow(deprecated)] // ring avoids the cmake/C toolchain required by aws-lc-rs
fn install_rustls_provider() {
    static INSTALLED: Once = Once::new();
    INSTALLED.call_once(|| {
        // Fails only when another component already installed a provider.
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

fn http_client() -> Result<reqwest::Client> {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    if let Some(client) = CLIENT.get() {
        return Ok(client.clone());
    }
    install_rustls_provider();
    let client = reqwest::Client::builder()
        .connect_timeout(HTTP_CONNECT_TIMEOUT)
        .timeout(HTTP_TIMEOUT)
        .build()?;
    Ok(CLIENT.get_or_init(|| client).clone())
}

pub(crate) async fn fetch_text(url: &str) -> Result<String> {
    let response = http_client()?.get(url).send().await?.error_for_status()?;
    Ok(response.text().await?)
}

#[cfg(test)]
mod tests {
    use std::io;

    use super::*;

    struct FakeSource {
        cache_key: &'static str,
        remote: Option<&'static str>,
        snapshot: Option<&'static [u8]>,
    }

    impl IpSource for FakeSource {
        fn cache_key(&self) -> &'static str {
            self.cache_key
        }

        fn cache_ttl(&self) -> Duration {
            Duration::from_secs(60)
        }

        fn bundled_snapshot(&self) -> Option<&'static [u8]> {
            self.snapshot
        }

        fn parse(&self, content: &str) -> Vec<IpNet> {
            cidr_list::parse_cidr_list(content)
        }

        fn fetch_remote(&self) -> Pin<Box<dyn Future<Output = Result<String>> + Send + '_>> {
            let result = match self.remote {
                Some(text) => Ok(text.to_string()),
                None => Err(Error::IOError(io::Error::other("offline"))),
            };
            Box::pin(async move { result })
        }
    }

    fn unique_key(name: &str) -> &'static str {
        Box::leak(format!("{name}-{}", std::process::id()).into_boxed_str())
    }

    fn clear_cache(key: &str) {
        Cache::new(key, Duration::from_secs(60)).remove().unwrap();
    }

    fn compressed(text: &'static str) -> &'static [u8] {
        Box::leak(
            zstd::stream::encode_all(text.as_bytes(), 3)
                .unwrap()
                .into_boxed_slice(),
        )
    }

    #[tokio::test]
    async fn test_fetch_with_cache_writes_on_success() {
        let key = unique_key("test-source-success");
        clear_cache(key);
        let source = FakeSource {
            cache_key: key,
            remote: Some("1.0.0.0/24\n1.0.1.0/24\n"),
            snapshot: None,
        };

        let prefixes = fetch_with_cache(&source).await.unwrap();
        assert_eq!(prefixes.len(), 2);
        assert!(
            Cache::new(key, Duration::from_secs(60))
                .load()
                .unwrap()
                .is_some()
        );

        // A second call reads the cache even though the remote is offline.
        let cached = FakeSource {
            remote: None,
            ..source
        };
        let prefixes = fetch_with_cache(&cached).await.unwrap();
        assert_eq!(prefixes.len(), 2);
        clear_cache(key);
    }

    #[tokio::test]
    async fn test_fetch_with_cache_skips_cache_on_failure() {
        let key = unique_key("test-source-failure");
        clear_cache(key);
        let source = FakeSource {
            cache_key: key,
            remote: None,
            snapshot: None,
        };

        assert!(fetch_with_cache(&source).await.is_err());
        assert!(
            Cache::new(key, Duration::from_secs(60))
                .load()
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn test_fetch_with_cache_rejects_empty_parse() {
        let key = unique_key("test-source-empty");
        clear_cache(key);
        let source = FakeSource {
            cache_key: key,
            remote: Some("# only comments\n\n"),
            snapshot: None,
        };

        assert!(fetch_with_cache(&source).await.is_err());
        assert!(
            Cache::new(key, Duration::from_secs(60))
                .load()
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn test_fetch_with_cache_uses_snapshot_without_caching() {
        let key = unique_key("test-source-snapshot");
        clear_cache(key);
        let source = FakeSource {
            cache_key: key,
            remote: None,
            snapshot: Some(compressed("1.0.0.0/24\n")),
        };

        let prefixes = fetch_with_cache(&source).await.unwrap();
        assert_eq!(prefixes, vec!["1.0.0.0/24".parse::<IpNet>().unwrap()]);
        assert!(
            Cache::new(key, Duration::from_secs(60))
                .load()
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn test_empty_fetch_falls_back_to_snapshot_without_caching() {
        let key = unique_key("test-source-empty-fallback");
        clear_cache(key);
        let source = FakeSource {
            cache_key: key,
            remote: Some("<html>Service Unavailable</html>\n"),
            snapshot: Some(compressed("1.0.0.0/24\n")),
        };

        let prefixes = fetch_with_cache(&source).await.unwrap();
        assert_eq!(prefixes, vec!["1.0.0.0/24".parse::<IpNet>().unwrap()]);
        assert!(
            Cache::new(key, Duration::from_secs(60))
                .load()
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn test_corrupted_cache_is_removed_and_refetched() {
        let key = unique_key("test-source-corrupted-cache");
        clear_cache(key);
        let cache = Cache::new(key, Duration::from_secs(60));
        cache.save(&[0xff, 0xfe]).unwrap();
        let source = FakeSource {
            cache_key: key,
            remote: Some("1.0.0.0/24\n"),
            snapshot: None,
        };

        let prefixes = fetch_with_cache(&source).await.unwrap();
        assert_eq!(prefixes, vec!["1.0.0.0/24".parse::<IpNet>().unwrap()]);
        assert_eq!(cache.load().unwrap().unwrap(), b"1.0.0.0/24\n");
        clear_cache(key);
    }

    #[tokio::test]
    async fn test_cache_without_valid_entries_is_removed_and_refetched() {
        let key = unique_key("test-source-empty-cache");
        clear_cache(key);
        let cache = Cache::new(key, Duration::from_secs(60));
        cache.save_str("<html>service unavailable</html>").unwrap();
        let source = FakeSource {
            cache_key: key,
            remote: Some("1.0.0.0/24\n"),
            snapshot: None,
        };

        let prefixes = fetch_with_cache(&source).await.unwrap();
        assert_eq!(prefixes, vec!["1.0.0.0/24".parse::<IpNet>().unwrap()]);
        assert_eq!(cache.load().unwrap().unwrap(), b"1.0.0.0/24\n");
        clear_cache(key);
    }

    #[tokio::test]
    async fn test_cache_write_failure_is_tolerated() {
        let key = Box::leak(format!("bad\0source-{}", std::process::id()).into_boxed_str());
        let source = FakeSource {
            cache_key: key,
            remote: Some("1.0.0.0/24\n"),
            snapshot: None,
        };

        let prefixes = fetch_with_cache(&source).await.unwrap();
        assert_eq!(prefixes, vec!["1.0.0.0/24".parse::<IpNet>().unwrap()]);
    }
}
