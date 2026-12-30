//! Byte-preserving argv/path text and byte-oriented output (upstream #3483).
//!
//! The reference's `CLI#argv_text` reads an argument whose bytes are valid
//! UTF-8 as UTF-8 and keeps any other argument as a binary string. Ruby's
//! `File`/`Dir` APIs take that binary string as the path bytes and
//! `Diagnostic#to_s` echoes the bytes verbatim; only the JSON writers, which
//! require UTF-8, raise on it.
//!
//! Rust's `OsString` carries the same raw path bytes. [`CliText`] pairs it with
//! a lossy UTF-8 rendering for the places that only compare ASCII (option
//! names, config keys, JSON's safe-side path field); the byte-echoing writers
//! read [`CliText::bytes`] directly. [`RawText`] is a small byte buffer for
//! those writers, so a non-UTF-8 file name is never forced through a `String`
//! and echoed as U+FFFD.

use std::borrow::Cow;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::ops::Deref;
use std::path::{Path, PathBuf};

/// One argv token or path, keeping the original `OsString` bytes plus a lossy
/// UTF-8 view. On Unix the bytes are exactly the process argument bytes.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CliText {
    raw: OsString,
    lossy: String,
}

impl CliText {
    pub fn from_os(raw: OsString) -> Self {
        let lossy = raw.to_string_lossy().into_owned();
        Self { raw, lossy }
    }

    pub fn from_bytes(bytes: &[u8]) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            Self::from_os(OsString::from_vec(bytes.to_vec()))
        }
        #[cfg(not(unix))]
        {
            Self::from_os(OsString::from(String::from_utf8_lossy(bytes).into_owned()))
        }
    }

    pub fn from_str(s: &str) -> Self {
        Self { raw: OsString::from(s), lossy: s.to_string() }
    }

    pub fn from_string(s: String) -> Self {
        Self { raw: OsString::from(&s), lossy: s }
    }

    /// The lossy UTF-8 view. Valid UTF-8 inputs are unchanged; invalid bytes
    /// appear as U+FFFD. Used only where a UTF-8 `&str` is required (option
    /// matching, config parsing, the safe-side JSON path field).
    pub fn as_str(&self) -> &str {
        &self.lossy
    }

    pub fn as_os_str(&self) -> &OsStr {
        &self.raw
    }

    pub fn as_path(&self) -> &Path {
        Path::new(&self.raw)
    }

    pub fn into_string(self) -> String {
        self.lossy
    }

    /// The original bytes (Unix) or the lossy UTF-8 bytes elsewhere.
    pub fn bytes(&self) -> &[u8] {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            self.raw.as_os_str().as_bytes()
        }
        #[cfg(not(unix))]
        {
            self.lossy.as_bytes()
        }
    }

    /// `true` when the original bytes were not valid UTF-8.
    pub fn is_lossy(&self) -> bool {
        self.raw.to_str().is_none()
    }

    /// Ruby's `String#downcase` on an argv token: a valid-UTF-8 argument folds
    /// Unicode, while a binary (non-UTF-8) argument folds ASCII only
    /// (`"\xffERROR".b.downcase` → `"\xfferror"`), preserving the raw bytes.
    pub fn downcase(&self) -> CliText {
        if self.is_lossy() {
            let bytes: Vec<u8> = self.bytes().iter().map(|b| b.to_ascii_lowercase()).collect();
            CliText::from_bytes(&bytes)
        } else {
            CliText::from_string(self.as_str().to_lowercase())
        }
    }

    /// Ruby's `String#inspect` on an argv token: a binary (non-UTF-8) argument
    /// prints its bytes with `\xNN` escapes (`"\xff".b.inspect` →
    /// `"\\xFF"`), while a valid-UTF-8 argument keeps printable characters.
    pub fn ruby_inspect(&self) -> String {
        if !self.is_lossy() {
            return format!("{:?}", self.as_str());
        }
        let mut out = String::from("\"");
        for &b in self.bytes() {
            match b {
                b'"' => out.push_str("\\\""),
                b'\\' => out.push_str("\\\\"),
                b'\n' => out.push_str("\\n"),
                b'\r' => out.push_str("\\r"),
                b'\t' => out.push_str("\\t"),
                b'\x0c' => out.push_str("\\f"),
                b'\x0b' => out.push_str("\\v"),
                b'\x07' => out.push_str("\\a"),
                b'\x08' => out.push_str("\\b"),
                b'\x1b' => out.push_str("\\e"),
                0x20..=0x7e => out.push(b as char),
                _ => out.push_str(&format!("\\x{b:02X}")),
            }
        }
        out.push('"');
        out
    }

    pub fn split_once_byte(&self, byte: u8) -> Option<(CliText, CliText)> {
        let bytes = self.bytes();
        let pos = bytes.iter().position(|&b| b == byte)?;
        Some((
            CliText::from_bytes(&bytes[..pos]),
            CliText::from_bytes(&bytes[pos + 1..]),
        ))
    }

    pub fn strip_prefix_bytes(&self, prefix: &[u8]) -> Option<CliText> {
        let bytes = self.bytes();
        bytes
            .strip_prefix(prefix)
            .map(CliText::from_bytes)
    }
}

impl Deref for CliText {
    type Target = str;
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for CliText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl AsRef<Path> for CliText {
    fn as_ref(&self) -> &Path {
        self.as_path()
    }
}

impl AsRef<OsStr> for CliText {
    fn as_ref(&self) -> &OsStr {
        self.as_os_str()
    }
}

impl AsRef<str> for CliText {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl From<&str> for CliText {
    fn from(s: &str) -> Self {
        CliText::from_str(s)
    }
}

impl From<String> for CliText {
    fn from(s: String) -> Self {
        CliText::from_string(s)
    }
}

impl From<OsString> for CliText {
    fn from(s: OsString) -> Self {
        CliText::from_os(s)
    }
}

impl From<&CliText> for CliText {
    fn from(s: &CliText) -> Self {
        s.clone()
    }
}

impl PartialEq<str> for CliText {
    fn eq(&self, other: &str) -> bool {
        self.bytes() == other.as_bytes()
    }
}

impl PartialEq<&str> for CliText {
    fn eq(&self, other: &&str) -> bool {
        self.bytes() == other.as_bytes()
    }
}

impl PartialEq<String> for CliText {
    fn eq(&self, other: &String) -> bool {
        self.bytes() == other.as_bytes()
    }
}

/// Input path types accepted by the analysis/expansion helpers. `CliText`
/// preserves argv bytes; `&str`/`String` (config paths, tests, other
/// subcommands) become their UTF-8 bytes.
pub trait PathText {
    fn to_cli_text(&self) -> CliText;
}

impl PathText for str {
    fn to_cli_text(&self) -> CliText {
        CliText::from_str(self)
    }
}

impl PathText for String {
    fn to_cli_text(&self) -> CliText {
        CliText::from_string(self.clone())
    }
}

impl PathText for CliText {
    fn to_cli_text(&self) -> CliText {
        self.clone()
    }
}

impl<T: PathText + ?Sized> PathText for &T {
    fn to_cli_text(&self) -> CliText {
        (*self).to_cli_text()
    }
}

/// Output-path sink for `collect_rb_files`/`expand_check_paths_excluding`:
/// `String` keeps the existing lossy behavior for other commands; `CliText`
/// preserves the directory-entry bytes for `check`.
pub trait PathSink: Sized + AsRef<str> {
    fn from_path_buf(path: PathBuf) -> Self;
}

impl PathSink for String {
    fn from_path_buf(path: PathBuf) -> Self {
        path.to_string_lossy().into_owned()
    }
}

impl PathSink for CliText {
    fn from_path_buf(path: PathBuf) -> Self {
        CliText::from_os(path.into_os_string())
    }
}

/// A byte buffer for CLI output that may echo raw path bytes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RawText(Vec<u8>);

impl RawText {
    pub fn new() -> Self {
        Self(Vec::new())
    }

    pub fn from_str(s: &str) -> Self {
        Self(s.as_bytes().to_vec())
    }

    pub fn push_str(&mut self, s: &str) {
        self.0.extend_from_slice(s.as_bytes());
    }

    pub fn push_bytes(&mut self, bytes: &[u8]) {
        self.0.extend_from_slice(bytes);
    }

    pub fn push_cli(&mut self, text: &CliText) {
        self.push_bytes(text.bytes());
    }

    pub fn as_str_lossy(&self) -> Cow<'_, str> {
        String::from_utf8_lossy(&self.0)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn write_stdout(&self) {
        use std::io::Write;
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(&self.0);
        let _ = out.flush();
    }

    pub fn write_stderr(&self) {
        use std::io::Write;
        let mut err = std::io::stderr().lock();
        let _ = err.write_all(&self.0);
        let _ = err.flush();
    }
}

impl From<String> for RawText {
    fn from(s: String) -> Self {
        Self(s.into_bytes())
    }
}

impl From<&str> for RawText {
    fn from(s: &str) -> Self {
        RawText::from_str(s)
    }
}

impl fmt::Display for RawText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.as_str_lossy())
    }
}

impl PartialEq<str> for RawText {
    fn eq(&self, other: &str) -> bool {
        self.0 == other.as_bytes()
    }
}

impl PartialEq<&str> for RawText {
    fn eq(&self, other: &&str) -> bool {
        self.0 == other.as_bytes()
    }
}
