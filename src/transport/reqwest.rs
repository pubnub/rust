//! # Reqwest Transport Implementation
//!
//! This module contains the [`TransportReqwest`] struct.
//! It is used to send requests to the [`PubNub API`] using the [`reqwest`]
//! crate. It is intended to be used by the [`pubnub`] crate.
//!
//! It requires the [`reqwest` feature] to be enabled.
//!
//! Negotiates HTTP/2 when the origin supports it; otherwise uses HTTP/1.1.
//!
//! # TLS and post-quantum key exchange
//!
//! On non-`wasm32` targets TLS is provided by [`rustls`] (0.23.27 or later)
//! with the `aws-lc-rs` crypto provider. With the provider defaults the
//! handshake uses TLS 1.3 and offers the hybrid post-quantum
//! `X25519MLKEM768` key exchange first. Classical `X25519` (and other ECDHE
//! groups) and TLS 1.2 remain available as fallbacks for peers that do not
//! support it. Server certificates are verified against the operating system
//! trust store.
//!
//! The rustls crypto provider is process-wide. When a [`TransportReqwest`] is
//! created and no provider is installed yet, the SDK installs
//! `rustls::crypto::aws_lc_rs::default_provider()`. If the application already
//! installed its own provider (with
//! `rustls::crypto::CryptoProvider::install_default`), the SDK keeps it. Install
//! your provider **before** you create the first PubNub client.
//!
//! An application-supplied provider can remove the hybrid group. This is the
//! case for the `ring` provider, for a provider whose `kx_groups` do not
//! include `X25519MLKEM768` (first), and for TLS version or cipher suite
//! restrictions that exclude TLS 1.3. These configurations are not supported
//! for post-quantum key exchange.
//!
//! The hybrid `ClientHello` is larger than a classical one (it carries an
//! ML-KEM key share). Middleboxes (proxies, load balancers, firewalls) that
//! mishandle large `ClientHello` messages can drop the handshake.
//!
//! On `wasm32` targets reqwest uses the browser `fetch` API, and TLS is
//! negotiated by the browser.
//!
//! [`TransportReqwest`]: ./struct.TransportReqwest.html
//! [`PubNub API`]: https://www.pubnub.com/docs
//! [`reqwest`]: https://docs.rs/reqwest
//! [`rustls`]: https://docs.rs/rustls
//! [`pubnub`]: ../index.html
//! [`reqwest` feature]: ../index.html#features

#[cfg(any(
    all(not(feature = "subscribe"), not(feature = "presence")),
    not(feature = "std")
))]
use crate::dx::pubnub_client::PubNubClientDeserializerBuilder;

#[cfg(all(any(feature = "subscribe", feature = "presence"), feature = "std"))]
use crate::dx::pubnub_client::PubNubClientRuntimeBuilder;

use crate::{
    core::{
        error::PubNubError, transport::PUBNUB_DEFAULT_BASE_URL, utils::encoding::url_encode,
        Transport, TransportMethod, TransportRequest, TransportResponse,
    },
    lib::{
        alloc::{
            boxed::Box,
            format,
            string::{String, ToString},
        },
        collections::HashMap,
    },
    PubNubClientBuilder,
};
use bytes::Bytes;
use log::{debug, info};
use reqwest::{
    header::{HeaderMap, HeaderName, HeaderValue, InvalidHeaderName, InvalidHeaderValue},
    StatusCode,
};

/// This struct is used to send requests to the [`PubNub API`] using the
/// [`reqwest`] crate. It is used as the transport type for the
/// [`PubNubClient`]. It is intended to be used by the [`pubnub`] crate.
///
/// [`PubNubClient`]: ../../dx/pubnub_client/struct.PubNubClientInstance.html
/// [`PubNub API`]: https://www.pubnub.com/docs
/// [`reqwest`]: https://docs.rs/reqwest
/// [`pubnub`]: ../index.html
#[derive(Clone, Debug)]
pub struct TransportReqwest {
    reqwest_client: reqwest::Client,

    /// The hostname to use for requests.
    /// It is used as the base URL for all requests.
    ///
    /// It defaults to `https://ps.pndsn.com/`.
    /// # Examples
    /// ```
    /// use pubnub::transport::TransportReqwest;
    ///
    /// let transport = {
    ///    let mut transport = TransportReqwest::default();
    ///    transport.hostname = "https://wherever.you.want.com".into();
    ///    transport
    /// };
    /// ```
    pub hostname: String,
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
impl Transport for TransportReqwest {
    async fn send(&self, request: TransportRequest) -> Result<TransportResponse, PubNubError> {
        let request_url = prepare_url(&self.hostname, &request.path, &request.query_parameters);
        info!(
            "Sending data to pubnub: {} {:?} {}",
            request.method, request.headers, request_url
        );

        let headers = prepare_headers(&request.headers)?;
        let method = request.method.clone();
        let path = request.path.clone();
        #[cfg(feature = "std")]
        let timeout = request.timeout;

        #[cfg(feature = "std")]
        let mut builder = match request.method {
            TransportMethod::Get => self.prepare_get_method(request, request_url),
            TransportMethod::Post => self.prepare_post_method(request, request_url),
            TransportMethod::Delete => self.prepare_delete_method(request, request_url),
        }?;

        #[cfg(feature = "std")]
        if timeout.gt(&0) {
            builder = builder.timeout(core::time::Duration::from_secs(timeout));
        }

        #[cfg(not(feature = "std"))]
        let builder = match request.method {
            TransportMethod::Get => self.prepare_get_method(request, request_url),
            TransportMethod::Post => self.prepare_post_method(request, request_url),
            TransportMethod::Delete => self.prepare_delete_method(request, request_url),
        }?;

        let result = builder
            .headers(headers)
            .send()
            .await
            .map_err(|e| PubNubError::Transport {
                details: e.to_string(),
                response: None,
            })?;

        let headers = result.headers().clone();
        let status = result.status();
        debug!(
            "Request completed: method={method} path={path} protocol={:?}",
            result.version()
        );
        result
            .bytes()
            .await
            .map_err(|e| PubNubError::Transport {
                details: e.to_string(),
                response: Some(Box::new(TransportResponse {
                    status: status.into(),
                    headers: extract_headers(&headers),
                    body: None,
                })),
            })
            .and_then(|bytes| create_result(status, bytes, &headers))
    }
}

/// Install the `aws-lc-rs` rustls crypto provider as the process-wide default
/// if no provider is installed yet.
///
/// reqwest is built without a bundled provider (`*-no-provider` feature), so a
/// process-wide default has to exist before a client is built. A provider that
/// the application installed earlier is kept as is.
///
/// Thread-safe: rustls stores the default provider in a once-cell, so when
/// several threads race, one installation wins and the others get an `Err`,
/// which is ignored.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn install_default_crypto_provider() {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        // `Err` means that another provider was installed concurrently.
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    }
}

/// On `wasm32` reqwest uses the browser `fetch` API and has no rustls.
#[cfg(target_arch = "wasm32")]
pub(crate) fn install_default_crypto_provider() {}

/// Create a default async [`reqwest::Client`] after the crypto provider is
/// installed.
fn default_reqwest_client() -> reqwest::Client {
    install_default_crypto_provider();
    reqwest::Client::default()
}

impl Default for TransportReqwest {
    fn default() -> Self {
        Self {
            reqwest_client: default_reqwest_client(),
            hostname: PUBNUB_DEFAULT_BASE_URL.into(),
        }
    }
}

impl TransportReqwest {
    /// Create a new [`TransportReqwest`] instance.
    /// It is used as the transport type for the [`PubNubClient`].
    /// It is intended to be used by the [`pubnub`] crate.
    /// It is used by the [`PubNubClientBuilder`] to create a [`PubNubClient`].
    ///
    /// It provides a default [`reqwest`] client using
    /// [`reqwest::Client::default()`] and a default hostname of `https://ps.pndsn.com`.
    /// TLS uses rustls with the `aws-lc-rs` provider, see the
    /// [module documentation](self) for details.
    ///
    /// # Example
    /// ```
    /// use pubnub::transport::TransportReqwest;
    ///
    /// let transport = TransportReqwest::new();
    /// ```
    ///
    /// [`PubNubClient`]: ../../dx/pubnub_client/struct.PubNubClientInstance.html
    /// [`TransportReqwest`]: ./struct.TransportReqwest.html
    /// [`pubnub`]: ../index.html
    /// [`reqwest`]: https://docs.rs/reqwest
    pub fn new() -> Self {
        Self::default()
    }

    /// set the custom hostname for request
    pub fn set_hostname<S>(&mut self, hostname: S)
    where
        S: Into<String>,
    {
        self.hostname = hostname.into();
    }

    fn prepare_get_method(
        &self,
        _request: TransportRequest,
        url: String,
    ) -> Result<reqwest::RequestBuilder, PubNubError> {
        Ok(self.reqwest_client.get(url))
    }

    fn prepare_post_method(
        &self,
        request: TransportRequest,
        url: String,
    ) -> Result<reqwest::RequestBuilder, PubNubError> {
        request
            .body
            .ok_or(PubNubError::Transport {
                details: "Body should not be empty for POST".into(),
                response: None,
            })
            .map(|vec_bytes| self.reqwest_client.post(url).body(vec_bytes))
    }

    fn prepare_delete_method(
        &self,
        _request: TransportRequest,
        url: String,
    ) -> Result<reqwest::RequestBuilder, PubNubError> {
        Ok(self.reqwest_client.delete(url))
    }
}

fn prepare_headers(request_headers: &HashMap<String, String>) -> Result<HeaderMap, PubNubError> {
    request_headers
        .iter()
        .map(|(k, v)| -> Result<(HeaderName, HeaderValue), PubNubError> {
            let name =
                TryFrom::try_from(k).map_err(|err: InvalidHeaderName| PubNubError::Transport {
                    details: err.to_string(),
                    response: None,
                })?;
            let value: HeaderValue =
                TryFrom::try_from(v).map_err(|err: InvalidHeaderValue| PubNubError::Transport {
                    details: err.to_string(),
                    response: None,
                })?;
            Ok((name, value))
        })
        .collect()
}

fn prepare_url(hostname: &str, path: &str, query_params: &HashMap<String, String>) -> String {
    if query_params.is_empty() {
        return format!("{}{}", hostname, path);
    }
    let mut qp = query_params
        .iter()
        .fold(format!("{}{}?", hostname, path), |acc_query, (k, v)| {
            format!("{}{}={}&", acc_query, k, url_encode(v.as_bytes()))
        });

    qp.remove(qp.len() - 1);
    qp
}

fn extract_headers(headers: &HeaderMap) -> HashMap<String, String> {
    headers
        .iter()
        .fold(HashMap::new(), |mut acc, (name, value)| {
            if let Ok(value) = value.to_str() {
                acc.insert(name.to_string(), value.to_string());
            }
            acc
        })
}

fn create_result(
    status: StatusCode,
    body: Bytes,
    headers: &HeaderMap,
) -> Result<TransportResponse, PubNubError> {
    Ok(TransportResponse {
        status: status.as_u16(),
        body: (!body.is_empty()).then(|| {
            info!(
                "Received payload: {}",
                String::from_utf8(body.to_vec()).unwrap_or("can't decode body".to_string())
            );
            body.to_vec()
        }),
        headers: extract_headers(headers),
    })
}

impl PubNubClientBuilder {
    /// Creates a new [`PubNubClientBuilder`] with the default
    /// [`TransportReqwest`] transport. The default transport uses the
    /// [`reqwest`] crate to send requests to the [`PubNub API`]. The default hostname is `https://ps.pndsn.com`.
    /// The default [`reqwest`] client is created using
    /// [`reqwest::Client::default()`].
    ///
    /// # Examples
    /// ```
    /// use pubnub::{PubNubClientBuilder, Keyset};
    ///
    /// let client = PubNubClientBuilder::with_reqwest_transport()
    ///     .with_keyset(Keyset {
    ///         subscribe_key: "sub-c-abc123",
    ///         publish_key: Some("pub-c-abc123"),
    ///         secret_key: None,
    ///     })
    ///     .with_user_id("user-123")
    ///     .build();
    /// ```
    ///
    /// [`TransportReqwest`]: ./struct.TransportReqwest.html
    /// [`reqwest`]: https://docs.rs/reqwest
    /// [`PubNub API`]: https://www.pubnub.com/docs
    #[cfg(all(any(feature = "subscribe", feature = "presence"), feature = "std"))]
    pub fn with_reqwest_transport() -> PubNubClientRuntimeBuilder<TransportReqwest> {
        PubNubClientRuntimeBuilder {
            transport: TransportReqwest::new(),
        }
    }

    /// Creates a new [`PubNubClientBuilder`] with the default
    /// [`TransportReqwest`] transport. The default transport uses the
    /// [`reqwest`] crate to send requests to the [`PubNub API`]. The default hostname is `https://ps.pndsn.com`.
    /// The default [`reqwest`] client is created using
    /// [`reqwest::Client::default()`].
    ///
    /// # Examples
    /// ```
    /// use pubnub::{PubNubClientBuilder, Keyset};
    ///
    /// let client = PubNubClientBuilder::with_reqwest_transport()
    ///     .with_keyset(Keyset {
    ///         subscribe_key: "sub-c-abc123",
    ///         publish_key: Some("pub-c-abc123"),
    ///         secret_key: None,
    ///     })
    ///     .with_user_id("user-123")
    ///     .build();
    /// ```
    ///
    /// [`TransportReqwest`]: ./struct.TransportReqwest.html
    /// [`reqwest`]: https://docs.rs/reqwest
    /// [`PubNub API`]: https://www.pubnub.com/docs
    #[cfg(any(
        all(not(feature = "subscribe"), not(feature = "presence")),
        not(feature = "std")
    ))]
    pub fn with_reqwest_transport() -> PubNubClientDeserializerBuilder<TransportReqwest> {
        PubNubClientDeserializerBuilder {
            transport: TransportReqwest::new(),
        }
    }
}

// blocking calls are disabled for reqwest on WASM target
#[cfg(all(feature = "blocking", not(target_arch = "wasm32")))]
pub mod blocking {
    //! # Reqwest Transport Blocking Implementation
    //!
    //! This module contains the [`TransportReqwest`] struct.
    //! It is used to send requests to the [`PubNub API`] using the [`reqwest`]
    //! crate. It is intended to be used by the [`pubnub`] crate.
    //!
    //! It requires the [`reqwest` and `blocking` feature] to be enabled.
    //!
    //! Negotiates HTTP/2 when the origin supports it; otherwise uses HTTP/1.1.
    //!
    //! [`TransportReqwest`]: ./struct.TransportReqwest.html
    //! [`PubNub API`]: https://www.pubnub.com/docs
    //! [`reqwest`]: https://docs.rs/reqwest
    //! [`pubnub`]: ../index.html
    //! [`reqwest` feature]: ../index.html#features

    #[cfg(any(
        all(not(feature = "subscribe"), not(feature = "presence")),
        not(feature = "std")
    ))]
    use crate::dx::pubnub_client::PubNubClientDeserializerBuilder;

    #[cfg(all(any(feature = "subscribe", feature = "presence"), feature = "std"))]
    use crate::dx::pubnub_client::PubNubClientRuntimeBuilder;

    use crate::{
        core::{
            transport::PUBNUB_DEFAULT_BASE_URL, PubNubError, TransportMethod, TransportRequest,
            TransportResponse,
        },
        lib::alloc::{
            boxed::Box,
            string::{String, ToString},
        },
        transport::reqwest::{
            create_result, extract_headers, install_default_crypto_provider, prepare_headers,
            prepare_url,
        },
        PubNubClientBuilder,
    };
    use log::{debug, info};

    /// This struct is used to send requests to the [`PubNub API`] using the
    /// [`reqwest`] crate. It is used as the transport type for the
    /// [`PubNubClient`]. It is intended to be used by the [`pubnub`] crate.
    ///
    /// It requires the [`reqwest` and `blocking` feature] to be enabled.
    ///
    /// [`PubNubClient`]: ../../dx/pubnub_client/struct.PubNubClientInstance.html
    /// [`PubNub API`]: https://www.pubnub.com/docs
    /// [`reqwest`]: https://docs.rs/reqwest
    /// [`pubnub`]: ../index.html
    pub struct TransportReqwest {
        reqwest_client: reqwest::blocking::Client,
        /// The hostname to use for requests.
        /// It is used as the base URL for all requests.
        ///
        /// It defaults to `https://ps.pndsn.com/`.
        /// # Examples
        /// ```
        /// use pubnub::transport::TransportReqwest;
        ///
        /// let transport = {
        ///    let mut transport = TransportReqwest::default();
        ///    transport.hostname = "https://wherever.you.want.com".into();
        ///    transport
        /// };
        /// ```
        pub hostname: String,
    }

    impl crate::core::blocking::Transport for TransportReqwest {
        fn send(&self, request: TransportRequest) -> Result<TransportResponse, PubNubError> {
            let request_url = prepare_url(&self.hostname, &request.path, &request.query_parameters);
            info!(
                "Sending data to pubnub: {} {:?} {}",
                request.method, request.headers, request_url
            );
            let headers = prepare_headers(&request.headers)?;
            let method = request.method.clone();
            let path = request.path.clone();
            #[cfg(feature = "std")]
            let timeout = request.timeout;

            #[cfg(feature = "std")]
            let mut builder = match request.method {
                TransportMethod::Get => self.prepare_get_method(request, request_url),
                TransportMethod::Post => self.prepare_post_method(request, request_url),
                TransportMethod::Delete => self.prepare_delete_method(request, request_url),
            }?;

            #[cfg(feature = "std")]
            if timeout.gt(&0) {
                builder = builder.timeout(core::time::Duration::from_secs(timeout));
            }

            #[cfg(not(feature = "std"))]
            let builder = match request.method {
                TransportMethod::Get => self.prepare_get_method(request, request_url),
                TransportMethod::Post => self.prepare_post_method(request, request_url),
                TransportMethod::Delete => self.prepare_delete_method(request, request_url),
            }?;

            let result = builder
                .headers(headers)
                .send()
                .map_err(|e| PubNubError::Transport {
                    details: e.to_string(),
                    response: None,
                })?;

            let headers = result.headers().clone();
            let status = result.status();
            debug!(
                "Request completed: method={method} path={path} protocol={:?}",
                result.version()
            );
            result
                .bytes()
                .map_err(|e| PubNubError::Transport {
                    details: e.to_string(),
                    response: Some(Box::new(TransportResponse {
                        status: status.into(),
                        headers: extract_headers(&headers),
                        body: None,
                    })),
                })
                .and_then(|bytes| create_result(status, bytes, &headers))
        }
    }

    /// Create a default blocking [`reqwest::blocking::Client`] after the crypto
    /// provider is installed.
    fn default_reqwest_client() -> reqwest::blocking::Client {
        install_default_crypto_provider();
        reqwest::blocking::Client::default()
    }

    impl Default for TransportReqwest {
        fn default() -> Self {
            Self {
                reqwest_client: default_reqwest_client(),
                hostname: PUBNUB_DEFAULT_BASE_URL.into(),
            }
        }
    }

    impl TransportReqwest {
        /// Create a new [`TransportReqwest`] instance.
        /// It is used as the transport type for the [`PubNubClient`].
        /// It is intended to be used by the [`pubnub`] crate.
        /// It is used by the [`PubNubClientBuilder`] to create a
        /// [`PubNubClient`].
        ///
        /// It provides a default [`reqwest`] client using
        /// [`reqwest::Client::default()`] and a default hostname of `https://ps.pndsn.com`.
        /// TLS uses rustls with the `aws-lc-rs` provider, see the
        /// [`reqwest` module documentation](super) for details.
        ///
        /// # Example
        /// ```
        /// use pubnub::transport::TransportReqwest;
        ///
        /// let transport = TransportReqwest::new();
        /// ```
        ///
        /// [`PubNubClient`]: ../../dx/pubnub_client/struct.PubNubClientInstance.html
        /// [`TransportReqwest`]: ./struct.TransportReqwest.html
        /// [`pubnub`]: ../index.html
        /// [`reqwest`]: https://docs.rs/reqwest
        pub fn new() -> Self {
            Self::default()
        }

        fn prepare_get_method(
            &self,
            _request: TransportRequest,
            request_url: String,
        ) -> Result<reqwest::blocking::RequestBuilder, PubNubError> {
            let builder = self.reqwest_client.get(request_url);
            Ok(builder)
        }

        fn prepare_post_method(
            &self,
            request: TransportRequest,
            request_url: String,
        ) -> Result<reqwest::blocking::RequestBuilder, PubNubError> {
            let builder = self.reqwest_client.post(request_url);
            let builder = match request.body {
                Some(body) => builder.body(body),
                None => builder,
            };
            Ok(builder)
        }

        fn prepare_delete_method(
            &self,
            _request: TransportRequest,
            request_url: String,
        ) -> Result<reqwest::blocking::RequestBuilder, PubNubError> {
            Ok(self.reqwest_client.delete(request_url))
        }
    }

    impl PubNubClientBuilder {
        /// Creates a new [`PubNubClientBuilder`] with the default
        /// [`TransportReqwest`] transport. The default transport uses
        /// the [`reqwest`] crate to send requests to the [`PubNub API`]. The default hostname is `https://ps.pndsn.com`.
        /// The default [`reqwest`] client is created using
        /// [`reqwest::Client::default()`].
        ///
        /// # Examples
        /// ```
        /// use pubnub::{PubNubClientBuilder, Keyset};
        ///
        /// let client = PubNubClientBuilder::with_reqwest_transport()
        ///     .with_keyset(Keyset {
        ///         subscribe_key: "sub-c-abc123",
        ///         publish_key: Some("pub-c-abc123"),
        ///         secret_key: None,
        ///     })
        ///     .with_user_id("user-123")
        ///     .build();
        /// ```
        ///
        /// [`TransportReqwest`]: ./struct.TransportReqwest.html
        /// [`reqwest`]: https://docs.rs/reqwest
        /// [`PubNub API`]: https://www.pubnub.com/docs
        #[cfg(all(any(feature = "subscribe", feature = "presence"), feature = "std"))]
        pub fn with_reqwest_blocking_transport() -> PubNubClientRuntimeBuilder<TransportReqwest> {
            PubNubClientRuntimeBuilder {
                transport: TransportReqwest::new(),
            }
        }

        /// Creates a new [`PubNubClientBuilder`] with the default
        /// [`TransportReqwest`] transport. The default transport uses
        /// the [`reqwest`] crate to send requests to the [`PubNub API`]. The default hostname is `https://ps.pndsn.com`.
        /// The default [`reqwest`] client is created using
        /// [`reqwest::Client::default()`].
        ///
        /// # Examples
        /// ```
        /// use pubnub::{PubNubClientBuilder, Keyset};
        ///
        /// let client = PubNubClientBuilder::with_reqwest_transport()
        ///     .with_keyset(Keyset {
        ///         subscribe_key: "sub-c-abc123",
        ///         publish_key: Some("pub-c-abc123"),
        ///         secret_key: None,
        ///     })
        ///     .with_user_id("user-123")
        ///     .build();
        /// ```
        ///
        /// [`TransportReqwest`]: ./struct.TransportReqwest.html
        /// [`reqwest`]: https://docs.rs/reqwest
        /// [`PubNub API`]: https://www.pubnub.com/docs
        #[cfg(any(
            all(not(feature = "subscribe"), not(feature = "presence")),
            not(feature = "std")
        ))]
        pub fn with_reqwest_blocking_transport() -> PubNubClientDeserializerBuilder<TransportReqwest>
        {
            PubNubClientDeserializerBuilder {
                transport: TransportReqwest::new(),
            }
        }
    }

    #[cfg(test)]
    mod should {
        use super::*;
        use crate::{core::blocking::Transport, lib::alloc::string::ToString};

        use test_case::test_case;
        use wiremock::matchers::{body_string, method, path as path_macher};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        #[test_case("/path/%22Hello%22", "/path/\"Hello\"" ; "sending string")]
        #[test_case("/path/%7B%22a%22:%22b%22%7D", "/path/{\"a\":\"b\"}" ; "sending object")]
        #[test_case("/path/1", "/path/1" ; "sending number")]
        #[test_case("/path/true", "/path/true" ; "sending boolean")]
        #[test_case("/path/[%22a%22]", "/path/[\"a\"]" ; "sending array")]
        #[tokio::test]
        async fn send_via_get_method(path_to_match: &str, path_to_send: &str) {
            let server = MockServer::start().await;
            let path_to_send = path_to_send.to_string();

            Mock::given(method("GET"))
                .and(path_macher(path_to_match))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_string("[1,\"Sent\",\"16787176144828000\"]"),
                )
                .mount(&server)
                .await;

            tokio::task::spawn_blocking(move || {
                let transport = TransportReqwest {
                    reqwest_client: default_reqwest_client(),
                    hostname: server.uri(),
                };

                let request = TransportRequest {
                    path: path_to_send,
                    query_parameters: [("uuid".into(), "Phoenix".into())].into(),
                    method: TransportMethod::Get,
                    body: None,
                    ..Default::default()
                };

                let response = transport.send(request).unwrap();

                assert_eq!(response.status, 200);
            })
            .await
            .unwrap();
        }

        #[cfg(feature = "std")]
        #[test_case(0, 5, true ; "wait for response within timeout")]
        #[test_case(3, 1, false ; "fail when response is slower than timeout")]
        #[tokio::test]
        async fn treat_request_timeout_as_seconds(delay: u64, timeout: u64, succeeds: bool) {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_string("[1,\"Sent\",\"16787176144828000\"]")
                        .set_delay(core::time::Duration::from_secs(delay)),
                )
                .mount(&server)
                .await;

            let hostname = server.uri();
            let result = tokio::task::spawn_blocking(move || {
                let transport = TransportReqwest {
                    reqwest_client: default_reqwest_client(),
                    hostname,
                };

                transport.send(TransportRequest {
                    path: "/path".into(),
                    timeout,
                    ..Default::default()
                })
            })
            .await
            .unwrap();

            assert_eq!(result.is_ok(), succeeds, "{result:?}");
        }

        #[tokio::test]
        async fn send_via_post_method() {
            let message = "\"Hello from post\"";
            let path = "/publish/sub_key/pub_key/0/chat/0";

            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path_macher(path))
                .and(body_string(message.to_string()))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_string("[1,\"Sent\",\"16787176144828000\"]"),
                )
                .mount(&server)
                .await;

            tokio::task::spawn_blocking(move || {
                let transport = TransportReqwest {
                    reqwest_client: default_reqwest_client(),
                    hostname: server.uri(),
                };

                let request = TransportRequest {
                    path: path.into(),
                    query_parameters: [("uuid".into(), "Phoenix".into())].into(),
                    method: TransportMethod::Post,
                    body: Some(message.chars().map(|c| c as u8).collect()),
                    ..Default::default()
                };

                let response = transport.send(request).unwrap();

                assert_eq!(response.status, 200);
            })
            .await
            .unwrap();
        }
    }
}

#[cfg(test)]
mod should {
    use super::*;
    use crate::lib::alloc::string::ToString;

    use test_case::test_case;
    use wiremock::matchers::{body_string, header, method, path as path_macher};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test_case("/path/%22Hello%22", "/path/\"Hello\"" ; "sending string")]
    #[test_case("/path/%7B%22a%22:%22b%22%7D", "/path/{\"a\":\"b\"}" ; "sending object")]
    #[test_case("/path/1", "/path/1" ; "sending number")]
    #[test_case("/path/true", "/path/true" ; "sending boolean")]
    #[test_case("/path/[%22a%22]", "/path/[\"a\"]" ; "sending array")]
    #[tokio::test]
    async fn send_via_get_method(path_to_match: &str, path_to_send: &str) {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path_macher(path_to_match.to_string()))
            .respond_with(
                ResponseTemplate::new(200).set_body_string("[1,\"Sent\",\"16787176144828000\"]"),
            )
            .mount(&server)
            .await;

        let transport = TransportReqwest {
            reqwest_client: default_reqwest_client(),
            hostname: server.uri(),
        };

        let request = TransportRequest {
            path: path_to_send.into(),
            query_parameters: [("uuid".into(), "Phoenix".into())].into(),
            method: TransportMethod::Get,
            body: None,
            ..Default::default()
        };

        let response = transport.send(request).await.unwrap();

        assert_eq!(response.status, 200);
    }

    #[test]
    fn verify_query_params_merge() {
        let query_params = HashMap::<String, String>::from([
            ("norep".into(), "true".into()),
            (
                "custom_message_type".to_string(),
                "message_type".to_string(),
            ),
            ("meta".to_string(), "{\"k\":\"v\"}".to_string()),
            ("seqn".to_string(), "1".to_string()),
            ("pnsdk".to_string(), "rust/1.2".to_string()),
        ]);

        let url_string = prepare_url("host:8080", "/key/channel", &query_params);
        let parsed_url = reqwest::Url::parse(&url_string).unwrap();
        let retrived_query_params: HashMap<String, String> =
            parsed_url.query_pairs().into_owned().collect();
        assert_eq!(query_params, retrived_query_params);
    }
    #[tokio::test]
    async fn send_via_post_method() {
        let message = "\"Hello from post\"";
        let path = "/publish/sub_key/pub_key/0/chat/0";

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path_macher(path))
            .and(body_string(message.to_string()))
            .respond_with(
                ResponseTemplate::new(200).set_body_string("[1,\"Sent\",\"16787176144828000\"]"),
            )
            .mount(&server)
            .await;

        let transport = TransportReqwest {
            reqwest_client: default_reqwest_client(),
            hostname: server.uri(),
        };

        let request = TransportRequest {
            path: path.into(),
            query_parameters: [("uuid".into(), "Phoenix".into())].into(),
            method: TransportMethod::Post,
            body: Some(message.chars().map(|c| c as u8).collect()),
            ..Default::default()
        };

        let response = transport.send(request).await.unwrap();

        assert_eq!(response.status, 200);
    }

    #[tokio::test]
    async fn send_headers() {
        let path = "/publish/sub_key/pub_key/0/chat/0";
        let expected_key = "k";
        let expected_val = "v";

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path_macher(path))
            .and(header(expected_key, expected_val))
            .respond_with(
                ResponseTemplate::new(200).set_body_string("[1,\"Sent\",\"16787176144828000\"]"),
            )
            .mount(&server)
            .await;

        let transport = TransportReqwest {
            reqwest_client: default_reqwest_client(),
            hostname: server.uri(),
        };

        let request = TransportRequest {
            path: path.into(),
            method: TransportMethod::Get,
            headers: HashMap::from([(expected_key.into(), expected_val.into())]),
            ..Default::default()
        };

        let response = transport.send(request).await.unwrap();

        assert_eq!(response.status, 200);
    }

    #[tokio::test]
    async fn return_err_on_post_empty_body() {
        let transport = TransportReqwest::default();

        let request = TransportRequest {
            method: TransportMethod::Post,
            body: None,
            ..Default::default()
        };

        assert!(transport.send(request).await.is_err());
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn install_aws_lc_rs_provider_with_hybrid_key_exchange_first() {
        let _transport = TransportReqwest::default();

        let provider = rustls::crypto::CryptoProvider::get_default()
            .expect("TransportReqwest::default() should install a rustls crypto provider");
        let groups: Vec<_> = provider.kx_groups.iter().map(|g| g.name()).collect();

        assert_eq!(
            groups.first(),
            Some(&rustls::NamedGroup::X25519MLKEM768),
            "X25519MLKEM768 should be the preferred key exchange group, got {groups:?}"
        );
        assert!(
            groups.contains(&rustls::NamedGroup::X25519),
            "classical X25519 fallback should be available, got {groups:?}"
        );

        // Second call keeps the already installed provider and does not panic.
        install_default_crypto_provider();
        assert!(core::ptr::eq(
            provider.as_ref(),
            rustls::crypto::CryptoProvider::get_default()
                .unwrap()
                .as_ref()
        ));
    }
}
