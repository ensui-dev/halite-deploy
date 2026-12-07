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

/// A release version `vMAJOR.MINOR.PATCH`: each part 1–4 decimal digits, no leading zeros;
/// or a candidate version `vMAJOR.MINOR.PATCH-rc.N` (N from 1, same digit rule), which
/// only QA stages of a deployment chain accept (epic E7, decision D64).
///
/// Ordering is semantic-version order (`v1.10.0` > `v1.9.0`), with a version's
/// candidates before it (`v1.5.0-rc.1` < `v1.5.0-rc.2` < `v1.5.0`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Version {
    major: u16,
    minor: u16,
    patch: u16,
    rc: Option<u16>,
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        let key = |v: &Self| (v.major, v.minor, v.patch, v.rc.map_or(u32::MAX, u32::from));
        key(self).cmp(&key(other))
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Version {
    const RULE: &'static str = "expected vMAJOR.MINOR.PATCH or vMAJOR.MINOR.PATCH-rc.N, each number 1-4 digits without leading zeros";

    /// Whether this is a candidate version (`-rc.N`).
    #[must_use]
    pub const fn is_candidate(self) -> bool {
        self.rc.is_some()
    }

    /// The candidate number, for a candidate version.
    #[must_use]
    pub const fn candidate(self) -> Option<u16> {
        self.rc
    }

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
        let (rest, rc) = match rest.split_once("-rc.") {
            Some((release, n)) => match Self::part(n) {
                Some(n) if n > 0 => (release, Some(n)),
                _ => return Err(err()),
            },
            None => (rest, None),
        };
        let mut parts = rest.split('.');
        let (Some(a), Some(b), Some(c), None) = (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(err());
        };
        match (Self::part(a), Self::part(b), Self::part(c)) {
            (Some(major), Some(minor), Some(patch)) => Ok(Self { major, minor, patch, rc }),
            _ => Err(err()),
        }
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "v{}.{}.{}", self.major, self.minor, self.patch)?;
        match self.rc {
            Some(n) => write!(f, "-rc.{n}"),
            None => Ok(()),
        }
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

const fn reference_char(c: u8) -> bool {
    c.is_ascii_graphic()
}

/// Not `-` first, so a script's option parser can't read a reference as an option.
const fn reference_first(c: u8) -> bool {
    reference_char(c) && c != b'-'
}

checked_string!(
    /// Where a data export can be found, as the project's own script reported it (an object
    /// key, a URL, a file name…): opaque to Halite, passed back to the importing script as
    /// one argument. 1–1024 printable ASCII characters, no spaces, not starting with `-`.
    DataRef,
    "data reference",
    "expected 1-1024 printable ASCII characters without spaces, not starting with -",
    1..=1024,
    reference_first,
    reference_char
);

/// Defines a string newtype checked by a function of the whole text.
macro_rules! checked_text {
    ($(#[$doc:meta])* $name:ident, $kind:literal, $rule:literal, $check:expr) => {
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
                let check: fn(&str) -> bool = $check;
                if check(s) { Ok(Self(s.to_owned())) } else { Err(InvalidValue::new($kind, s, $rule)) }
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

/// The most registry repositories one project lists.
pub const MAX_IMAGES: usize = 10;

/// Whether `image` is a registry repository reference like `ghcr.io/owner/name`: lowercase
/// letters, digits and `. - _ / :`, with a `/`, at most 200 bytes, not starting with
/// `/ . -`, without `..`.
#[must_use]
pub fn valid_image(image: &str) -> bool {
    !image.is_empty()
        && image.len() <= 200
        && image.contains('/')
        && image.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b".-_/:".contains(&b))
        && !image.starts_with(['/', '.', '-'])
        && !image.contains("..")
}

checked_text!(
    /// A registry repository the project's images come from, e.g. `ghcr.io/owner/name`
    /// (epic F1, story S1): see [`valid_image`].
    ImageRef,
    "image",
    "expected a registry repository like ghcr.io/owner/name (lowercase, at most 200 characters)",
    valid_image
);

/// 1–`max` characters, no control characters except those allowed, and no space or line
/// break at either end.
fn plain_text(s: &str, max: usize, newlines: bool) -> bool {
    let count = s.chars().count();
    (1..=max).contains(&count)
        && s.trim() == s
        && s.chars().all(|c| !c.is_control() || (newlines && c == '\n'))
}

checked_text!(
    /// A project's display name (epic F1, story S1): 1–80 characters, no control
    /// characters, no spaces at either end.
    DisplayName,
    "display name",
    "expected 1-80 characters without control characters or spaces at either end",
    |s| plain_text(s, 80, false)
);

checked_text!(
    /// A project's description (epic F1, story S1): 1–500 characters, line breaks allowed
    /// but no other control characters, no space or line break at either end.
    Description,
    "description",
    "expected 1-500 characters, without control characters other than line breaks",
    |s| plain_text(s, 500, true)
);

checked_text!(
    /// A project's deploy time limit (epic F1, story S2): a whole number of seconds,
    /// minutes or hours, e.g. `90s`, `45m`, `2h`; at most 24 hours.
    JobTimeout,
    "timeout",
    "expected a number followed by s, m or h, like 45m, at most 24h",
    |s| timeout_seconds(s).is_some()
);

/// The seconds a [`JobTimeout`] text stands for, if it's valid.
#[must_use]
pub fn timeout_seconds(s: &str) -> Option<u64> {
    let i = s.find(|c: char| !c.is_ascii_digit())?;
    let (number, unit) = s.split_at(i);
    if number.is_empty() || number.len() > 5 || number.starts_with('0') {
        return None;
    }
    let n: u64 = number.parse().ok()?;
    let secs = match unit {
        "s" => n,
        "m" => n * 60,
        "h" => n * 3600,
        _ => return None,
    };
    (secs <= 86_400).then_some(secs)
}

/// A one-time enrolment token: `hl1_` followed by 64 lowercase hex digits (256 random
/// bits). It's a secret: [`fmt::Debug`] never shows it.
#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Token(String);

impl Token {
    /// The prefix every token starts with (versions the format).
    pub const PREFIX: &'static str = "hl1_";

    /// The secret text (only for sending it and hashing it).
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(hl1_…)")
    }
}

impl FromStr for Token {
    type Err = InvalidValue;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let ok = s.len() == Self::PREFIX.len() + 64
            && s.starts_with(Self::PREFIX)
            && s[Self::PREFIX.len()..].bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        // The rejected text isn't echoed: it may be a real token with a typo.
        if ok {
            Ok(Self(s.to_owned()))
        } else {
            Err(InvalidValue::new("token", "", "expected hl1_ and 64 hex digits"))
        }
    }
}

impl TryFrom<String> for Token {
    type Error = InvalidValue;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        s.parse()
    }
}

impl From<Token> for String {
    fn from(v: Token) -> Self {
        v.0
    }
}

/// Longest PEM text (certificate chain or certificate request) in bytes.
pub const MAX_PEM: usize = 16 * 1024;

/// PEM text: a certificate, chain or certificate request. Printable ASCII and line
/// breaks only, at most [`MAX_PEM`] bytes, with at least one `-----BEGIN` line.
/// (Whether the content is a valid certificate is checked by whoever uses it.)
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Pem(String);

impl Pem {
    /// The text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for Pem {
    type Err = InvalidValue;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let ok = s.len() <= MAX_PEM
            && s.contains("-----BEGIN ")
            && s.bytes().all(|b| b == b'\n' || b == b'\r' || (0x20..0x7f).contains(&b));
        if ok {
            Ok(Self(s.to_owned()))
        } else {
            Err(InvalidValue::new("PEM text", s, "expected PEM, printable ASCII, at most 16 KiB"))
        }
    }
}

impl TryFrom<String> for Pem {
    type Error = InvalidValue;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        s.parse()
    }
}

impl From<Pem> for String {
    fn from(v: Pem) -> Self {
        v.0
    }
}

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
        assert!(v("v1.5.0-rc.1") < v("v1.5.0-rc.2"));
        assert!(v("v1.5.0-rc.2") < v("v1.5.0-rc.10"));
        assert!(v("v1.5.0-rc.9") < v("v1.5.0"));
        assert!(v("v1.4.9") < v("v1.5.0-rc.1"));
    }

    #[test]
    fn candidate_versions_parse_and_print() {
        let v: Version = "v1.5.0-rc.2".parse().unwrap();
        assert!(v.is_candidate());
        assert_eq!((v.major(), v.minor(), v.patch(), v.candidate()), (1, 5, 0, Some(2)));
        assert_eq!(v.to_string(), "v1.5.0-rc.2");
        assert!(!"v1.5.0".parse::<Version>().unwrap().is_candidate());
        for bad in [
            "v1.5.0-rc.0",
            "v1.5.0-rc.01",
            "v1.5.0-rc.",
            "v1.5.0-rc",
            "v1.5.0-rc.1.2",
            "v1.5.0-rc.12345",
            "v1.5.0-RC.1",
            "v1.5.0-rc.-1",
            "v1.5.0-rc.1-rc.2",
            "v1.5-rc.1",
        ] {
            assert!(bad.parse::<Version>().is_err(), "{bad:?}");
        }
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
    fn tokens_are_strict_and_never_shown() {
        let good = format!("hl1_{}", "a1".repeat(32));
        let t: Token = good.parse().unwrap();
        assert_eq!(t.expose(), good);
        assert_eq!(format!("{t:?}"), "Token(hl1_…)");
        for bad in [
            String::new(),
            "hl1_".into(),
            format!("hl2_{}", "a".repeat(64)),
            format!("hl1_{}", "A".repeat(64)),
            format!("hl1_{}", "a".repeat(63)),
            format!("hl1_{} ", "a".repeat(64)),
        ] {
            let err = bad.parse::<Token>().unwrap_err();
            assert_eq!(err.preview, "", "rejected tokens aren't echoed");
        }
    }

    #[test]
    fn pem_text_is_bounded_ascii() {
        let pem = "-----BEGIN CERTIFICATE REQUEST-----\nMIIB\n-----END CERTIFICATE REQUEST-----\n";
        assert!(pem.parse::<Pem>().is_ok());
        assert!("not pem".parse::<Pem>().is_err());
        assert!(format!("-----BEGIN X-----\n{}", "A".repeat(MAX_PEM)).parse::<Pem>().is_err());
        assert!("-----BEGIN X-----\u{0}".parse::<Pem>().is_err());
        assert!("-----BEGIN X-----é".parse::<Pem>().is_err());
    }

    #[test]
    fn error_messages_show_only_a_preview() {
        let err = "x".repeat(10_000).parse::<Version>().unwrap_err();
        assert_eq!(err.preview.chars().count(), PREVIEW_LEN);
        assert!(err.to_string().len() < 200);
    }
}
