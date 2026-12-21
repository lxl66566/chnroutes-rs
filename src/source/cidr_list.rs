use std::{future::Future, pin::Pin, time::Duration};

use ipnet::IpNet;
use log::warn;

use super::{DAILY_CACHE_TTL, IpSource, fetch_text};
use crate::error::Result;

/// Parse a plain-text CIDR list.
///
/// Each non-empty line contains one IPv4 or IPv6 prefix. `#` starts a comment,
/// including inline comments. Malformed lines are skipped with a warning.
#[must_use]
pub fn parse_cidr_list(content: &str) -> Vec<IpNet> {
    content
        .lines()
        .filter_map(|line| {
            let entry = line.split('#').next().unwrap_or_default().trim();
            if entry.is_empty() {
                return None;
            }
            entry
                .parse::<IpNet>()
                .map_err(|e| warn!("Skipping invalid CIDR entry {entry:?}: {e}"))
                .ok()
        })
        .collect()
}

/// A remote source that serves a plain-text CIDR list.
pub(crate) struct TextListSource {
    cache_key: &'static str,
    url: &'static str,
}

impl TextListSource {
    pub(crate) fn new(cache_key: &'static str, url: &'static str) -> Self {
        Self { cache_key, url }
    }
}

impl IpSource for TextListSource {
    fn cache_key(&self) -> &'static str {
        self.cache_key
    }

    fn cache_ttl(&self) -> Duration {
        DAILY_CACHE_TTL
    }

    fn parse(&self, content: &str) -> Vec<IpNet> {
        parse_cidr_list(content)
    }

    fn fetch_remote(&self) -> Pin<Box<dyn Future<Output = Result<String>> + Send + '_>> {
        Box::pin(fetch_text(self.url))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::normalize_prefixes;

    #[test]
    fn test_parse_cidr_list() {
        let content = "\
# chnroutes2 style header
1.0.1.0/24

1.0.2.0/24 # inline comment
2001:250::/35
  2001:251::/35
not-a-cidr
1.0.3.0/33
1.0.4.0
";
        let results = parse_cidr_list(content);
        assert_eq!(results, vec![
            "1.0.1.0/24".parse::<IpNet>().unwrap(),
            "1.0.2.0/24".parse::<IpNet>().unwrap(),
            "2001:250::/35".parse::<IpNet>().unwrap(),
            "2001:251::/35".parse::<IpNet>().unwrap(),
        ]);
    }

    #[test]
    fn test_normalize_prefixes() {
        let prefixes = vec![
            "1.0.1.0/24".parse::<IpNet>().unwrap(),
            "1.0.0.0/24".parse::<IpNet>().unwrap(),
            "1.0.0.0/25".parse::<IpNet>().unwrap(),
            "2001:db8::/33".parse::<IpNet>().unwrap(),
            "2001:db8:8000::/33".parse::<IpNet>().unwrap(),
            "2001:db8::/33".parse::<IpNet>().unwrap(),
        ];
        let results = normalize_prefixes(prefixes);
        assert_eq!(results, vec![
            "1.0.0.0/23".parse::<IpNet>().unwrap(),
            "2001:db8::/32".parse::<IpNet>().unwrap(),
        ]);
    }

    #[test]
    fn test_parse_cidr_list_empty_and_comments_only() {
        assert_eq!(parse_cidr_list(""), Vec::<IpNet>::new());
        assert_eq!(
            parse_cidr_list("# only a comment\n\n  \n"),
            Vec::<IpNet>::new()
        );
    }
}
