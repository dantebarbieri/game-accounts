//! Hostile-endpoint validation and best-effort, encrypted Web Push delivery.
//!
//! Subscription persistence, rate limits, and failure counting belong to the caller.
use std::{
    future::Future,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    time::Duration,
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::{Client, ClientBuilder, StatusCode, redirect::Policy};
use serde::Serialize;
use thiserror::Error;
use url::{Host, Url};
use web_push::{
    ContentEncoding, SubscriptionInfo, VapidSignatureBuilder, WebPushMessage, WebPushMessageBuilder,
};

const EXACT_HOSTS: &[&str] = &[
    "fcm.googleapis.com",
    "updates.push.services.mozilla.com",
    "web.push.apple.com",
];
const WNS_SUFFIX: &str = ".notify.windows.com";
const SEND_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Error)]
pub enum PushError {
    #[error("invalid push endpoint")]
    InvalidEndpoint,
    #[error("push endpoint has no globally routable address")]
    NoGlobalAddress,
    #[error("push endpoint lookup failed")]
    Dns(#[source] std::io::Error),
    #[error("push delivery timed out")]
    Timeout,
    #[error("push encryption or VAPID signing failed")]
    Encryption(#[from] web_push::WebPushError),
    #[error("push payload serialization failed")]
    Payload(#[from] serde_json::Error),
    // Do not expose reqwest's URL-bearing error in Display: endpoints contain secrets.
    #[error("push transport failed")]
    Transport(#[source] reqwest::Error),
    #[error("push service returned a redirect ({0})")]
    Redirect(StatusCode),
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PushKind {
    YourTurn,
    TimeRunningOut,
    Invite,
}

/// Deliberately excludes game state, arbitrary extra fields and, except for who
/// sent an invite, other players.
#[derive(Clone, Debug, Serialize)]
pub struct Payload {
    pub game: String,
    #[serde(rename = "match")]
    pub match_id: String,
    pub kind: PushKind,
    /// Where the game is, at `/{game}/rooms/{room}`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub room: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
}

/// Pure validation used both at registration and immediately before every send.
pub fn validate(endpoint: &str) -> Result<Url, PushError> {
    if endpoint.len() > 1024
        || endpoint
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace() || b == b'\\')
    {
        return Err(PushError::InvalidEndpoint);
    }
    let mut url = Url::parse(endpoint).map_err(|_| PushError::InvalidEndpoint)?;
    // url normalizes away empty userinfo, so also inspect the original authority.
    let authority = endpoint
        .split_once("://")
        .map(|(_, rest)| rest.split(['/', '?', '#']).next().unwrap_or_default())
        .ok_or(PushError::InvalidEndpoint)?;
    if url.scheme() != "https"
        || authority.contains('@')
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port_or_known_default() != Some(443)
        || url.fragment().is_some()
    {
        return Err(PushError::InvalidEndpoint);
    }
    let host = match url.host() {
        Some(Host::Domain(host)) => host.trim_end_matches('.').to_ascii_lowercase(),
        _ => return Err(PushError::InvalidEndpoint),
    };
    if !EXACT_HOSTS.contains(&host.as_str())
        && !(host.ends_with(WNS_SUFFIX)
            && host.len() > WNS_SUFFIX.len()
            && host.split('.').all(|label| {
                !label.is_empty()
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            }))
    {
        return Err(PushError::InvalidEndpoint);
    }
    url.set_host(Some(&host))
        .map_err(|_| PushError::InvalidEndpoint)?;
    Ok(url)
}

fn v4_in(address: Ipv4Addr, network: [u8; 4], bits: u32) -> bool {
    u32::from(address) >> (32 - bits) == u32::from(Ipv4Addr::from(network)) >> (32 - bits)
}

fn v6_in(address: Ipv6Addr, network: [u16; 8], bits: u32) -> bool {
    u128::from(address) >> (128 - bits) == u128::from(Ipv6Addr::from(network)) >> (128 - bits)
}

fn is_global(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => {
            // Conservatively exclude entire special-purpose allocations, including
            // the few globally reachable exceptions inside those allocations.
            ![
                ([0, 0, 0, 0], 8),
                ([10, 0, 0, 0], 8),
                ([100, 64, 0, 0], 10),
                ([127, 0, 0, 0], 8),
                ([169, 254, 0, 0], 16),
                ([172, 16, 0, 0], 12),
                ([192, 0, 0, 0], 24),
                ([192, 0, 2, 0], 24),
                ([192, 31, 196, 0], 24),
                ([192, 52, 193, 0], 24),
                ([192, 88, 99, 0], 24),
                ([192, 168, 0, 0], 16),
                ([192, 175, 48, 0], 24),
                ([198, 18, 0, 0], 15),
                ([198, 51, 100, 0], 24),
                ([203, 0, 113, 0], 24),
                ([224, 0, 0, 0], 4),
                ([240, 0, 0, 0], 4),
            ]
            .iter()
            .any(|&(network, bits)| v4_in(address, network, bits))
        }
        IpAddr::V6(address) => {
            // Only native global unicast. This also rejects every mapped,
            // compatible, NAT64, local, multicast, and unallocated IPv6 form.
            v6_in(address, [0x2000, 0, 0, 0, 0, 0, 0, 0], 3)
                && ![
                    ([0x2001, 0, 0, 0, 0, 0, 0, 0], 23), // IETF protocol assignments
                    ([0x2001, 0xdb8, 0, 0, 0, 0, 0, 0], 32),
                    ([0x2002, 0, 0, 0, 0, 0, 0, 0], 16), // 6to4 embeds IPv4
                    ([0x2620, 0x4f, 0x8000, 0, 0, 0, 0, 0], 48),
                    ([0x3ffe, 0, 0, 0, 0, 0, 0, 0], 16), // retired 6bone
                    ([0x3fff, 0, 0, 0, 0, 0, 0, 0], 20),
                ]
                .iter()
                .any(|&(network, bits)| v6_in(address, network, bits))
        }
    }
}

fn vetted_addresses(
    addresses: impl IntoIterator<Item = SocketAddr>,
) -> Result<Vec<SocketAddr>, PushError> {
    let addresses: Vec<_> = addresses
        .into_iter()
        .filter(|address| is_global(address.ip()) && address.port() == 443)
        .collect();
    if addresses.is_empty() {
        Err(PushError::NoGlobalAddress)
    } else {
        Ok(addresses)
    }
}

fn transport_builder(host: &str, addresses: &[SocketAddr]) -> ClientBuilder {
    Client::builder()
        .https_only(true)
        .redirect(Policy::none())
        .no_proxy()
        .timeout(SEND_TIMEOUT)
        // Keep the original URL hostname for SNI/certificate verification.
        // All connection attempts, including fallback, use only vetted answers.
        .resolve_to_addrs(host, addresses)
}

fn encrypted_message(
    endpoint: &Url,
    p256dh: &str,
    auth: &str,
    private_key: &str,
    subject: &str,
    payload: &Payload,
) -> Result<WebPushMessage, PushError> {
    let subscription = SubscriptionInfo::new(endpoint.as_str(), p256dh, auth);
    let private_key = private_key.trim();
    let mut signature = if private_key.starts_with("-----BEGIN ") {
        VapidSignatureBuilder::from_pem(private_key.as_bytes(), &subscription)?
    } else {
        // web-push's raw-key parser panics on decoded lengths other than 32.
        if private_key.len() != 43
            || URL_SAFE_NO_PAD
                .decode(private_key)
                .map_or(true, |key| key.len() != 32)
        {
            return Err(PushError::Encryption(
                web_push::WebPushError::InvalidCryptoKeys,
            ));
        }
        VapidSignatureBuilder::from_base64(private_key, &subscription)?
    };
    signature.add_claim("sub", subject);
    let content = serde_json::to_vec(payload)?;
    let mut message = WebPushMessageBuilder::new(&subscription);
    message.set_ttl(12 * 60 * 60);
    message.set_vapid_signature(signature.build()?);
    message.set_payload(ContentEncoding::Aes128Gcm, &content);
    Ok(message.build()?)
}

async fn deliver(
    client: Client,
    endpoint: Url,
    message: WebPushMessage,
) -> Result<StatusCode, PushError> {
    let request = web_push::request_builder::build_request::<Vec<u8>>(message);
    let (parts, body) = request.into_parts();
    // web-push uses http 0.2 while reqwest uses http 1.x.
    let mut request = client.post(endpoint).body(body);
    for (name, value) in &parts.headers {
        request = request.header(name.as_str(), value.as_bytes());
    }
    let response = request
        .send()
        .await
        .map_err(|error| PushError::Transport(error.without_url()))?;
    let status = response.status();
    // Read zero response-body bytes, strictly below the 4 KiB limit. Only status
    // is useful; an untrusted, unbounded, or stalled response body is irrelevant.
    drop(response);
    if status.is_redirection() {
        Err(PushError::Redirect(status))
    } else {
        Ok(status)
    }
}

/// Sends RFC 8291 aes128gcm Web Push with RFC 8292 VAPID authentication.
///
/// The private key is URL-safe unpadded base64 (raw P-256 scalar), or PEM.
/// Returns non-redirect HTTP statuses, including 404/410, for caller-owned
/// subscription deletion and consecutive-failure accounting. Non-2xx is not
/// successful delivery. No endpoint, key, payload, or response body is logged.
pub async fn send(
    endpoint: &str,
    p256dh: &str,
    auth: &str,
    private_key: &str,
    subject: &str,
    payload: &Payload,
) -> Result<StatusCode, PushError> {
    let endpoint = validate(endpoint)?;
    send_with_resolver(
        endpoint,
        p256dh,
        auth,
        private_key,
        subject,
        payload,
        |host| async move {
            tokio::net::lookup_host((host.as_str(), 443))
                .await
                .map(|addresses| addresses.collect())
        },
    )
    .await
}

async fn send_with_resolver<R, F>(
    endpoint: Url,
    p256dh: &str,
    auth: &str,
    private_key: &str,
    subject: &str,
    payload: &Payload,
    resolver: R,
) -> Result<StatusCode, PushError>
where
    R: FnOnce(String) -> F,
    F: Future<Output = Result<Vec<SocketAddr>, std::io::Error>>,
{
    // The outer deadline covers DNS as well as connection and response headers.
    tokio::time::timeout(SEND_TIMEOUT, async {
        let host = endpoint.host_str().ok_or(PushError::InvalidEndpoint)?;
        let addresses = vetted_addresses(resolver(host.to_owned()).await.map_err(PushError::Dns)?)?;
        let message = encrypted_message(&endpoint, p256dh, auth, private_key, subject, payload)?;
        let client = transport_builder(host, &addresses)
            .build()
            .map_err(|error| PushError::Transport(error.without_url()))?;
        deliver(client, endpoint, message).await
    })
    .await
    .map_err(|_| PushError::Timeout)?
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    #[test]
    fn endpoint_allowlist_and_normalization() {
        for endpoint in [
            "https://fcm.googleapis.com/a?token=secret",
            "https://updates.push.services.mozilla.com/wpush/v2/a",
            "https://web.push.apple.com/a",
            "https://wns2.notify.windows.com/a",
            "https://a.b.notify.windows.com/a",
            "https://FCM.GOOGLEAPIS.COM.:443/a",
        ] {
            assert!(validate(endpoint).is_ok(), "{endpoint}");
        }
        assert_eq!(
            validate("https://FCM.GOOGLEAPIS.COM.:443/a")
                .unwrap()
                .as_str(),
            "https://fcm.googleapis.com/a"
        );
        let prefix = "https://fcm.googleapis.com/";
        assert!(validate(&format!("{prefix}{}", "a".repeat(1024 - prefix.len()))).is_ok());
        assert!(validate(&format!("{prefix}{}", "a".repeat(1025 - prefix.len()))).is_err());
    }

    #[test]
    fn rejects_hostile_endpoint_matrix() {
        for endpoint in [
            "http://fcm.googleapis.com/a",
            "https://fcm.googleapis.com:444/a",
            "https://user@fcm.googleapis.com/a",
            "https://:password@fcm.googleapis.com/a",
            "https://@fcm.googleapis.com/a",
            "https://fcm.googleapis.com@127.0.0.1/a",
            "https://fcm.googleapis.com.evil.com/a",
            "https://evilfcm.googleapis.com/a",
            "https://sub.fcm.googleapis.com/a",
            "https://notify.windows.com/a",
            "https://evilnotify.windows.com/a",
            "https://x.notify.windows.com.evil.com/a",
            "https://.notify.windows.com/a",
            "https://x..notify.windows.com/a",
            "https://x%2f.notify.windows.com/a",
            "https://localhost/a",
            "https://127.0.0.1/a",
            "https://2130706433/a",
            "https://0x7f000001/a",
            "https://[::1]/a",
            "https://[::ffff:127.0.0.1]/a",
            "https://fcm.googleapis.com/a#fragment",
            "https://fcm.googleapis.com\\@evil.com/a",
            "https://fcm.googlea\npis.com/a",
            " https://fcm.googleapis.com/a",
            "//fcm.googleapis.com/a",
            "not a URL",
        ] {
            assert!(validate(endpoint).is_err(), "{endpoint}");
        }
    }

    #[test]
    fn rejects_special_address_matrix() {
        for address in [
            "0.0.0.0",
            "0.1.2.3",
            "10.0.0.1",
            "100.64.0.0",
            "100.127.255.255",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "172.31.255.255",
            "192.0.0.9",
            "192.0.2.1",
            "192.31.196.1",
            "192.52.193.1",
            "192.88.99.1",
            "192.168.1.1",
            "192.175.48.1",
            "198.18.0.1",
            "198.19.255.255",
            "198.51.100.1",
            "203.0.113.1",
            "224.0.0.1",
            "239.255.255.255",
            "240.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::127.0.0.1",
            "::8.8.8.8",
            "::ffff:127.0.0.1",
            "::ffff:8.8.8.8",
            "::ffff:0:127.0.0.1",
            "64:ff9b::a9fe:a9fe",
            "64:ff9b:1::1",
            "100::1",
            "2001::1",
            "2001:2::1",
            "2001:10::1",
            "2001:20::1",
            "2001:db8::1",
            "2002:7f00:1::1",
            "2620:4f:8000::1",
            "3ffe::1",
            "3fff::1",
            "3fff:fff::1",
            "4000::1",
            "5f00::1",
            "fc00::1",
            "fdff::1",
            "fe80::1",
            "fec0::1",
            "ff02::1",
        ] {
            assert!(!is_global(address.parse().unwrap()), "{address}");
        }
    }

    #[test]
    fn accepts_global_addresses_and_filters_mixed_dns_answers() {
        for address in [
            "1.1.1.1",
            "8.8.8.8",
            "100.63.255.255",
            "100.128.0.0",
            "172.15.255.255",
            "172.32.0.0",
            "198.17.255.255",
            "198.20.0.0",
            "2001:4860:4860::8888",
            "2606:4700:4700::1111",
            "2a00:1450::1",
        ] {
            assert!(is_global(address.parse().unwrap()), "{address}");
        }
        let answers = [
            "127.0.0.1:443",
            "169.254.169.254:443",
            "[::ffff:8.8.8.8]:443",
            "8.8.8.8:443",
            "[2606:4700:4700::1111]:443",
            "1.1.1.1:80",
        ]
        .map(|address| address.parse::<SocketAddr>().unwrap());
        assert_eq!(vetted_addresses(answers).unwrap(), answers[3..5]);
        assert!(matches!(
            vetted_addresses(answers[..3].iter().copied()),
            Err(PushError::NoGlobalAddress)
        ));
        assert!(vetted_addresses([]).is_err());
    }

    fn message() -> WebPushMessage {
        // Synthetic test-only key material; no production/browser credentials.
        let private_key = URL_SAFE_NO_PAD.encode([1_u8; 32]);
        let public_key = VapidSignatureBuilder::from_base64_no_sub(&private_key)
            .unwrap()
            .get_public_key();
        encrypted_message(
            &validate("https://fcm.googleapis.com/test").unwrap(),
            &URL_SAFE_NO_PAD.encode(public_key),
            &URL_SAFE_NO_PAD.encode([2_u8; 16]),
            &private_key,
            "https://accounts.danteb.com",
            &Payload {
                game: "stratego".into(),
                match_id: "match-1".into(),
                kind: PushKind::YourTurn,
                room: None,
                from: None,
            },
        )
        .unwrap()
    }

    #[test]
    fn builds_encrypted_minimal_payload_with_vapid_subject() {
        let request = web_push::request_builder::build_request::<Vec<u8>>(message());
        assert_eq!(request.headers()["content-encoding"], "aes128gcm");
        let authorization = request.headers()["authorization"].to_str().unwrap();
        let token = authorization
            .strip_prefix("vapid t=")
            .unwrap()
            .split(',')
            .next()
            .unwrap();
        let claims: serde_json::Value = serde_json::from_slice(
            &URL_SAFE_NO_PAD
                .decode(token.split('.').nth(1).unwrap())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(claims["aud"], "https://fcm.googleapis.com");
        assert_eq!(claims["sub"], "https://accounts.danteb.com");
        assert!(
            !request
                .body()
                .windows(b"match-1".len())
                .any(|part| part == b"match-1")
        );
        assert!(request.body().len() > 86);
        assert_eq!(
            serde_json::to_value(Payload {
                game: "stratego".into(),
                match_id: "m".into(),
                kind: PushKind::TimeRunningOut,
                room: None,
                from: None,
            })
            .unwrap(),
            serde_json::json!({"game": "stratego", "match": "m", "kind": "time_running_out"})
        );
        assert_eq!(
            serde_json::to_value(Payload {
                game: "stratego".into(),
                match_id: "m".into(),
                kind: PushKind::YourTurn,
                room: Some("AB-12".into()),
                from: None,
            })
            .unwrap(),
            serde_json::json!({"game": "stratego", "match": "m", "kind": "your_turn", "room": "AB-12"})
        );
    }

    #[test]
    fn malformed_raw_vapid_keys_return_errors_without_panicking() {
        let payload = Payload {
            game: "g".into(),
            match_id: "m".into(),
            kind: PushKind::YourTurn,
            room: None,
            from: None,
        };
        for key in [
            String::new(),
            URL_SAFE_NO_PAD.encode([1_u8; 31]),
            URL_SAFE_NO_PAD.encode([1_u8; 33]),
            URL_SAFE_NO_PAD.encode([0_u8; 32]),
            "!".repeat(43),
        ] {
            assert!(matches!(
                encrypted_message(
                    &validate("https://fcm.googleapis.com/test").unwrap(),
                    "",
                    "",
                    &key,
                    "https://accounts.danteb.com",
                    &payload,
                ),
                Err(PushError::Encryption(_))
            ));
        }
    }

    #[tokio::test]
    async fn pinned_resolution_does_not_follow_redirect_or_read_body() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = vec![0; 8192];
            let size = socket.read(&mut request).await.unwrap();
            assert!(String::from_utf8_lossy(&request[..size]).contains("host: fcm.googleapis.com"));
            // Never provide this declared body. Delivery must finish on headers.
            socket.write_all(format!(
                "HTTP/1.1 302 Found\r\nLocation: http://fcm.googleapis.com:{}/redirected\r\nContent-Length: 1000000000\r\n\r\n",
                address.port()
            ).as_bytes()).await.unwrap();
            assert!(
                tokio::time::timeout(Duration::from_millis(200), listener.accept())
                    .await
                    .is_err()
            );
        });
        // Local HTTP is enabled only on this private test builder, avoiding a
        // certificate dependency. Production always enforces HTTPS and vetting.
        let client = transport_builder("fcm.googleapis.com", &[address])
            .https_only(false)
            .build()
            .unwrap();
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            deliver(
                client,
                Url::parse(&format!(
                    "http://fcm.googleapis.com:{}/test",
                    address.port()
                ))
                .unwrap(),
                message(),
            ),
        )
        .await
        .unwrap();
        assert!(matches!(
            result,
            Err(PushError::Redirect(StatusCode::FOUND))
        ));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn preserves_status_for_subscription_failure_policy() {
        for expected in [201, 404, 410, 503] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buffer = [0; 8192];
                let count = socket.read(&mut buffer).await.unwrap();
                assert!(count > 0);
                socket
                    .write_all(
                        format!("HTTP/1.1 {expected} Test\r\nContent-Length: 0\r\n\r\n").as_bytes(),
                    )
                    .await
                    .unwrap();
            });
            let client = transport_builder("fcm.googleapis.com", &[address])
                .https_only(false)
                .build()
                .unwrap();
            let status = deliver(
                client,
                Url::parse(&format!(
                    "http://fcm.googleapis.com:{}/test",
                    address.port()
                ))
                .unwrap(),
                message(),
            )
            .await
            .unwrap();
            assert_eq!(status.as_u16(), expected);
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn send_revalidates_before_dns_or_key_processing() {
        let result = send(
            "https://127.0.0.1/internal",
            "",
            "",
            "",
            "",
            &Payload {
                game: "g".into(),
                match_id: "m".into(),
                kind: PushKind::YourTurn,
                room: None,
                from: None,
            },
        )
        .await;
        assert!(matches!(result, Err(PushError::InvalidEndpoint)));
    }

    #[tokio::test]
    async fn injected_resolver_rejects_rebinding_and_empty_answers_before_encryption() {
        let payload = Payload {
            game: "g".into(),
            match_id: "m".into(),
            kind: PushKind::YourTurn,
            room: None,
            from: None,
        };
        for answers in [
            vec![],
            vec!["127.0.0.1:443", "[::ffff:169.254.169.254]:443"],
            vec!["10.0.0.1:443", "[::127.0.0.1]:443"],
        ] {
            let result = send_with_resolver(
                validate("https://fcm.googleapis.com/test").unwrap(),
                "",
                "",
                "",
                "",
                &payload,
                |host| async move {
                    assert_eq!(host, "fcm.googleapis.com");
                    Ok(answers
                        .into_iter()
                        .map(|address| address.parse().unwrap())
                        .collect())
                },
            )
            .await;
            assert!(matches!(result, Err(PushError::NoGlobalAddress)));
        }
        let result = send_with_resolver(
            validate("https://fcm.googleapis.com/test").unwrap(),
            "",
            "",
            "",
            "",
            &payload,
            |_| async { Err(std::io::Error::other("synthetic DNS failure")) },
        )
        .await;
        assert!(matches!(result, Err(PushError::Dns(_))));
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let result = send_with_resolver(
            validate("https://fcm.googleapis.com/test").unwrap(),
            "",
            "",
            "",
            "",
            &payload,
            |_| {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                async {
                    Ok(vec![
                        "127.0.0.1:443".parse().unwrap(),
                        "8.8.8.8:443".parse().unwrap(),
                    ])
                }
            },
        )
        .await;
        // A public answer survives filtering and reaches key validation; the
        // resolver cannot be called again between vetting and connection.
        assert!(matches!(result, Err(PushError::Encryption(_))));
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }
}
