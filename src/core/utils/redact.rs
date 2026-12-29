//! # Sensitive data redaction module.
//!
//! Module contains wrappers for credentials which hide them in the [`Debug`]
//! output, so types which store credentials can still derive [`Debug`].

use crate::lib::{
    alloc::{format, string::String},
    core::{
        fmt::{Debug, Formatter, Result},
        ops::Deref,
    },
};

/// Number of leading characters which are shown for partly redacted values.
const VISIBLE_LENGTH: usize = 8;

/// Values which are not longer than this are hidden completely, because the
/// visible part would be too large.
const MAX_HIDDEN_LENGTH: usize = 16;

/// Credential which is shown in [`Debug`] output as its first characters and
/// length: `sec-c-YT… (len=54)`.
#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct PartlyRedacted(String);

impl PartlyRedacted {
    pub(crate) fn new<S>(value: S) -> Self
    where
        S: Into<String>,
    {
        Self(value.into())
    }

    /// Create from the [`Debug`] output of a borrowed string-like value, which
    /// can't be converted to [`String`] without consuming it.
    pub(crate) fn from_debug<S>(value: &S) -> Self
    where
        S: Debug,
    {
        Self::new(format!("{value:?}").trim_matches('"'))
    }
}

impl Deref for PartlyRedacted {
    type Target = str;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Debug for PartlyRedacted {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        let length = self.0.chars().count();

        if length == 0 {
            write!(f, "not set")
        } else if length <= MAX_HIDDEN_LENGTH {
            write!(f, "*** (len={length})")
        } else {
            let visible: String = self.0.chars().take(VISIBLE_LENGTH).collect();
            write!(f, "{visible}… (len={length})")
        }
    }
}

/// Credential which is shown in [`Debug`] output as `***`.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Redacted<T>(T);

impl<T> Redacted<T> {
    pub(crate) fn new(value: T) -> Self {
        Self(value)
    }
}

impl<T> Deref for Redacted<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T> Debug for Redacted<T> {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        write!(f, "***")
    }
}

#[cfg(test)]
mod should {
    use super::*;
    use test_case::test_case;

    #[test_case("", "not set" ; "empty")]
    #[test_case("demo", "*** (len=4)" ; "short")]
    #[test_case("sec-c-0123456789", "*** (len=16)" ; "longest hidden")]
    #[test_case("sec-c-01234567890", "sec-c-01… (len=17)" ; "shortest partly visible")]
    #[test_case("ключключключключключ", "ключключ… (len=20)" ; "not ascii")]
    fn show_only_beginning_and_length(value: &str, expected: &str) {
        assert_eq!(format!("{:?}", PartlyRedacted::new(value)), expected);
        assert_eq!(
            format!("{:?}", PartlyRedacted::from_debug(&value)),
            expected
        );
    }

    #[test]
    fn hide_value() {
        assert_eq!(format!("{:?}", Redacted::new("auth-key")), "***");
        assert_eq!(format!("{:?}", Redacted::new(vec![1u8, 2, 3])), "***");
    }

    #[test]
    fn keep_value_accessible() {
        assert_eq!(&*PartlyRedacted::new("secret"), "secret");
        assert_eq!(*Redacted::new("auth-key"), "auth-key");
    }
}
