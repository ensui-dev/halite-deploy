//! Validated value types used inside messages.
//!
//! Each type can only hold a valid value: parsing (from text or from JSON) checks
//! it once, so code that receives one never has to check again. Error messages
//! show at most [`PREVIEW_LEN`] characters of the rejected input, because the input
//! may come from the network.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// Longest excerpt of rejected input shown in an error message.
pub const PREVIEW_LEN: usize = 64;

/// Longest log line in bytes; longer lines are cut by [`LogLine::truncate`].
pub const MAX_LOG_LINE: usize = 4096;

/// A value that failed validation.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid {kind} {preview:?}: {rule}")]
pub struct InvalidValue {
    /// What was being parsed, e.g. `version`.
    pub kind: &'static str,
    /// The start of the rejected input.
    pub preview: String,
    /// The rule it broke.
    pub rule: &'static str,
}

impl InvalidValue {
    fn new(kind: &'static str, input: &str, rule: &'static str) -> Self {
        let preview = input.chars().take(PREVIEW_LEN).collect();
        Self { kind, preview, rule }
    }
}

/// A release version `vMAJOR.MINOR.PATCH`: each part 1–4 decimal digits, no leading zeros.
///
/// Ordering is semantic-version order (`v1.10.0` > `v1.9.0`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Version {
    major: u16,
    minor: u16,
    patch: u16,
}

impl Version {
    const RULE: &'static str = "expected vMAJOR.MINOR.PATCH, each part 1-4 digits without leading zeros";

    /// The major part.
    #[must_use]
    pub const fn major(self) -> u16 {
        self.major
    }

    /// The minor part.
    #[must_use]
    pub const fn minor(self) -> u16 {
        self.minor
    }

    /// The patch part.
    #[must_use]
    pub const fn patch(self) -> u16 {
        self.patch
    }

    fn part(s: &str) -> Option<u16> {
        let ok_len = (1..=4).contains(&s.len());
        let digits = s.bytes().all(|b| b.is_ascii_digit());
        let no_leading_zero = s == "0" || !s.starts_with('0');
        if ok_len && digits && no_leading_zero { s.parse().ok() } else { None }
    }
}

impl FromStr for Version {
    type Err = InvalidValue;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let err = || InvalidValue::new("version", s, Self::RULE);
        let rest = s.strip_prefix('v').ok_or_else(err)?;
        let mut parts = rest.split('.');
        let (Some(a), Some(b), Some(c), None) = (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(err());
        };
        match (Self::part(a), Self::part(b), Self::part(c)) {
            (Some(major), Some(minor), Some(patch)) => Ok(Self { major, minor, patch }),
            _ => Err(err()),
        }
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "v{}.{}.{}", self.major, self.minor, self.patch)
    }
}

impl TryFrom<String> for Version {
    type Error = InvalidValue;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        s.parse()
    }
}

impl From<Version> for String {
    fn from(v: Version) -> Self {
        v.to_string()
    }
}

/// Defines a string newtype checked against a byte-level rule and a length range.
macro_rules! checked_string {
    ($(#[$doc:meta])* $name:ident, $kind:literal, $rule:literal, $len:expr, $first:expr, $rest:expr) => {
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl $name {
            /// The text.
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl FromStr for $name {
            type Err = InvalidValue;
            fn from_str(s: &str) -> Result<Self, Self::Err> {
                let first: fn(u8) -> bool = $first;
                let rest: fn(u8) -> bool = $rest;
                let b = s.as_bytes();
                let ok = ($len).contains(&b.len()) && first(b[0]) && b[1..].iter().all(|&c| rest(c));
                if ok { Ok(Self(s.to_owned())) } else { Err(InvalidValue::new($kind, s, $rule)) }
            }
        }

        impl TryFrom<String> for $name {
            type Error = InvalidValue;
            fn try_from(s: String) -> Result<Self, Self::Error> {
                s.parse()
            }
        }

        impl From<$name> for String {
            fn from(v: $name) -> Self {
                v.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

const fn lower_digit(c: u8) -> bool {
    c.is_ascii_lowercase() || c.is_ascii_digit()
}

const fn lower_digit_dash(c: u8) -> bool {
    lower_digit(c) || c == b'-'
}

const fn label_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'@' | b'+' | b'-')
}

checked_string!(
    /// A project name from the agent's config: lowercase letters, digits and dashes, 1–63 characters,
    /// starting with a letter or digit.
    ProjectName,
    "project name",
    "expected 1-63 of a-z 0-9 -, starting with a-z or 0-9",
    1..=63,
    lower_digit,
    lower_digit_dash
);

checked_string!(
    /// A user login recorded with deploys (same rule as GitHub logins, lowercase): 1–39 characters.
    Login,
    "login",
    "expected 1-39 of a-z 0-9 -, starting with a-z or 0-9",
    1..=39,
    lower_digit,
    lower_digit_dash
);

checked_string!(
    /// A short machine label: service names, service states, agent versions, non-release versions
    /// such as `main@abc1234`. 1–64 of letters, digits and `. _ @ + -`.
    Label,
    "label",
    "expected 1-64 of A-Z a-z 0-9 . _ @ + -",
    1..=64,
    label_char,
    label_char
);

/// A version as reported by a deploy script: a release, or another label such as `main@abc1234`.
///
/// Only [`VersionLabel::Release`] values are ever offered as deploy targets.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum VersionLabel {
    /// A `vX.Y.Z` release.
    Release(Version),
    /// Anything else the script reports (never parses as a release).
    Other(Label),
}

impl FromStr for VersionLabel {
    type Err = InvalidValue;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.parse::<Version>() {
            Ok(v) => Ok(Self::Release(v)),
            Err(_) => s.parse().map(Self::Other),
        }
    }
}

impl TryFrom<String> for VersionLabel {
    type Error = InvalidValue;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        s.parse()
    }
}

impl From<VersionLabel> for String {
    fn from(v: VersionLabel) -> Self {
        v.to_string()
    }
}

impl fmt::Display for VersionLabel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Release(v) => v.fmt(f),
            Self::Other(l) => l.fmt(f),
        }
    }
}

/// One line of output: at most [`MAX_LOG_LINE`] bytes, no line breaks. Displayed as escaped text.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct LogLine(String);

impl LogLine {
    /// Makes a line from any text: line breaks become spaces, and text longer than
    /// [`MAX_LOG_LINE`] bytes is cut at a character boundary and ends with `…`.
    #[must_use]
    pub fn truncate(text: &str) -> Self {
        let mut line: String = text.chars().map(|c| if c == '\n' || c == '\r' { ' ' } else { c }).collect();
        if line.len() > MAX_LOG_LINE {
            let mut cut = MAX_LOG_LINE - '…'.len_utf8();
            while !line.is_char_boundary(cut) {
                cut -= 1;
            }
            line.truncate(cut);
            line.push('…');
        }
        Self(line)
    }

    /// The text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for LogLine {
    type Error = InvalidValue;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        if s.len() > MAX_LOG_LINE {
            Err(InvalidValue::new("log line", &s, "longer than 4096 bytes"))
        } else if s.contains(['\n', '\r']) {
            Err(InvalidValue::new("log line", &s, "contains a line break"))
        } else {
            Ok(Self(s))
        }
    }
}

impl From<LogLine> for String {
    fn from(v: LogLine) -> Self {
        v.0
    }
}

impl fmt::Display for LogLine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_parse_and_print() {
        let v: Version = "v1.20.3".parse().unwrap();
        assert_eq!((v.major(), v.minor(), v.patch()), (1, 20, 3));
        assert_eq!(v.to_string(), "v1.20.3");
        assert_eq!("v0.0.0".parse::<Version>().unwrap().to_string(), "v0.0.0");
        assert_eq!("v9999.9999.9999".parse::<Version>().unwrap().major(), 9999);
    }

    #[test]
    fn versions_order_semantically() {
        let v = |s: &str| s.parse::<Version>().unwrap();
        assert!(v("v1.10.0") > v("v1.9.9"));
        assert!(v("v2.0.0") > v("v1.99.99"));
        assert!(v("v1.2.10") > v("v1.2.9"));
    }

    /// Every bad version from the prototype test suite, plus leading zeros and oddities.
    #[test]
    fn bad_versions_are_rejected() {
        for bad in [
            "1.2.3",
            "v1.2",
            "v1.2.3.4",
            "v12345.0.0",
            "v1.2.3; rm -rf /",
            " v1.2.3",
            "v1.2.3 ",
            "V1.2.3",
            "v.1.2",
            "v1..2",
            "v1.2.",
            "v1.2.-3",
            "$(id)",
            "v1.2.3 v4",
            "v1.2.3\0x",
            "v01.2.3",
            "v1.02.3",
            "v1.2.03",
            "v",
            "",
            "v1.2.3\n",
            "v+1.2.3",
            "v1.2.3-rc1",
            "v١.٢.٣",
            "v1.2.3\u{200b}",
        ] {
            let err = bad.parse::<Version>().unwrap_err();
            assert_eq!(err.kind, "version", "{bad:?}");
        }
    }

    #[test]
    fn names_follow_their_rules() {
        assert!("vclubroom".parse::<ProjectName>().is_ok());
        assert!("a".parse::<ProjectName>().is_ok());
        assert!("x".repeat(63).parse::<ProjectName>().is_ok());
        for bad in ["", "-x", "X", "a b", "../etc", "a/b", "a_b", "é", &"x".repeat(64)] {
            assert!(bad.parse::<ProjectName>().is_err(), "{bad:?}");
        }
        assert!("mario-f".parse::<Login>().is_ok());
        assert!("x".repeat(40).parse::<Login>().is_err());
        assert!("main@abc1234".parse::<Label>().is_ok());
        for bad in ["", "reverted ok", "a\tb", "<script>", &"x".repeat(65)] {
            assert!(bad.parse::<Label>().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn version_labels_prefer_releases() {
        assert_eq!(
            "v1.2.3".parse::<VersionLabel>().unwrap(),
            VersionLabel::Release("v1.2.3".parse().unwrap())
        );
        assert!(matches!("main@abc1234".parse::<VersionLabel>().unwrap(), VersionLabel::Other(_)));
        assert!("main @x".parse::<VersionLabel>().is_err());
    }

    #[test]
    fn log_lines_are_single_bounded_lines() {
        assert!(LogLine::try_from("ok".to_owned()).is_ok());
        assert!(LogLine::try_from("a\nb".to_owned()).is_err());
        assert!(LogLine::try_from("x".repeat(MAX_LOG_LINE + 1)).is_err());
        assert_eq!(LogLine::truncate("a\r\nb").as_str(), "a  b");
        let long = LogLine::truncate(&"é".repeat(MAX_LOG_LINE));
        assert!(long.as_str().len() <= MAX_LOG_LINE && long.as_str().ends_with('…'));
        assert!(LogLine::try_from(long.as_str().to_owned()).is_ok());
    }

    #[test]
    fn error_messages_show_only_a_preview() {
        let err = "x".repeat(10_000).parse::<Version>().unwrap_err();
        assert_eq!(err.preview.chars().count(), PREVIEW_LEN);
        assert!(err.to_string().len() < 200);
    }
}
