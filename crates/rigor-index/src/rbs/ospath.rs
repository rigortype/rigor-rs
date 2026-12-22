//! Ruby's `rb_str_normalize_ospath` (`file.c`, 4.0.5): the composition
//! `Dir.glob` gives a literal segment's on-disk name on macOS. It is the
//! system's NFC, applied around three ranges Ruby copies through untouched.

use std::borrow::Cow;

/// `name` as the reference's glob spells it. Identity off macOS.
pub(super) fn compose(name: &str) -> Cow<'_, str> {
    if !cfg!(target_os = "macos") || name.is_ascii() {
        return Cow::Borrowed(name);
    }
    let kept = |c| matches!(c, '\u{2000}'..='\u{2FFF}' | '\u{F900}'..='\u{FAFF}' | '\u{2F800}'..='\u{2FAFF}');
    let mut out = String::with_capacity(name.len());
    for chunk in name.split_inclusive(kept) {
        let tail = chunk.chars().next_back().filter(|&c| kept(c));
        out.push_str(&nfc(&chunk[..chunk.len() - tail.map_or(0, char::len_utf8)]));
        out.extend(tail);
    }
    Cow::Owned(out)
}

/// `CFStringNormalize(…, kCFStringNormalizationFormC)`, the call Ruby makes,
/// so the Unicode version is the host's on both sides.
#[cfg(target_os = "macos")]
fn nfc(text: &str) -> String {
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CFRange {
        location: isize,
        length: isize,
    }
    const UTF8: u32 = 0x0800_0100;
    const FORM_C: isize = 2;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFStringCreateWithBytes(
            alloc: *const c_void,
            bytes: *const u8,
            len: isize,
            encoding: u32,
            external: u8,
        ) -> *const c_void;
        fn CFStringCreateMutableCopy(
            alloc: *const c_void,
            max_len: isize,
            string: *const c_void,
        ) -> *mut c_void;
        fn CFStringNormalize(string: *mut c_void, form: isize);
        fn CFStringGetLength(string: *const c_void) -> isize;
        fn CFStringGetBytes(
            string: *const c_void,
            range: CFRange,
            encoding: u32,
            loss_byte: u8,
            external: u8,
            buffer: *mut u8,
            max_len: isize,
            used_len: *mut isize,
        ) -> isize;
        fn CFRelease(object: *const c_void);
    }

    // SAFETY: `text` outlives the copying constructor, both CF objects are
    // null-checked and released once, and the second `CFStringGetBytes` writes
    // at most the `len` bytes the first one measured.
    unsafe {
        let string =
            CFStringCreateWithBytes(null(), text.as_ptr(), text.len() as isize, UTF8, 0);
        if string.is_null() {
            return text.to_string();
        }
        let mutable = CFStringCreateMutableCopy(null(), 0, string);
        CFRelease(string);
        if mutable.is_null() {
            return text.to_string();
        }
        CFStringNormalize(mutable, FORM_C);
        let all = CFRange { location: 0, length: CFStringGetLength(mutable) };
        let mut len = 0;
        CFStringGetBytes(mutable, all, UTF8, b'?', 0, null_mut(), 0, &mut len);
        let mut out = vec![0u8; len as usize];
        CFStringGetBytes(mutable, all, UTF8, b'?', 0, out.as_mut_ptr(), len, &mut len);
        CFRelease(mutable);
        out.truncate(len as usize);
        String::from_utf8(out).unwrap_or_else(|_| text.to_string())
    }
}

#[cfg(not(target_os = "macos"))]
fn nfc(text: &str) -> String {
    text.to_string()
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::compose;

    /// Each row measured against the reference's glob (Ruby 4.0.5).
    #[test]
    fn composes_as_ruby_does() {
        for (stored, want) in [
            ("s\u{301}g", "\u{15b}g"),
            ("a\u{301}\u{323}", "\u{1ea1}\u{301}"),
            ("a\u{344}", "\u{e4}\u{301}"),
            ("a\u{1100}\u{1161}", "a\u{ac00}"),
            ("a\u{2126}e\u{301}", "a\u{2126}\u{e9}"),
            ("a\u{f900}e\u{301}", "a\u{f900}\u{e9}"),
            ("a\u{2190}\u{338}", "a\u{2190}\u{338}"),
        ] {
            assert_eq!(compose(stored), want, "{stored:?}");
        }
    }
}
