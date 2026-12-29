use crate::lib::alloc::{
    string::{String, ToString},
    vec::Vec,
};
use percent_encoding::{percent_encode, AsciiSet, CONTROLS};

/// https://url.spec.whatwg.org/#fragment-percent-encode-set
const FRAGMENT: &AsciiSet = &CONTROLS.add(b' ').add(b'"').add(b'<').add(b'>').add(b'`');

/// https://url.spec.whatwg.org/#path-percent-encode-set
const PATH: &AsciiSet = &FRAGMENT.add(b'#').add(b'?').add(b'{').add(b'}');

/// https://url.spec.whatwg.org/#userinfo-percent-encode-set
const USERINFO: &AsciiSet = &PATH
    .add(b'/')
    .add(b':')
    .add(b';')
    .add(b'=')
    .add(b'@')
    .add(b'[')
    .add(b'\\')
    .add(b']')
    .add(b'^')
    .add(b'|');

/// `+` sign needed by PubNub API
///
/// `&` separates query parameters, so it should be encoded inside of values.
const PUBNUB_SET: &AsciiSet = &USERINFO.add(b'+').add(b'%').add(b'!').add(b'$').add(b'&');

/// Additional non-channel path component extension.
const PUBNUB_NON_CHANNEL_PATH: &AsciiSet = &PUBNUB_SET.add(b',');

pub enum UrlEncodeExtension {
    /// Default PubNub required encoding.
    Default,

    /// Encoding applied to any non-channel component in path.
    NonChannelPath,
}

/// `percent_encoding` crate recommends you to create your own set for encoding.
/// To be consistent in the whole codebase - we created a function that can be
/// used for encoding related stuff.
pub fn url_encode(data: &[u8]) -> String {
    url_encode_extended(data, UrlEncodeExtension::Default).to_string()
}

/// `percent_encoding` crate recommends you to create your own set for encoding.
/// To be consistent in the whole codebase - we created a function that can be
/// used for encoding related stuff.
pub fn url_encode_extended(data: &[u8], extension: UrlEncodeExtension) -> String {
    let set = match extension {
        UrlEncodeExtension::Default => PUBNUB_SET,
        UrlEncodeExtension::NonChannelPath => PUBNUB_NON_CHANNEL_PATH,
    };

    percent_encode(data, set).to_string()
}

/// Join list of encoded strings.
pub fn join_url_encoded(strings: &[&str], sep: &str) -> Option<String> {
    if strings.is_empty() {
        return None;
    }

    Some(
        strings
            .iter()
            .map(|val| url_encode(val.as_bytes()))
            .collect::<Vec<String>>()
            .join(sep),
    )
}

/// URL-encode channels list.
///
/// Channels list used as part of URL path and therefore required.
#[cfg(any(feature = "subscribe", feature = "presence"))]
pub(crate) fn url_encoded_channels(channels: &[String]) -> String {
    join_url_encoded(
        channels
            .iter()
            .map(|v| v.as_str())
            .collect::<Vec<&str>>()
            .as_slice(),
        ",",
    )
    .unwrap_or(",".into())
}

/// URL-encode channel groups list.
#[cfg(any(feature = "subscribe", feature = "presence"))]
pub(crate) fn url_encoded_channel_groups(channel_groups: &[String]) -> Option<String> {
    join_url_encoded(
        channel_groups
            .iter()
            .map(|v| v.as_str())
            .collect::<Vec<&str>>()
            .as_slice(),
        ",",
    )
    .filter(|string| !string.is_empty())
}

#[cfg(test)]
mod should {
    use super::*;

    #[test]
    fn encode_ampersand() {
        assert_eq!(url_encode(b"AT&T"), "AT%26T");
        assert_eq!(
            url_encode_extended(b"AT&T", UrlEncodeExtension::NonChannelPath),
            "AT%26T"
        );
    }

    #[test]
    fn encode_every_query_delimiter() {
        assert_eq!(url_encode(b"&=+#%?"), "%26%3D%2B%23%25%3F");
    }

    #[test]
    fn not_encode_unreserved_characters() {
        let unreserved = "AZaz09-._~";
        assert_eq!(url_encode(unreserved.as_bytes()), unreserved);
    }
}
