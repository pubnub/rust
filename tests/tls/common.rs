//! Shared helpers for the live TLS tests in `tests/tls/`.
//!
//! The tests connect to [`HOST`] over the public internet. A network failure
//! is retried once, and the final panic message says that the host could not
//! be reached, so that it is not mistaken for a TLS 1.3 or post-quantum
//! failure.
#![allow(dead_code)]

use pubnub::{Keyset, PubNubClientBuilder};
use std::future::Future;
use std::time::Duration;

/// PubNub origin used by the live TLS tests.
pub const HOST: &str = "ps.pndsn.com";

/// Number of attempts for each live network operation.
pub const ATTEMPTS: usize = 2;

/// Delay between attempts.
pub const RETRY_DELAY: Duration = Duration::from_secs(2);

/// Channel used by the SDK publish checks.
pub const CHANNEL: &str = "rust-sdk-tls-pq-test";

/// Public demo keyset.
pub fn demo_keyset() -> Keyset<String> {
    Keyset {
        subscribe_key: "demo".into(),
        publish_key: Some("demo".into()),
        secret_key: None,
    }
}

/// Run `operation` up to [`ATTEMPTS`] times and panic with a descriptive
/// message if every attempt fails.
pub async fn with_retry<T, E, F, Fut>(what: &str, mut operation: F) -> T
where
    E: std::fmt::Display,
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, E>>,
{
    let mut errors = Vec::new();
    for attempt in 1..=ATTEMPTS {
        match operation().await {
            Ok(value) => return value,
            Err(err) => {
                eprintln!("{what}: attempt {attempt}/{ATTEMPTS} failed: {err}");
                errors.push(err.to_string());
                if attempt < ATTEMPTS {
                    tokio::time::sleep(RETRY_DELAY).await;
                }
            }
        }
    }
    panic!(
        "{what} failed after {ATTEMPTS} attempts against {HOST}: {errors:?}. \
         Check that https://{HOST} is reachable from this network (DNS, firewall, proxy) \
         before treating this as a TLS 1.3 / X25519MLKEM768 regression: a transient \
         network failure can look like a TLS failure."
    )
}

/// Blocking variant of [`with_retry`].
pub fn with_retry_blocking<T, E, F>(what: &str, mut operation: F) -> T
where
    E: std::fmt::Display,
    F: FnMut() -> Result<T, E>,
{
    let mut errors = Vec::new();
    for attempt in 1..=ATTEMPTS {
        match operation() {
            Ok(value) => return value,
            Err(err) => {
                eprintln!("{what}: attempt {attempt}/{ATTEMPTS} failed: {err}");
                errors.push(err.to_string());
                if attempt < ATTEMPTS {
                    std::thread::sleep(RETRY_DELAY);
                }
            }
        }
    }
    panic!(
        "{what} failed after {ATTEMPTS} attempts against {HOST}: {errors:?}. \
         Check that https://{HOST} is reachable from this network (DNS, firewall, proxy) \
         before treating this as a TLS 1.3 / X25519MLKEM768 regression: a transient \
         network failure can look like a TLS failure."
    )
}

/// Publish one message with the async SDK client (default `TransportReqwest`)
/// and return the publish timetoken.
pub async fn sdk_publish_async(label: &str) -> String {
    with_retry(&format!("{label}: async SDK publish"), || async {
        let client = PubNubClientBuilder::with_reqwest_transport()
            .with_keyset(demo_keyset())
            .with_user_id("rust-sdk-tls-test")
            .build()
            .map_err(|err| err.to_string())?;
        client
            .publish_message(format!("{label} (async)"))
            .channel(CHANNEL)
            .execute()
            .await
            .map(|result| result.timetoken)
            .map_err(|err| err.to_string())
    })
    .await
}

/// Publish one message with the blocking SDK client (default blocking
/// `TransportReqwest`) and return the publish timetoken.
pub fn sdk_publish_blocking(label: &str) -> String {
    with_retry_blocking(&format!("{label}: blocking SDK publish"), || {
        let client = PubNubClientBuilder::with_reqwest_blocking_transport()
            .with_keyset(demo_keyset())
            .with_user_id("rust-sdk-tls-test")
            .build()
            .map_err(|err| err.to_string())?;
        client
            .publish_message(format!("{label} (blocking)"))
            .channel(CHANNEL)
            .execute_blocking()
            .map(|result| result.timetoken)
            .map_err(|err| err.to_string())
    })
}
