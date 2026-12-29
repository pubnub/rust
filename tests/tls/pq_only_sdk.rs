//! Live SDK test with a post-quantum only rustls provider (CLEN-4077).
//!
//! This binary installs a process-wide rustls `CryptoProvider` whose
//! `kx_groups` is only `X25519MLKEM768`, then publishes to `ps.pndsn.com`
//! with the real SDK clients (async and blocking `TransportReqwest`). The
//! hybrid group exists only in TLS 1.3, so a successful publish shows that
//! the SDK transport negotiated TLS 1.3 with X25519MLKEM768 and that the SDK
//! kept the application-installed provider.
//!
//! The rustls default provider is process-global and can be installed only
//! once, so this test lives in its own test binary (`tls_pq_only_sdk`) and
//! must not share a process with tests that need a different provider.
//!
//! Needs network access to `ps.pndsn.com:443`:
//!
//! ```shell
//! cargo test --features full --test tls_pq_only_sdk -- --nocapture
//! ```
#![cfg(not(target_arch = "wasm32"))]

mod common;

use rustls::{
    crypto::{aws_lc_rs, CryptoProvider},
    NamedGroup,
};
use std::sync::Once;

/// Install the post-quantum only provider once for the whole process and
/// check that it is the active default.
fn install_pq_only_provider() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        CryptoProvider {
            kx_groups: vec![aws_lc_rs::kx_group::X25519MLKEM768],
            ..aws_lc_rs::default_provider()
        }
        .install_default()
        .expect("no rustls provider should be installed before this test binary installs one");
    });
    assert_pq_only_provider_active();
}

fn assert_pq_only_provider_active() {
    let groups: Vec<_> = CryptoProvider::get_default()
        .expect("rustls provider should be installed")
        .kx_groups
        .iter()
        .map(|g| g.name())
        .collect();
    assert_eq!(
        groups,
        vec![NamedGroup::X25519MLKEM768],
        "the SDK must keep an application-installed provider"
    );
}

#[tokio::test]
async fn async_sdk_publish_with_pq_only_provider() {
    install_pq_only_provider();
    let label = "PQ-only provider";

    let timetoken = common::sdk_publish_async(label).await;
    println!("{label}: async publish timetoken={timetoken}");

    assert!(!timetoken.is_empty());
    assert_pq_only_provider_active();
}

#[test]
fn blocking_sdk_publish_with_pq_only_provider() {
    install_pq_only_provider();
    let label = "PQ-only provider";

    let timetoken = common::sdk_publish_blocking(label);
    println!("{label}: blocking publish timetoken={timetoken}");

    assert!(!timetoken.is_empty());
    assert_pq_only_provider_active();
}
