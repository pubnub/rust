//! Live TLS handshake tests against `ps.pndsn.com` (CLEN-4077).
//!
//! These tests need network access to `ps.pndsn.com:443`. Run them with:
//!
//! ```shell
//! cargo test --features full --test tls_handshake -- --nocapture
//! ```
//!
//! They run as part of `cargo test --features full` like the other live
//! `integration` tests. Use `cargo test --features full --lib` (or
//! `--skip`) to run without network.
//!
//! Each test builds its own rustls `ClientConfig` with an explicit
//! `aws-lc-rs` provider, connects with `tokio-rustls`, and reads the
//! negotiated protocol version, key exchange group and ALPN protocol from the
//! rustls connection. No proxy or packet capture is involved.
//!
//! The only test that touches the process-wide rustls default provider is
//! [`sdk_default_transport_installs_hybrid_provider_and_publishes`]. The
//! other tests do not use the default provider, so test order does not
//! matter.
#![cfg(not(target_arch = "wasm32"))]

mod common;

use common::{with_retry, HOST};
use rustls::{
    crypto::{aws_lc_rs, CryptoProvider, SupportedKxGroup},
    pki_types::ServerName,
    version::{TLS12, TLS13},
    ClientConfig, NamedGroup, ProtocolVersion, RootCertStore, SupportedProtocolVersion,
};
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};
use tokio_rustls::TlsConnector;

const IO_TIMEOUT: Duration = Duration::from_secs(15);

/// Parameters negotiated in a completed handshake.
#[derive(Debug)]
struct Negotiated {
    version: ProtocolVersion,
    group: NamedGroup,
    alpn: Option<Vec<u8>>,
    /// HTTP status line of `GET /time/0`, when HTTP/1.1 was negotiated.
    http_status: Option<String>,
}

impl Negotiated {
    fn alpn_str(&self) -> String {
        self.alpn
            .as_deref()
            .map(|alpn| String::from_utf8_lossy(alpn).into_owned())
            .unwrap_or_else(|| "<none>".into())
    }
}

/// OS trust store, the same source of roots that the SDK uses through
/// reqwest's `rustls-tls-native-roots-no-provider` feature.
fn native_roots() -> RootCertStore {
    let result = rustls_native_certs::load_native_certs();
    let mut store = RootCertStore::empty();
    let (added, _ignored) = store.add_parsable_certificates(result.certs);
    assert!(
        added > 0,
        "no usable root certificates in the OS trust store: {:?}",
        result.errors
    );
    store
}

/// Build a client config with the `aws-lc-rs` provider, optional `kx_groups`
/// override, protocol versions and ALPN protocols.
fn client_config(
    kx_groups: Option<Vec<&'static dyn SupportedKxGroup>>,
    versions: &[&'static SupportedProtocolVersion],
    alpn: &[&[u8]],
) -> Arc<ClientConfig> {
    let mut provider = aws_lc_rs::default_provider();
    if let Some(kx_groups) = kx_groups {
        provider.kx_groups = kx_groups;
    }
    let mut config = ClientConfig::builder_with_provider(Arc::new(provider))
        .with_protocol_versions(versions)
        .expect("provider should support the requested TLS versions")
        .with_root_certificates(native_roots())
        .with_no_client_auth();
    config.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
    Arc::new(config)
}

async fn handshake_once(config: Arc<ClientConfig>) -> Result<Negotiated, String> {
    let tcp = timeout(IO_TIMEOUT, TcpStream::connect((HOST, 443)))
        .await
        .map_err(|_| format!("TCP connect to {HOST}:443 timed out"))?
        .map_err(|err| format!("TCP connect to {HOST}:443 failed: {err}"))?;
    let server_name = ServerName::try_from(HOST).expect("valid DNS name");
    let mut tls = timeout(
        IO_TIMEOUT,
        TlsConnector::from(config).connect(server_name, tcp),
    )
    .await
    .map_err(|_| "TLS handshake timed out".to_string())?
    .map_err(|err| format!("TLS handshake failed: {err}"))?;

    let (_, connection) = tls.get_ref();
    let version = connection
        .protocol_version()
        .ok_or("no protocol version after handshake")?;
    let group = connection
        .negotiated_key_exchange_group()
        .ok_or("no key exchange group after handshake")?
        .name();
    let alpn = connection.alpn_protocol().map(<[u8]>::to_vec);

    // Prove that the session carries application data (HTTP/1.1 only, `h2`
    // needs framing which is out of scope here).
    let http_status = if alpn.as_deref() != Some(b"h2") {
        let request = format!("GET /time/0 HTTP/1.1\r\nHost: {HOST}\r\nConnection: close\r\n\r\n");
        let mut response = Vec::new();
        timeout(IO_TIMEOUT, async {
            tls.write_all(request.as_bytes()).await?;
            tls.read_to_end(&mut response).await
        })
        .await
        .map_err(|_| "HTTP request over TLS timed out".to_string())?
        .map_err(|err| format!("HTTP request over TLS failed: {err}"))?;
        let response = String::from_utf8_lossy(&response);
        Some(response.lines().next().unwrap_or_default().to_string())
    } else {
        None
    };

    Ok(Negotiated {
        version,
        group,
        alpn,
        http_status,
    })
}

async fn handshake(label: &str, config: Arc<ClientConfig>) -> Negotiated {
    let negotiated = with_retry(&format!("{label}: TLS handshake"), || {
        handshake_once(config.clone())
    })
    .await;
    println!(
        "{label}: {HOST} negotiated version={:?} group={:?} alpn={} http={:?}",
        negotiated.version,
        negotiated.group,
        negotiated.alpn_str(),
        negotiated.http_status
    );
    negotiated
}

fn assert_http_ok(label: &str, negotiated: &Negotiated) {
    if let Some(status) = &negotiated.http_status {
        assert!(
            status.starts_with("HTTP/1.1 200"),
            "{label}: unexpected HTTP status line over TLS: {status:?}"
        );
    }
}

/// Acceptance criterion: forced-group handshake asserts X25519MLKEM768.
#[tokio::test]
async fn forced_hybrid_group_negotiates_x25519mlkem768_over_tls13() {
    let label = "forced X25519MLKEM768";
    let config = client_config(
        Some(vec![aws_lc_rs::kx_group::X25519MLKEM768]),
        &[&TLS13],
        &[b"http/1.1"],
    );

    let negotiated = handshake(label, config).await;

    assert_eq!(negotiated.version, ProtocolVersion::TLSv1_3);
    assert_eq!(negotiated.group, NamedGroup::X25519MLKEM768);
    assert_eq!(negotiated.alpn.as_deref(), Some(&b"http/1.1"[..]));
    assert_http_ok(label, &negotiated);
}

/// The provider that the SDK installs (aws-lc-rs defaults, TLS 1.3 + 1.2) and
/// the ALPN list that reqwest sends with `http2` enabled. The server should
/// pick the hybrid group without forcing.
#[tokio::test]
async fn sdk_default_provider_prefers_x25519mlkem768() {
    let label = "aws-lc-rs defaults";
    let config = client_config(None, rustls::DEFAULT_VERSIONS, &[b"h2", b"http/1.1"]);

    let negotiated = handshake(label, config).await;

    assert_eq!(negotiated.version, ProtocolVersion::TLSv1_3);
    assert_eq!(negotiated.group, NamedGroup::X25519MLKEM768);
    assert!(
        matches!(negotiated.alpn.as_deref(), Some(b"h2") | Some(b"http/1.1")),
        "unexpected ALPN protocol: {}",
        negotiated.alpn_str()
    );
    assert_http_ok(label, &negotiated);
}

/// Classical-only peers still connect (X25519 fallback).
#[tokio::test]
async fn classical_x25519_only_still_connects() {
    let label = "classical X25519 only";
    let config = client_config(
        Some(vec![aws_lc_rs::kx_group::X25519]),
        &[&TLS13],
        &[b"http/1.1"],
    );

    let negotiated = handshake(label, config).await;

    assert_eq!(negotiated.version, ProtocolVersion::TLSv1_3);
    assert_eq!(negotiated.group, NamedGroup::X25519);
    assert_eq!(negotiated.alpn.as_deref(), Some(&b"http/1.1"[..]));
    assert_http_ok(label, &negotiated);
}

/// TLS 1.2 fallback. The hybrid group is TLS 1.3 only, so a classical ECDHE
/// group is negotiated.
#[tokio::test]
async fn tls12_only_still_connects_with_classical_group() {
    let label = "TLS 1.2 only";
    let config = client_config(None, &[&TLS12], &[b"http/1.1"]);

    let negotiated = handshake(label, config).await;

    assert_eq!(negotiated.version, ProtocolVersion::TLSv1_2);
    assert!(
        matches!(
            negotiated.group,
            NamedGroup::X25519 | NamedGroup::secp256r1 | NamedGroup::secp384r1
        ),
        "unexpected TLS 1.2 key exchange group: {:?}",
        negotiated.group
    );
    assert_eq!(negotiated.alpn.as_deref(), Some(&b"http/1.1"[..]));
    assert_http_ok(label, &negotiated);
}

/// SDK path with the provider that the SDK installs itself: creating the
/// default transport installs aws-lc-rs with X25519MLKEM768 first, and the
/// async and blocking clients publish to `ps.pndsn.com`.
#[tokio::test(flavor = "multi_thread")]
async fn sdk_default_transport_installs_hybrid_provider_and_publishes() {
    let label = "SDK default transport";
    let timetoken = common::sdk_publish_async(label).await;
    println!("{label}: async publish timetoken={timetoken}");

    let provider =
        CryptoProvider::get_default().expect("the SDK should install a rustls crypto provider");
    let groups: Vec<_> = provider.kx_groups.iter().map(|g| g.name()).collect();
    println!("{label}: installed provider kx_groups={groups:?}");
    assert_eq!(groups.first(), Some(&NamedGroup::X25519MLKEM768));

    let timetoken = tokio::task::spawn_blocking(move || common::sdk_publish_blocking(label))
        .await
        .expect("blocking publish task panicked");
    println!("{label}: blocking publish timetoken={timetoken}");
}
