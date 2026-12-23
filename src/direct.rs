//! Which address to reach a server at. Port of `@redseat/api-http` `direct.ts` and of
//! the candidate order of the web app's `direct-access.ts`.
//!
//! Direct HTTPS to a Redseat server is `https://<ip-encoded>.<label>.<zone>:<port>`: the
//! zone's DNS decodes the IP from the first label, and the server holds a wildcard
//! certificate for `*.<label>.<zone>`, so every address gets a valid TLS name.

use std::net::{IpAddr, Ipv6Addr};

use serde::{Deserialize, Serialize};
use url::Url;

use crate::cloud::{CloudServer, ServerDirect};

/// Where a candidate address comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CandidateKind {
    Lan,
    Ipv6,
    Ipv4,
    /// The server's custom domain, behind its own reverse proxy.
    Domain,
}

/// A base URL to try.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectCandidate {
    pub kind: CandidateKind,
    pub address: String,
    /// Base URL without trailing slash.
    pub url: String,
}

/// `192.168.1.10` → `192-168-1-10`; `2a01:e0a::1` → `2a01-e0a--1`. `None` when
/// `address` is not an IP address.
pub fn encode_ip_label(address: &str) -> Option<String> {
    match address.parse::<IpAddr>().ok()? {
        IpAddr::V4(ip) => Some(ip.to_string().replace('.', "-")),
        IpAddr::V6(ip) => Some(ipv6_canonical(&ip).replace(':', "-")),
    }
}

/// RFC 5952 text of an IPv6 address, always in hex groups like the WHATWG URL
/// serializer (Rust's `Display` writes IPv4-mapped addresses with dots).
fn ipv6_canonical(ip: &Ipv6Addr) -> String {
    let segments = ip.segments();
    // The first longest run of at least two zero groups is compressed.
    let (mut best_start, mut best_len) = (0, 0);
    let mut index = 0;
    while index < 8 {
        if segments[index] == 0 {
            let start = index;
            while index < 8 && segments[index] == 0 {
                index += 1;
            }
            if index - start > best_len {
                (best_start, best_len) = (start, index - start);
            }
        } else {
            index += 1;
        }
    }
    let hex = |range: &[u16]| {
        range
            .iter()
            .map(|s| format!("{s:x}"))
            .collect::<Vec<_>>()
            .join(":")
    };
    if best_len < 2 {
        return hex(&segments);
    }
    format!(
        "{}::{}",
        hex(&segments[..best_start]),
        hex(&segments[best_start + best_len..])
    )
}

/// `<ip-encoded>.<label>.<zone>`.
pub fn direct_hostname(direct: &ServerDirect, address: &str) -> Option<String> {
    Some(format!(
        "{}.{}.{}",
        encode_ip_label(address)?,
        direct.label,
        direct.zone
    ))
}

/// `https://<ip-encoded>.<label>.<zone>[:port]`.
pub fn direct_url(direct: &ServerDirect, address: &str) -> Option<String> {
    let port = if direct.port == 443 {
        String::new()
    } else {
        format!(":{}", direct.port)
    };
    Some(format!(
        "https://{}{port}",
        direct_hostname(direct, address)?
    ))
}

/// Candidates in preference order: LAN, then global IPv6, then public IPv4. Addresses
/// that are not IPs and duplicates are skipped.
pub fn direct_candidates(direct: &ServerDirect) -> Vec<DirectCandidate> {
    let mut candidates: Vec<DirectCandidate> = Vec::new();
    let addresses = &direct.addresses;
    let all = addresses
        .lan
        .iter()
        .map(|a| (CandidateKind::Lan, a))
        .chain(addresses.ipv6.iter().map(|a| (CandidateKind::Ipv6, a)))
        .chain(addresses.ipv4.iter().map(|a| (CandidateKind::Ipv4, a)));
    for (kind, address) in all {
        if candidates.iter().any(|c| &c.address == address) {
            continue;
        }
        if let Some(url) = direct_url(direct, address) {
            candidates.push(DirectCandidate {
                kind,
                address: address.clone(),
                url,
            });
        }
    }
    candidates
}

/// A server's custom domain, served over HTTPS by its own reverse proxy.
pub fn domain_candidate(domain: &str, port: Option<u16>) -> DirectCandidate {
    DirectCandidate {
        kind: CandidateKind::Domain,
        address: domain.to_owned(),
        url: domain_url(domain, port).map_or_else(
            || format!("https://{domain}"),
            |url| url.as_str().trim_end_matches('/').to_owned(),
        ),
    }
}

/// The URL of a domain as the user typed it: a name or an IP address (an IPv6 one with
/// or without its brackets), maybe with its scheme or its port. `port` is the one it is
/// at when it says none. `None` when it does not read.
fn domain_url(domain: &str, port: Option<u16>) -> Option<Url> {
    let domain = domain.trim();
    let mut url = if domain.contains("://") {
        Url::parse(domain)
    } else if domain.parse::<Ipv6Addr>().is_ok() {
        Url::parse(&format!("https://[{domain}]"))
    } else {
        Url::parse(&format!("https://{domain}"))
    }
    .ok()?;
    url.host_str()?;
    // Read in the text: a URL never says the usual port of its scheme.
    let host = domain.split_once("://").map_or(domain, |(_, rest)| rest);
    let host = host.split('/').next().unwrap_or_default();
    let says_port = domain.parse::<Ipv6Addr>().is_err()
        && (host.rsplit_once(':'))
            .is_some_and(|(_, port)| !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()));
    if !says_port && port.is_some() {
        url.set_port(port).ok()?;
    }
    Some(url)
}

/// URL for links meant to leave this device (share, a player on another machine): a
/// public address, never a LAN one. IPv4 first, since recipients may lack IPv6.
pub fn public_direct_url(direct: &ServerDirect) -> Option<String> {
    let public: Vec<_> = direct_candidates(direct)
        .into_iter()
        .filter(|c| c.kind != CandidateKind::Lan && !is_local_host(&c.address))
        .collect();
    public
        .iter()
        .find(|c| c.kind == CandidateKind::Ipv4)
        .or(public.first())
        .map(|c| c.url.clone())
}

/// Public URL of a server: its public direct address, else its custom domain (its
/// `url` for a server registered with one before `domain`). `None` when it has neither,
/// or a domain that names a machine of the home network ([`is_local_host`]).
pub fn public_server_url(server: &CloudServer) -> Option<String> {
    let direct = server.direct.as_ref().and_then(public_direct_url);
    direct.or_else(|| {
        let domain = (server.domain.as_deref()).filter(|domain| !domain.is_empty());
        let url = domain_url(domain.unwrap_or(&server.url), server.port)?;
        let public = !is_local_host(url.host_str()?);
        public.then(|| url.as_str().trim_end_matches('/').to_owned())
    })
}

/// Whether `host` (a name or an IP address, without a port) is only known on the home
/// network, or a private one: a private, link-local or loopback address, one shared by a
/// carrier's or a VPN's users (100.64.0.0/10), a name without a dot, or one of the
/// suffixes routers and mDNS use.
pub fn is_local_host(host: &str) -> bool {
    let host = host.trim_matches(['[', ']']).trim_end_matches('.');
    // An IPv4 address written as an IPv6 one is itself.
    match host.parse::<IpAddr>().map(|ip| ip.to_canonical()) {
        Ok(IpAddr::V4(ip)) => {
            let shared = ip.octets()[0] == 100 && (64..128).contains(&ip.octets()[1]);
            ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || ip.is_unspecified()
                || shared
        }
        Ok(IpAddr::V6(ip)) => {
            ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_unique_local()
                || ip.is_unicast_link_local()
        }
        Err(_) => {
            let host = host.to_ascii_lowercase();
            let local = [
                ".local",
                ".lan",
                ".home",
                ".internal",
                ".home.arpa",
                ".localhost",
            ];
            !host.contains('.') || local.iter().any(|suffix| host.ends_with(suffix))
        }
    }
}

/// Every address of a server, best first: direct HTTPS candidates, then the custom
/// domain. A `preferred` URL (the last one that worked, cached by the app) goes first.
pub fn server_candidates(server: &CloudServer, preferred: Option<&str>) -> Vec<DirectCandidate> {
    let mut candidates = server
        .direct
        .as_ref()
        .map(direct_candidates)
        .unwrap_or_default();
    if let Some(domain) = server.domain.as_deref().filter(|d| !d.is_empty()) {
        candidates.push(domain_candidate(domain, server.port));
    }
    if let Some(preferred) = preferred {
        // Stable: the others keep their order.
        candidates.sort_by_key(|c| c.url != preferred);
    }
    candidates
}

/// Which of `server`'s addresses `base_url` is: the kind of the candidate it is, or,
/// for the server's own URL (the fallback when none answers), its custom domain.
/// `None` for an address the cloud does not list.
pub fn candidate_kind(server: &CloudServer, base_url: &str) -> Option<CandidateKind> {
    // `:443` and a trailing slash change nothing.
    let normal = |url: &str| {
        let url = url.trim_end_matches('/');
        url.strip_suffix(":443").unwrap_or(url).to_owned()
    };
    let base = normal(base_url);
    if let Some(candidate) = server_candidates(server, None)
        .into_iter()
        .find(|c| normal(&c.url) == base)
    {
        return Some(candidate.kind);
    }
    let own = (!server.url.is_empty()).then(|| domain_candidate(&server.url, server.port));
    own.filter(|own| normal(&own.url) == base)
        .map(|_| CandidateKind::Domain)
}

/// Probe timing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProbeOptions {
    /// Overall deadline.
    pub timeout: std::time::Duration,
    /// How long a success waits for a more preferred candidate that is still pending.
    /// Keeps LAN ahead of a public address that happens to answer a few ms sooner.
    pub preference_window: std::time::Duration,
}

impl Default for ProbeOptions {
    fn default() -> Self {
        ProbeOptions {
            timeout: std::time::Duration::from_millis(2_500),
            preference_window: std::time::Duration::from_millis(150),
        }
    }
}

/// Pings every candidate at once with `ping` (true: it answered). A success wins as
/// soon as every more preferred candidate (earlier in the list) has failed, or after
/// `preference_window` otherwise; the best success so far is used. `None` when none
/// answers before `timeout`. Port of `probeDirectCandidates`.
#[cfg(feature = "http")]
pub async fn probe_candidates_with<F, Fut>(
    candidates: &[DirectCandidate],
    options: ProbeOptions,
    ping: F,
) -> Option<DirectCandidate>
where
    F: Fn(&DirectCandidate) -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    use futures_timer::Delay;
    use futures_util::StreamExt;
    use futures_util::future::{Either, select};
    use futures_util::stream::FuturesUnordered;

    if candidates.is_empty() {
        return None;
    }
    let mut pending: FuturesUnordered<_> = candidates
        .iter()
        .enumerate()
        .map(|(index, candidate)| {
            let answer = ping(candidate);
            async move { (index, answer.await) }
        })
        .collect();
    // Per candidate: None = pending, Some(true) = answered, Some(false) = failed.
    let mut outcome: Vec<Option<bool>> = vec![None; candidates.len()];
    let best = |outcome: &[Option<bool>]| {
        outcome
            .iter()
            .position(|o| *o == Some(true))
            .map(|i| candidates[i].clone())
    };
    let mut deadline = Delay::new(options.timeout);
    let mut grace: Option<Delay> = None;

    loop {
        let timers = async {
            match grace.as_mut() {
                Some(grace) => {
                    select(&mut deadline, grace).await;
                }
                None => (&mut deadline).await,
            }
        };
        let answer = match select(pending.next(), Box::pin(timers)).await {
            Either::Left((answer, _)) => answer,
            Either::Right(_) => return best(&outcome),
        };
        let Some((index, ok)) = answer else {
            return best(&outcome);
        };
        outcome[index] = Some(ok);

        match outcome.iter().position(|o| *o == Some(true)) {
            None if outcome.iter().all(|o| *o == Some(false)) => return None,
            None => {}
            Some(first) if outcome[..first].iter().all(|o| *o == Some(false)) => {
                return Some(candidates[first].clone());
            }
            Some(_) => {
                grace.get_or_insert_with(|| Delay::new(options.preference_window));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cloud::ServerDirectAddresses;

    fn direct() -> ServerDirect {
        ServerDirect {
            label: "abc".into(),
            zone: "redseat.direct".into(),
            port: 8443,
            addresses: ServerDirectAddresses {
                lan: vec!["192.168.1.10".into(), "not-an-ip".into()],
                ipv4: Some("203.0.113.5".into()),
                ipv6: vec!["2a01:e0a:0:0::1".into(), "192.168.1.10".into()],
            },
            updated_at: 0,
        }
    }

    #[test]
    fn encodes_ip_labels() {
        assert_eq!(encode_ip_label("192.168.1.10").unwrap(), "192-168-1-10");
        assert_eq!(encode_ip_label("2A01:E0A:0:0::1").unwrap(), "2a01-e0a--1");
        assert_eq!(encode_ip_label("::ffff:1.2.3.4").unwrap(), "--ffff-102-304");
        assert_eq!(encode_ip_label("1:0:0:2:0:0:0:3").unwrap(), "1-0-0-2--3");
        assert_eq!(
            encode_ip_label("1:2:3:4:5:6:0:8").unwrap(),
            "1-2-3-4-5-6-0-8"
        );
        assert_eq!(encode_ip_label("01.2.3.4"), None);
        assert_eq!(encode_ip_label("example.org"), None);
    }

    #[test]
    fn orders_candidates_lan_ipv6_ipv4() {
        let urls: Vec<_> = direct_candidates(&direct())
            .into_iter()
            .map(|c| (c.kind, c.url))
            .collect();
        assert_eq!(
            urls,
            vec![
                (
                    CandidateKind::Lan,
                    "https://192-168-1-10.abc.redseat.direct:8443".to_owned()
                ),
                (
                    CandidateKind::Ipv6,
                    "https://2a01-e0a--1.abc.redseat.direct:8443".to_owned()
                ),
                (
                    CandidateKind::Ipv4,
                    "https://203-0-113-5.abc.redseat.direct:8443".to_owned()
                ),
            ]
        );
        assert_eq!(
            public_direct_url(&direct()).unwrap(),
            "https://203-0-113-5.abc.redseat.direct:8443"
        );
    }

    #[test]
    fn tells_which_address_a_base_url_is() {
        let server = CloudServer {
            id: "srv".into(),
            name: None,
            url: "media.example.org".into(),
            port: Some(8443),
            local: None,
            direct: Some(direct()),
            domain: None,
            member: Some(true),
            uid: None,
        };
        let kind = |url| candidate_kind(&server, url);
        assert_eq!(
            kind("https://192-168-1-10.abc.redseat.direct:8443/"),
            Some(CandidateKind::Lan)
        );
        assert_eq!(
            kind("https://203-0-113-5.abc.redseat.direct:8443"),
            Some(CandidateKind::Ipv4)
        );
        // The server's own URL, reached when no candidate answers.
        assert_eq!(
            kind("https://media.example.org:8443"),
            Some(CandidateKind::Domain)
        );
        assert_eq!(kind("https://elsewhere.example.org"), None);

        let on_443 = CloudServer {
            port: None,
            direct: None,
            domain: Some("media.example.org".into()),
            ..server.clone()
        };
        assert_eq!(
            candidate_kind(&on_443, "https://media.example.org:443"),
            Some(CandidateKind::Domain)
        );
    }

    #[test]
    fn a_public_url_is_never_of_the_home_network() {
        let server = |url: &str, domain: Option<&str>, direct: Option<ServerDirect>| CloudServer {
            id: "srv".into(),
            name: None,
            url: url.into(),
            port: Some(8443),
            local: None,
            direct,
            domain: domain.map(str::to_owned),
            member: None,
            uid: None,
        };
        let public = |url, domain, direct| public_server_url(&server(url, domain, direct));
        assert_eq!(
            public("", None, Some(direct())).as_deref(),
            Some("https://203-0-113-5.abc.redseat.direct:8443")
        );
        let mut lan_only = direct();
        lan_only.addresses.ipv4 = None;
        lan_only.addresses.ipv6.clear();
        assert_eq!(public("", None, Some(lan_only.clone())), None);
        for (url, domain) in [
            ("", Some("media.example.org")),
            ("media.example.org", None),
            ("media.example.org", Some("")),
        ] {
            let url = public(url, domain, Some(lan_only.clone()));
            assert_eq!(url.as_deref(), Some("https://media.example.org:8443"));
        }
        // As typed: an IPv6 address, a scheme, a port, spaces.
        for (domain, url) in [
            ("2a01:e0a::1", "https://[2a01:e0a::1]:8443"),
            ("[2a01:e0a::1]", "https://[2a01:e0a::1]:8443"),
            (
                "https://media.example.org/",
                "https://media.example.org:8443",
            ),
            (" media.example.org ", "https://media.example.org:8443"),
            ("media.example.org:9000", "https://media.example.org:9000"),
            ("media.example.org:443", "https://media.example.org"),
        ] {
            assert_eq!(public("", Some(domain), None).as_deref(), Some(url));
            assert_eq!(domain_candidate(domain, Some(8443)).url, url);
        }
        assert_eq!(public("", Some("not a host"), None), None);
        for local in [
            "192.168.1.10",
            "192.168.1.10:8443",
            "[fe80::1]",
            "[::ffff:192.168.1.10]",
            "100.64.0.10",
            "nas",
            "nas.local",
            "nas.local:8443",
            "NAS.lan.",
        ] {
            assert_eq!(public("", Some(local), None), None, "{local}");
        }
        assert!(!is_local_host("2a01:e0a::1") && !is_local_host("203.0.113.5"));
    }

    #[test]
    fn adds_the_domain_and_puts_the_preferred_url_first() {
        let server = CloudServer {
            id: "srv".into(),
            name: None,
            url: "media.example.org".into(),
            port: Some(443),
            local: None,
            direct: Some(direct()),
            domain: Some("media.example.org".into()),
            member: Some(true),
            uid: None,
        };
        let candidates = server_candidates(&server, Some("https://media.example.org"));
        assert_eq!(candidates.len(), 4);
        assert_eq!(candidates[0].kind, CandidateKind::Domain);
        assert_eq!(candidates[1].kind, CandidateKind::Lan);
        assert_eq!(candidates[3].kind, CandidateKind::Ipv4);
        assert_eq!(
            domain_candidate("a.org", Some(8443)).url,
            "https://a.org:8443"
        );
    }

    #[cfg(feature = "http")]
    mod probe {
        use super::*;
        use std::time::Duration;

        fn candidates() -> Vec<DirectCandidate> {
            direct_candidates(&direct())
        }

        /// `(answers, delay in ms)` per candidate index.
        async fn run(plan: Vec<(bool, u64)>, options: ProbeOptions) -> Option<CandidateKind> {
            let candidates = candidates();
            probe_candidates_with(&candidates, options, |candidate| {
                let index = candidates.iter().position(|c| c == candidate).unwrap();
                let (ok, delay) = plan[index];
                async move {
                    futures_timer::Delay::new(Duration::from_millis(delay)).await;
                    ok
                }
            })
            .await
            .map(|c| c.kind)
        }

        #[tokio::test]
        async fn the_first_preferred_success_wins_at_once() {
            let winner = run(
                vec![(true, 10), (true, 1), (true, 1)],
                ProbeOptions {
                    preference_window: Duration::from_secs(5),
                    ..Default::default()
                },
            )
            .await;
            assert_eq!(winner, Some(CandidateKind::Lan));
        }

        #[tokio::test]
        async fn a_less_preferred_success_wins_after_the_window() {
            let winner = run(
                vec![(true, 2_000), (false, 1), (true, 1)],
                ProbeOptions {
                    preference_window: Duration::from_millis(50),
                    ..Default::default()
                },
            )
            .await;
            assert_eq!(winner, Some(CandidateKind::Ipv4));
        }

        #[tokio::test]
        async fn a_success_wins_when_all_preferred_failed() {
            let winner = run(
                vec![(false, 1), (false, 5), (true, 10)],
                ProbeOptions {
                    preference_window: Duration::from_secs(5),
                    ..Default::default()
                },
            )
            .await;
            assert_eq!(winner, Some(CandidateKind::Ipv4));
        }

        #[tokio::test]
        async fn none_when_all_fail_or_time_out() {
            let all_fail = run(vec![(false, 1), (false, 1), (false, 1)], Default::default()).await;
            assert_eq!(all_fail, None);
            let too_slow = run(
                vec![(true, 2_000), (true, 2_000), (true, 2_000)],
                ProbeOptions {
                    timeout: Duration::from_millis(30),
                    ..Default::default()
                },
            )
            .await;
            assert_eq!(too_slow, None);
        }
    }
}
