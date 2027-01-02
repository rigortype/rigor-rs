//! Issue #129 / ADR-0044 § "Environment-parity gate": whether the run the
//! reference makes is PROVABLY the run the port models, for the
//! `rigor:v1:conforms-to` scan only.
//!
//! Three review rounds found the same lesson: every false positive the port's
//! BUILD model did not cause came from the reference running in a different
//! environment or reading a different configuration (a rejected config, a
//! YAML-1.1 boolean, a `~` path, a glob metacharacter, an rbs collection it
//! skips, a lockfile source the port does not parse, a run with no Ruby file
//! and therefore no environment at all). That set is open-ended, so the scan
//! stands down unless each clause here proves parity; every clause is
//! oracle-justified in the ADR. The index-side clauses (a project `.rbs` the
//! port cannot parse, a NUL byte, `use` / `resolve-type-names`) live in
//! `rigor_index`'s conformance builder.
//!
//! None of these divergences is fixed here for any OTHER rule: they are
//! pre-existing and listed as follow-ups in the ADR.

use std::path::{Component, Path, PathBuf};

// ---------------------------------------------------------------------------
// A strict YAML subset with Psych (YAML 1.1) typing
// ---------------------------------------------------------------------------

/// One scalar as written: its text, and whether it was quoted.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Scalar {
    text: String,
    quoted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Node {
    Null,
    Scalar(Scalar),
    Seq(Vec<Scalar>),
    Map(Vec<(Scalar, Scalar)>),
}

/// Parse `text` as the narrow YAML subset every accepted config must fit:
/// top-level `key: scalar`, `key: []` / `key: {}`, or `key:` followed by ONE
/// level of block sequence (`- scalar`, indented or not) or block mapping
/// (`sub: scalar`). Comments, blank lines, CRLF and a leading `---` are
/// allowed. Anything else — anchors, aliases, tags, flow collections with
/// content, block scalars, multi-line or escaped scalars, tabs, nesting,
/// duplicate keys, a second document — is `None`: the gate cannot prove
/// what Psych makes of it.
fn parse_subset(text: &str) -> Option<Vec<(String, Node)>> {
    // libyaml (Psych) also BREAKS lines on NEL U+0085, LS U+2028 and PS
    // U+2029 — even inside a comment, so `# note<LS>cache: 5` hides a key
    // from a `\n`-only reader (oracle: the reference then rejects the
    // config) — and rejects every non-printable character. The subset is
    // `\n`, a CR only before it, and printable characters without those
    // three or a BOM.
    if !text.chars().all(yaml_char_ok) {
        return None;
    }
    let mut lines: Vec<(usize, &str)> = Vec::new();
    for (i, raw) in text.split('\n').enumerate() {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if line.contains('\t') || line.contains('\r') {
            return None;
        }
        let trimmed = line.trim_start_matches(' ');
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if i == 0 && line.trim_end_matches(' ') == "---" && lines.is_empty() {
            continue;
        }
        if line.starts_with("---") || line.starts_with("...") {
            return None;
        }
        lines.push((line.len() - trimmed.len(), line.trim_end_matches(' ')));
    }
    let mut out: Vec<(String, Node)> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let (indent, line) = lines[i];
        if indent != 0 || line.starts_with('-') {
            return None;
        }
        let (key, rest) = line.split_once(':')?;
        if !key.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            return None;
        }
        if !rest.is_empty() && !rest.starts_with(' ') {
            return None;
        }
        if out.iter().any(|(k, _)| k == key) {
            return None;
        }
        i += 1;
        let rest = strip_comment(rest.trim_matches(' '));
        let node = if rest.is_empty() {
            let mut children: Vec<(usize, &str)> = Vec::new();
            while i < lines.len() && (lines[i].0 > 0 || lines[i].1.starts_with('-')) {
                children.push(lines[i]);
                i += 1;
            }
            block_node(&children)?
        } else if rest == "[]" {
            Node::Seq(Vec::new())
        } else if rest == "{}" {
            Node::Map(Vec::new())
        } else {
            Node::Scalar(scalar(rest)?)
        };
        out.push((key.to_string(), node));
    }
    Some(out)
}

/// A character both YAML readers treat as ordinary text (libyaml's
/// `is_printable` minus its extra line breaks and the BOM), or `\n` / `\r`.
fn yaml_char_ok(c: char) -> bool {
    matches!(c, '\n' | '\r' | ' '..='~')
        || (c >= '\u{a0}'
            && !matches!(c, '\u{2028}' | '\u{2029}' | '\u{feff}')
            && c != '\u{fffe}'
            && c != '\u{ffff}')
}

fn block_node(children: &[(usize, &str)]) -> Option<Node> {
    let Some(&(indent, first)) = children.first() else {
        return Some(Node::Null);
    };
    if children.iter().any(|&(ind, _)| ind != indent) {
        return None;
    }
    if first.trim_start_matches(' ').starts_with('-') {
        let mut items = Vec::new();
        for &(_, line) in children {
            let item = line.trim_start_matches(' ').strip_prefix("- ")?;
            items.push(scalar(strip_comment(item.trim_matches(' ')))?);
        }
        return Some(Node::Seq(items));
    }
    if indent == 0 {
        return None;
    }
    let mut entries: Vec<(Scalar, Scalar)> = Vec::new();
    for &(_, line) in children {
        let (k, v) = split_map_entry(line.trim_start_matches(' '))?;
        let v = strip_comment(v.trim_matches(' '));
        if v.is_empty() || entries.iter().any(|(ek, _)| ek.text == k.text) {
            return None;
        }
        entries.push((k, scalar(v)?));
    }
    Some(Node::Map(entries))
}

/// `key: value` inside a block mapping; the key plain or quoted.
fn split_map_entry(line: &str) -> Option<(Scalar, &str)> {
    if let Some(q) = line.chars().next().filter(|c| *c == '"' || *c == '\'') {
        let end = line[1..].find(q)? + 1;
        let key = &line[1..end];
        let rest = line[end + 1..].strip_prefix(':')?;
        if key.contains('\\') || (!rest.is_empty() && !rest.starts_with(' ')) {
            return None;
        }
        return Some((Scalar { text: key.to_string(), quoted: true }, rest));
    }
    let (k, rest) = line.split_once(": ").or_else(|| line.strip_suffix(':').map(|k| (k, "")))?;
    Some((scalar(k)?, rest))
}

/// Drop a trailing ` # comment` (YAML needs the space before `#`) outside
/// quotes.
fn strip_comment(s: &str) -> &str {
    let mut quote: Option<char> = None;
    let mut prev_space = true;
    for (i, c) in s.char_indices() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if (c == '"' || c == '\'') && i == 0 => quote = Some(c),
            None if c == '#' && prev_space => return s[..i].trim_end_matches(' '),
            None => {}
        }
        prev_space = c == ' ';
    }
    s
}

/// One scalar in the subset: a quoted string without escapes or embedded
/// quotes, or a plain scalar that does not open with a YAML indicator.
fn scalar(s: &str) -> Option<Scalar> {
    let s = s.trim_matches(' ');
    if let Some(q) = s.chars().next().filter(|c| *c == '"' || *c == '\'') {
        let inner = s.strip_prefix(q)?.strip_suffix(q)?;
        if inner.contains(q) || inner.contains('\\') {
            return None;
        }
        return Some(Scalar { text: inner.to_string(), quoted: true });
    }
    let first = s.chars().next()?;
    if "-?:,[]{}#&*!|>'\"%@`".contains(first) || s.contains(": ") || s.ends_with(':') {
        return None;
    }
    Some(Scalar { text: s.to_string(), quoted: false })
}

/// Psych reads this scalar as a `String` equal to its text, and so does
/// `serde_yaml`: a quoted scalar, or a plain one built only from name and
/// path characters that YAML 1.1 does not type (no boolean or null word, no
/// number, no `.inf` / `.nan`, no leading digit, sign or dot-digit).
fn is_string(s: &Scalar) -> bool {
    if s.quoted {
        return true;
    }
    let t = s.text.as_str();
    let mut cs = t.chars();
    let ok_start = match cs.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' || c == '/' => true,
        // `.` alone, `./x`, `.sig` — but not `.5` (a float).
        Some('.') => cs.next().is_none_or(|c| c.is_ascii_alphabetic() || c == '_' || c == '/'),
        _ => false,
    };
    let lower = t.to_ascii_lowercase();
    ok_start
        && t.chars().all(|c| c.is_ascii_alphanumeric() || "_./@+-".contains(c))
        && !matches!(
            lower.as_str(),
            "yes" | "no" | "true" | "false" | "on" | "off" | "null" | ".inf" | ".nan"
        )
}

fn strings(node: &Node) -> Option<Vec<&str>> {
    match node {
        Node::Seq(items) => items.iter().map(|s| is_string(s).then_some(s.text.as_str())).collect(),
        _ => None,
    }
}

/// The strings of a key the reference reads as `Array(x).map(&:to_s)`:
/// a sequence, or (issue #199) a lone string scalar — a one-element list on
/// both engines ([`crate::config`]'s shared `ruby_array` reader).
fn array_strings(node: &Node) -> Option<Vec<&str>> {
    match node {
        Node::Scalar(s) => is_string(s).then(|| vec![s.text.as_str()]),
        n => strings(n),
    }
}

/// The top-level keys the reference's `Configuration` owns
/// (`KNOWN_KEYS`: its `DEFAULTS`, `includes`, the reserved `rigor_rs`).
const REFERENCE_KNOWN_KEYS: &[&str] = &[
    "target_ruby", "paths", "exclude", "plugins", "disable", "libraries", "signature_paths",
    "lsp", "pre_eval", "baseline", "fold_platform_specific_paths", "parameter_inference", "effects",
    "cache", "plugins_isolation", "plugins_io", "severity_profile", "severity_overrides",
    "bleeding_edge", "dependencies", "parallel", "bundler", "rbs_collection", "includes",
    "rigor_rs",
];

/// Whether the config text is one the reference provably loads WITHOUT
/// error and reads the way the port does (read in
/// `lib/rigor/configuration.rb` at the pin). Each accepted key's value shape
/// is one whose coercion was read and probed; every other known key stands
/// the scan down (its validation or its effect on the environment is not
/// modelled), and so does any value outside the subset.
pub(crate) fn config_text_ok(text: &str) -> bool {
    let Some(doc) = parse_subset(text) else {
        return false;
    };
    doc.iter().all(|(key, node)| key_ok(key, node))
}

fn key_ok(key: &str, node: &Node) -> bool {
    match key {
        // `Array(x).map(&:to_s)`; paths are then `File.expand_path`'d.
        "signature_paths" | "paths" => array_strings(node).is_some(),
        // A bare `key:` is `nil` upstream, `Array(nil) == []`; the port reads
        // an empty list too.
        "exclude" | "disable" => *node == Node::Null || array_strings(node).is_some(),
        // `coerce_plugin_entry` accepts String or Hash entries (issue #157 —
        // the loader resolves them as GEM names; what a given name does is
        // `conformance_scan_active`'s plugin-resolution gate, which stands
        // down on any load-error row or unemulated activation). A scalar
        // `plugins: x` is `Array(x)` → the one-element list upstream.
        "plugins" => match node {
            Node::Null => true,
            // The subset parser reads a `plugins:` sequence's items as
            // scalars (a mapping entry fails the parse and stands the scan
            // down — conservative, still safe).
            Node::Seq(items) => items.iter().all(is_string),
            // A non-sequence scalar `Array()`s to itself — a String survives
            // the load check, anything else fails it identically on both
            // engines (the run never reaches the scan).
            Node::Scalar(s) => is_string(s),
            Node::Map(_) => true,
        },
        // `coerce_target_ruby`: `to_s` must match the version pattern; a
        // plain `3.3e0` is a String to Psych but a float to serde_yaml.
        "target_ruby" => match node {
            Node::Scalar(s) if s.quoted => true,
            Node::Scalar(s) => {
                matches!(s.text.as_str(), "3.3" | "3.4" | "4.0" | "latest")
                    || is_patch_version(&s.text)
            }
            _ => false,
        },
        // `coerce_severity_profile`: `to_sym` in the profile set.
        "severity_profile" => matches!(node, Node::Scalar(s)
            if is_string(s) && matches!(s.text.as_str(), "lenient" | "balanced" | "strict")),
        // `coerce_severity_overrides`: a Hash whose values are Strings in
        // the severity set (a bare `off` is `false` there and raises).
        "severity_overrides" => match node {
            Node::Map(entries) => entries.iter().all(|(k, v)| {
                is_string(k)
                    && is_string(v)
                    && matches!(v.text.as_str(), "error" | "warning" | "info" | "off")
            }),
            _ => false,
        },
        // `coerce_baseline_path`: nil / false, else `to_s`.
        "baseline" => match node {
            Node::Scalar(s) => is_string(s) || (!s.quoted && s.text == "false"),
            _ => false,
        },
        // `coerce_bleeding_edge`: `true` / `false` / a list of ids.
        "bleeding_edge" => match node {
            Node::Scalar(s) => !s.quoted && matches!(s.text.as_str(), "true" | "false"),
            n => strings(n).is_some(),
        },
        // The reserved namespace: never read by the reference.
        "rigor_rs" => match node {
            Node::Map(entries) => entries.iter().all(|(k, v)| is_string(k) && is_string(v)),
            _ => false,
        },
        k if REFERENCE_KNOWN_KEYS.contains(&k) => false,
        // An unknown key is inert there (recorded in `unknown_keys`, only
        // warned about), provided Psych can load its value at all.
        _ => inert_value_ok(node),
    }
}

fn is_patch_version(t: &str) -> bool {
    let parts: Vec<&str> = t.split('.').collect();
    parts.len() == 3 && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

/// A value `YAML.safe_load` accepts for sure: strings, booleans, plain
/// integers (no date, time, symbol or other disallowed class).
fn inert_value_ok(node: &Node) -> bool {
    let ok = |s: &Scalar| {
        is_string(s)
            || (!s.quoted
                && (matches!(s.text.to_ascii_lowercase().as_str(), "true" | "false" | "yes" | "no" | "on" | "off")
                    || (!s.text.is_empty() && s.text.bytes().all(|b| b.is_ascii_digit()))))
    };
    match node {
        Node::Null => true,
        Node::Scalar(s) => ok(s),
        Node::Seq(items) => items.iter().all(ok),
        Node::Map(entries) => entries.iter().all(|(k, v)| is_string(k) && ok(v)),
    }
}

// ---------------------------------------------------------------------------
// Paths
// ---------------------------------------------------------------------------

/// Ruby's `File.expand_path` for a path without `~`: absolute, with `.` and
/// `..` folded lexically.
pub(crate) fn expand_path(path: &Path) -> PathBuf {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut out = PathBuf::new();
    for c in abs.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// A glob metacharacter `Dir.glob` would interpret in a path it is handed.
fn has_glob_meta(s: &str) -> bool {
    s.contains(['*', '?', '[', ']', '{', '}', '\\'])
}

/// Whether the reference reads the same signature directory the port reads
/// for `entry` (as written in the config whose directory is `base`): no `~`
/// (`ConfigPath.absolute` substitutes `~/` only — the gate stays
/// conservative and declines both), and a `..` only where the lexical fold
/// the reference makes names the directory the OS reaches.
///
/// A glob metacharacter (`s[x]`, `s{a}`, a project at `proj[x]/`) and a
/// spelling in another case (`Sig` over `sig/`) no longer stand the scan
/// down (issue #159): the reference globs the root through `RootedGlob`,
/// which reads it literally, and the index keys every file by the spelling
/// Ruby's glob gives it (`rbs::ruby_glob_root`), blocking the scan itself
/// where it cannot.
pub(crate) fn signature_entry_ok(entry: &str, base: Option<&Path>) -> bool {
    if entry.starts_with('~') {
        return false;
    }
    let port_path = match base {
        Some(b) => b.join(entry),
        None => PathBuf::from(entry),
    };
    let lexical = expand_path(&port_path);
    if Path::new(entry).components().any(|c| c == Component::ParentDir) {
        return match (std::fs::canonicalize(&port_path), std::fs::canonicalize(&lexical)) {
            (Ok(a), Ok(b)) => a == b,
            (Err(_), Err(_)) => true,
            _ => false,
        };
    }
    true
}

/// Whether every component of the absolute path `path` that exists is
/// spelled with its on-disk case. On a case-insensitive volume a
/// differently-cased spelling reaches the same directory, but Ruby's
/// `Dir.glob` reports the ON-DISK case of each literal segment where the port
/// prints the spelled one (oracle: `signature_paths: [Sig]` over `sig/`, a
/// `--config <D>/CONF/.rigor.yml`, an absolute prefix in another case).
pub(crate) fn spelled_case_is_on_disk(path: &Path) -> bool {
    let mut cur = PathBuf::new();
    for c in path.components() {
        if let Component::Normal(name) = c {
            match cur.join(name).symlink_metadata() {
                Ok(_) => {}
                // The rest does not exist: nothing is read there.
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return true,
                Err(_) => return false,
            }
            let Ok(entries) = std::fs::read_dir(&cur) else {
                return false;
            };
            if !entries.flatten().any(|e| e.file_name() == name) {
                return false;
            }
        }
        cur.push(c.as_os_str());
    }
    true
}

/// Whether the `--config` path names, for the reference, the file the port
/// reads, in the directory the port resolves against. The reference reads
/// `File.absolute_path(path)`: a leading `~` stays literal (the gate
/// declines it anyway — conservative) and `..` folded LEXICALLY, where
/// the OS follows a symlink before `..` (oracle: `--config <D>/lnk/../x.yml`
/// read a different file there), and the case of each segment matters (see
/// [`spelled_case_is_on_disk`]).
pub(crate) fn config_path_ok(path: &str) -> bool {
    if path.starts_with('~') || path.starts_with('-') {
        return false;
    }
    let lexical = expand_path(Path::new(path));
    if !spelled_case_is_on_disk(&lexical) {
        return false;
    }
    if Path::new(path).components().any(|c| c == Component::ParentDir) {
        return matches!(
            (std::fs::canonicalize(path), std::fs::canonicalize(&lexical)),
            (Ok(a), Ok(b)) if a == b
        );
    }
    true
}

/// Whether every `check` argument that starts with `-` is one the port parses
/// EXACTLY as the reference's `OptionParser` does. Anything else — an
/// unknown flag (exit 64 there), an abbreviation (`--basel=…` is
/// `--baseline=` there), the `--opt=VALUE` spellings the port does not parse
/// (`--config=PATH`), `--`, a `-file.rb`, a reference-only flag
/// (`--verify-incremental`, `--workers`) or a port-only one (`--ruby`) — is a
/// run the port cannot prove it models. Verified against
/// `lib/rigor/cli/check_command.rb` + `options.rb` at the pin: `--format` and
/// `--config` take a REQUIRED argument (the separate-word form is accepted),
/// `--bleeding-edge=[LIST]` takes an OPTIONAL one only in the `=` form.
/// Whether the parsed `check` items prove the run the port models — the
/// OptionParser-classified argv (issue #155). Positionals are paths either
/// way; each `Opt` must be a flag whose semantics the port reproduces
/// exactly. `--fail-on`, `--baseline-strict`, `--workers`, the cache/stat/CI
/// toggles and the `--bleeding-edge` forms move the exit code or nothing at
/// all — never the diagnostic set — so they stay. Everything that changes
/// what is analyzed or which diagnostics print (`--explain`'s :info rows,
/// `--coverage`, editor mode, the incremental modes, `--no-tolerated-effects`,
/// an explicit `--baseline`, the rigor-rs-only `--ruby` axis) stands the
/// gate down.
pub(crate) fn check_args_ok(items: &[crate::optparse::Item]) -> bool {
    use crate::optparse::{Item, Value};
    for item in items {
        let Item::Opt { key, value, .. } = item else {
            continue;
        };
        match *key {
            "format" => {
                let ok = matches!(value, Some(Value::Str(s)) if matches!(
                    s.as_str(),
                    "text" | "json" | "github" | "sarif" | "gitlab" | "checkstyle" | "junit" | "teamcity"
                ));
                if !ok {
                    return false;
                }
            }
            "config" => {
                let ok = matches!(value, Some(Value::Str(s)) if config_path_ok(s));
                if !ok {
                    return false;
                }
            }
            "no-baseline" | "baseline-strict" | "bleeding-edge" | "no-bleeding-edge"
            | "no-cache" | "clear-cache" | "stats" | "no-ci-detect" | "fail-on"
            | "workers" => {}
            _ => return false,
        }
    }
    true
}

/// Whether a bundle-`sig/` discovery source the reference reads is present
/// (`BundleSigDiscovery.auto_detect`, read at the pin): the project's
/// `.bundle/config`, a `vendor/bundle/` directory, or the user-GLOBAL
/// `$HOME/.bundle/config` (its `BUNDLE_PATH` resolves against the project
/// root; oracle: a global `BUNDLE_PATH` loads that bundle's gem `sig/`).
/// Bundler's environment variables are not read there. `Dir.home` falls back
/// to the password database when `HOME` is unset: then the port cannot
/// check, and the source counts as present.
pub(crate) fn bundle_sources_present(root: &Path, home: Option<&std::ffi::OsStr>) -> bool {
    if root.join(".bundle").join("config").exists() || root.join("vendor").join("bundle").is_dir() {
        return true;
    }
    match home {
        Some(home) if !home.is_empty() => Path::new(home).join(".bundle").join("config").exists(),
        _ => true,
    }
}

/// Whether the process environment is one the reference runs in as the port
/// models (rv5, oracle-measured): `POSIXLY_CORRECT` present (even empty)
/// makes Ruby's `OptionParser` stop at the first non-option, so a later
/// `--config` becomes a path there; a `RIGOR_RACTOR_WORKERS` that is not a
/// plain decimal crashes the run (`Integer("abc")`, `"2x"`, `"1.5"`). The
/// accepted value is conservative: digits only.
pub(crate) fn process_env_ok(
    posixly_correct: Option<&std::ffi::OsStr>,
    ractor_workers: Option<&std::ffi::OsStr>,
) -> bool {
    if posixly_correct.is_some() {
        return false;
    }
    match ractor_workers {
        None => true,
        // Ruby `Integer()`'s full literal grammar (sign, `0x`/`0o`/`0b`/`0d`,
        // whitespace padding, `_` separators) — `crate::config::ruby_integer`.
        // `env_value && !env_value.empty?`: an EMPTY value is unset, so the
        // reference ignores it and the scan still runs.
        Some(v) => v.is_empty()
            || v.to_str()
                .is_some_and(|v| crate::config::ruby_integer(v).is_some()),
    }
}

/// Ruby's `File.fnmatch?(pattern, path)` with NO flags — the matcher the
/// reference's `PathExpansion.reject_excluded` applies to
/// `BUILTIN_EXCLUDES + exclude:` on every directory-expanded path. An exact
/// port of MRI `dir.c`'s `fnmatch_helper` + `bracket` at `flags = 0` —
/// every row below is oracle-measured:
///
/// - `*` and `?` span `/` (no `FNM_PATHNAME`) and consecutive `*`s collapse,
///   so `a/**/b` is `a/` + `*` + `/b` — it does NOT match `a/b` (the
///   `glob::Pattern` drift this replaces on the analyze path).
/// - The leading-period rule fires once, at entry: a `.` at path position 0
///   matches only a literal `.` (seen through ONE `\` unescape) — `*gen.rb`
///   and `[.]x` fail on `.`-led paths, `\\.x` and `.x` match, and
///   `lib/*.rb` still matches `lib/.x.rb` (no `FNM_PATHNAME`, so the rule
///   does not fire after a `/`).
/// - `\` escapes the next character to a literal; a trailing `\` matches
///   nothing itself (`"a\\"` matches `"a"` — `UNESCAPE` reads past it into
///   the pattern terminator).
/// - `[...]` is a character class: `!` or `^` right after `[` negates, the
///   FIRST `]` always closes (so `[]…]` is the empty class — it matches
///   nothing — while `[!]…]` matches every character), `\` escapes a
///   member, `a-z` is a range (`[a-]` keeps the `-` literal, `[a-` is
///   unterminated), and a reversed range still matches its two endpoints
///   (`[z-a]` = {z, a}: `bracket` `memcmp`s `t1`/`t2` before the codepoint
///   range test). An unterminated `[` fails the match wherever reached.
pub(crate) fn fnmatch(pattern: &str, path: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let s: Vec<char> = path.chars().collect();
    fnmatch_chars(&p, &s)
}

/// The `fnmatch` matcher body over pre-decoded `char` slices — the hot
/// callers (`expand_check_paths_excluding`, `root_has_ruby_file`, the LSP
/// buffer gate) convert each pattern once and each path once instead of per
/// (pattern, path) pair.
pub(crate) fn fnmatch_chars(p: &[char], s: &[char]) -> bool {
    // dir.c's entry guard: `period && *s == '.' && *UNESCAPE(p) != '.'` —
    // evaluated once, while `s` is still the string's head.
    if s.first() == Some(&'.') && unescaped(p, 0) != Some('.') {
        return false;
    }
    // `ptmp`/`stmp` are dir.c's single backtrack point — the position just
    // past the most recent `*` run and the string index it matched zero
    // characters against; `failed` retries with `*` consuming one more char.
    let mut ptmp: Option<usize> = None;
    let mut stmp = 0usize;
    let mut pi = 0usize;
    let mut si = 0usize;
    loop {
        let mut failed = false;
        match p.get(pi) {
            Some('*') => {
                while p.get(pi) == Some(&'*') {
                    pi += 1;
                }
                // `ISEND(UNESCAPE(p))` — a `*` run at pattern end (incl. `*\`)
                // matches the rest of the string.
                if unescaped(p, pi).is_none() {
                    return true;
                }
                // `ISEND(s)` — `*` cannot keep a non-empty rest over "".
                if si == s.len() {
                    return false;
                }
                ptmp = Some(pi);
                stmp = si;
            }
            Some('?') => {
                if si == s.len() {
                    return false; // dir.c RETURNs here — no backtrack
                }
                pi += 1;
                si += 1;
            }
            Some('[') => {
                if si == s.len() {
                    return false;
                }
                match bracket(p, pi + 1, s[si]) {
                    Some(next) => {
                        pi = next;
                        si += 1;
                    }
                    None => failed = true,
                }
            }
            _ => {
                // The ordinary arm: `p = UNESCAPE(p)` skips ONE `\`, so `\x`
                // compares `x` literally and a trailing `\` folds into the
                // pattern-end check below.
                let lit = if p.get(pi) == Some(&'\\') { pi + 1 } else { pi };
                let lit_end = p.get(lit).is_none_or(|c| *c == '\0'); // ISEND(p)
                if si == s.len() {
                    // `ISEND(s)` → match iff the (unescaped) pattern is spent.
                    return lit_end;
                }
                if lit_end {
                    failed = true; // `ISEND(p)` → failed
                } else if s[si] == p[lit] {
                    pi = lit + 1;
                    si += 1;
                } else {
                    failed = true;
                }
            }
        }
        if !failed {
            continue;
        }
        // failed: retry with the last `*` consuming one more character.
        match ptmp {
            Some(t) => {
                pi = t;
                stmp += 1;
                if stmp > s.len() {
                    return false;
                }
                si = stmp;
            }
            None => return false,
        }
    }
}

/// `UNESCAPE(p)` at index `i`: the character after ONE skipped `\`, or the
/// pattern character itself — `None` at pattern end, where dir.c reads the
/// NUL terminator (so a literal `'\0'` in the pattern ends it here too).
fn unescaped(p: &[char], i: usize) -> Option<char> {
    match p.get(i) {
        Some('\\') => p.get(i + 1).copied().filter(|c| *c != '\0'),
        other => other.copied().filter(|c| *c != '\0'),
    }
}

/// `dir.c bracket()`: evaluate the `[` class whose members start at `p[from]`
/// against `c`. Returns the index just past the closing `]` on a (negated)
/// match, `None` when the class is unterminated or the character fails —
/// dir.c's NULL, which the `[` arm turns into `failed`.
fn bracket(p: &[char], mut i: usize, c: char) -> Option<usize> {
    let negated = matches!(p.get(i), Some('!') | Some('^'));
    if negated {
        i += 1;
    }
    let mut ok = false;
    loop {
        match p.get(i) {
            Some(']') => {
                i += 1;
                break;
            }
            None => return None, // `*p` ran out before `]` → NULL
            _ => {}
        }
        // One member, `\`-escaped if written so — `!*t1` makes a NUL member
        // unterminated, and a member at pattern end is unterminated too
        // (`p >= pend` after the member is consumed).
        let mut j = i;
        if p.get(j) == Some(&'\\') {
            j += 1;
        }
        let &lo = p.get(j).filter(|c| **c != '\0')?;
        j += 1;
        if j >= p.len() {
            return None;
        }
        // `c1-c2` is a range only when `-` is followed by a member — `p[0] ==
        // '-' && p[1] != ']'`, where pattern end reads as NUL (≠ `]`).
        if p.get(j) == Some(&'-') && p.get(j + 1) != Some(&']') {
            let mut k = j + 1;
            if p.get(k) == Some(&'\\') {
                k += 1;
            }
            let &hi = p.get(k).filter(|c| **c != '\0')?;
            j = k + 1;
            // Endpoints first (`memcmp` on `t1`/`t2`), then `c1 <= c <= c2`
            // — a reversed range (z-a) therefore still matches its two ends.
            if !ok && (c == lo || c == hi || (lo <= c && c <= hi)) {
                ok = true;
            }
        } else if !ok && c == lo {
            ok = true;
        }
        i = j;
    }
    // `ok == negated → NULL`: the empty non-negated class fails the match
    // outright; a negated class with no member hit matches (any char).
    (ok != negated).then_some(i)
}

/// `Configuration::BUILTIN_EXCLUDES`, always appended upstream.
pub(crate) const BUILTIN_EXCLUDES: &[&str] =
    &["**/vendor/bundle/**", "**/.bundle/**", "**/node_modules/**"];

/// Whether the reference's run has at least one Ruby file (`expand_paths`
/// of its roots is non-empty). Without one it builds no environment and
/// scans nothing (oracle: an empty `lib/`, a missing or `.rbs` argument, an
/// empty `paths:` — no rows). `cli_roots` are the positional arguments
/// (used as given upstream); with none, the roots are the config's `paths:`
/// (`File.expand_path`'d against the config's directory upstream) or the
/// default `lib` (not expanded). Answered as an UNDER-approximation: a root
/// the port cannot place exactly counts as empty.
pub(crate) fn reference_has_ruby_files(
    cli_roots: &[&str],
    config_paths: Option<&[String]>,
    base: Option<&Path>,
    excludes: &[String],
) -> bool {
    let roots: Vec<String> = if !cli_roots.is_empty() {
        cli_roots.iter().map(|s| (*s).to_string()).collect()
    } else if let Some(paths) = config_paths {
        let mut out = Vec::new();
        for p in paths {
            if p.starts_with('~') {
                continue;
            }
            let joined = match base {
                Some(b) => b.join(p),
                None => PathBuf::from(p),
            };
            out.push(expand_path(&joined).to_string_lossy().into_owned());
        }
        out
    } else {
        vec!["lib".to_string()]
    };
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let patterns: Vec<String> = BUILTIN_EXCLUDES
        .iter()
        .map(|p| (*p).to_string())
        .chain(excludes.iter().cloned())
        .collect();
    let excludes = crate::config::ExcludeSet::new(&patterns, base.unwrap_or(&cwd), &cwd);
    roots.iter().any(|r| root_has_ruby_file(r, &excludes))
}

fn root_has_ruby_file(root: &str, excludes: &crate::config::ExcludeSet) -> bool {
    let path = Path::new(root);
    if path.is_dir() {
        // `Dir.glob(File.join(root, "**/*.rb"))`, then `reject_excluded`.
        if has_glob_meta(root) {
            return false;
        }
        let mut files: Vec<String> = Vec::new();
        crate::collect_rb_files(path, &mut files);
        // `reject_excluded` against the exclude base (v0.4.3, #1576).
        files.iter().any(|f| !excludes.excludes(f))
    } else {
        // An explicit file: `File.file?(path) && path.end_with?(".rb")`,
        // never filtered by `exclude:`.
        path.is_file() && root.ends_with(".rb")
    }
}

// ---------------------------------------------------------------------------
// Project inputs the reference reads and the port does not
// ---------------------------------------------------------------------------

/// Whether a `Gemfile.lock` at the root holds only the sections the port's
/// lockfile reader understands. The reference parses it with Bundler's
/// `LockfileParser`, so a gem locked from a `GIT` or `PATH` source still
/// selects its bundled overlay there (oracle: `activesupport` from GIT loads
/// the overlay upstream) while the port reads only `GEM`.
pub(crate) fn lockfile_ok(root: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(root.join("Gemfile.lock")) else {
        return !root.join("Gemfile.lock").exists();
    };
    text.lines().all(|l| {
        let l = l.trim_end_matches('\r');
        l.is_empty()
            || l.starts_with(' ')
            || matches!(l, "GEM" | "PLATFORMS" | "DEPENDENCIES" | "RUBY VERSION" | "BUNDLED WITH" | "CHECKSUMS")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subset_accepts_ordinary_configs() {
        for ok in [
            "signature_paths:\n  - sig\n",
            "---\n# c\nsignature_paths:\n- sig\n- vendor/rbs # x\nplugins: []\n",
            "signature_paths:\n  - sig\nseverity_profile: strict\nseverity_overrides:\n  rbs_extended: error\n  dynamic.rbs-extended.unresolved: \"off\"\n",
            "signature_paths:\n  - sig\ntarget_ruby: \"3.4\"\nbaseline: .rigor-baseline.yml\nbleeding_edge: true\nfail_on: warning\n",
            "signature_paths:\r\n  - sig\r\npaths:\r\n  - lib\r\n",
            "signature_paths:\n  - sig\nplugins:\n  - rigor-activesupport-core-ext\ntarget_ruby: 4.0\n",
            // Issue #199: a scalar is `Array()`-wrapped on both engines.
            "signature_paths: sig\n",
            "signature_paths: sig\npaths: lib\nexclude: vendor/x.rb\ndisable: call\nplugins: rigor-activesupport-core-ext\n",
        ] {
            assert!(config_text_ok(ok), "{ok:?}");
        }
    }

    /// PR #150 round 3, family 13: configs the reference rejects or reads
    /// differently (every one oracle-measured) are refused.
    #[test]
    fn subset_refuses_what_the_reference_rejects_or_reads_otherwise() {
        for bad in [
            "signature_paths:\n  - sig\nseverity_overrides:\n  call.undefined-method: off\n",
            "signature_paths:\n  - sig\nseverity_overrides:\n  x: ERROR\n",
            "signature_paths:\n  - sig\nseverity_overrides:\n  x: :error\n",
            "signature_paths:\n  - sig\nseverity_overrides:\n",
            "signature_paths:\n  - sig\nseverity_overrides:\n  - a\n",
            "signature_paths:\n  - sig\nseverity_profile: bogus\n",
            "signature_paths:\n  - sig\nseverity_profile: :strict\n",
            "signature_paths:\n  - sig\nparallel:\n  workers: -3\n",
            "signature_paths:\n  - sig\nplugins_isolation: bogus\n",
            "signature_paths:\n  - sig\ncache: 5\n",
            "signature_paths:\n  - sig\ndependencies: 5\n",
            "x: &a sig\nsignature_paths:\n  - *a\n",
            "signature_paths:\n  - sig\nnote: 2024-01-01\n",
            "signature_paths:\n  - sig\ntarget_ruby: 3.3e0\n",
            "signature_paths:\n  - off\n",
            "signature_paths:\n  - yes\n",
            "signature_paths:\n  - 1_0\n",
            "signature_paths:\n  - nope\nsignature_paths:\n  - sig\n",
            // Issue #157: entries are loader-facing GEM names — a bare
            // manifest id is a well-formed entry (loads, then a
            // `plugin_loader.load-error` row the port reproduces); whether
            // the resolved PLUGIN is port-modelled is
            // `conformance_scan_active`'s job, not this shape check's.
            // (A structured `{gem: ...}` entry parses out of the subset and
            // stands the scan down there.)
            "signature_paths: off\n",
            "signature_paths: sig\nplugins: {gem: activesupport-core-ext}\n",
            "signature_paths:\n  - sig\nlibraries:\n  - json\n",
            "signature_paths:\n  - sig\nincludes:\n  - other.yml\n",
            "signature_paths:\n  - sig\nrbs_collection:\n  auto_detect: false\n",
            "signature_paths: [sig]\n",
            "signature_paths:\n  - !!str sig\n",
            "signature_paths:\n\t- sig\n",
        ] {
            assert!(!config_text_ok(bad), "{bad:?}");
        }
    }

    /// `fnmatch` is an EXACT `File.fnmatch?`-no-flags port — every row below
    /// was measured against the reference Ruby's matcher (2026-07).
    #[test]
    fn fnmatch_matches_ruby_no_flags() {
        assert!(fnmatch("**/vendor/bundle/**", "x/vendor/bundle/a.rb"));
        assert!(!fnmatch("**/vendor/bundle/**", "vendor/bundle/a.rb"));
        assert!(fnmatch("app.rb", "app.rb"));
        assert!(fnmatch("lib/*", "lib/a/b.rb"));
        assert!(!fnmatch("lib/*.rb", "app/a.rb"));
        // Consecutive `*`s collapse — `a/**/b` needs a real `/` between.
        assert!(!fnmatch("a/**/b", "a/b"));
        assert!(fnmatch("a/**/b", "a/x/b"));
        assert!(fnmatch("a/**/b", "a/x/y/b"));
        assert!(!fnmatch("**/x", "x"));
        assert!(fnmatch("**/x", "a/x"));
        assert!(!fnmatch("a/**/", "a/"));
        // Character classes: `!`/`^` negate, first `]` closes, `\` escapes,
        // ranges take endpoint equality before the `c1 <= c <= c2` test (so
        // `[z-a]` still matches z and a), an unterminated class fails.
        assert!(fnmatch("[a]pp.rb", "app.rb"));
        assert!(!fnmatch("[a]pp.rb", "zzz"));
        assert!(fnmatch("[a-c]", "b"));
        assert!(!fnmatch("[a-c]", "d"));
        assert!(fnmatch("[z-a]", "z"));
        assert!(fnmatch("[z-a]", "a"));
        assert!(!fnmatch("[z-a]", "m"));
        assert!(fnmatch("[a-]", "-"));
        assert!(!fnmatch("[a-", "a"));
        assert!(!fnmatch("[]x]", "a"));
        assert!(!fnmatch("[]x]", "x"));
        assert!(fnmatch("[!]", "a"));
        assert!(fnmatch("[!]x]", "ax]"));
        assert!(fnmatch("[!a]", "b"));
        assert!(!fnmatch("[!a]", "a"));
        assert!(fnmatch("[^a]", "b"));
        assert!(fnmatch("[\\]]", "]"));
        assert!(!fnmatch("[\\]]", "x"));
        assert!(fnmatch("[[]", "["));
        assert!(!fnmatch("x*[", "xyz"));
        // `\` escapes to a literal; a trailing `\` folds into pattern end.
        assert!(fnmatch("a\\", "a"));
        assert!(!fnmatch("a\\", "a\\"));
        assert!(fnmatch("\\*", "*"));
        assert!(!fnmatch("\\*", "x"));
        assert!(fnmatch("*\\", "xa"));
        assert!(!fnmatch("\\", "x"));
        // Leading-period rule, position-0 only: a `.` at the path head needs
        // a literal `.` at the pattern head (seen through ONE `\`) — `*`/`?`
        // and even the `[.]` class all fail there.
        assert!(!fnmatch("*gen.rb", "./app/gen.rb"));
        assert!(!fnmatch("*gen.rb", ".gen.rb"));
        assert!(!fnmatch("?gen.rb", ".gen.rb"));
        assert!(!fnmatch("[g]en.rb", ".gen.rb"));
        assert!(!fnmatch("[.]", "."));
        assert!(fnmatch("\\.gen.rb", ".gen.rb"));
        assert!(fnmatch("*gen.rb", "lib/.gen.rb"));
        assert!(fnmatch("lib/*.rb", "lib/.x.rb"));
        assert!(fnmatch(".*gen.rb", "./app/gen.rb"));
        assert!(fnmatch("./app/*.rb", "./app/gen.rb"));
    }

    /// Family 9: no Ruby file ⇒ the reference builds no environment and
    /// reports nothing (oracle: empty `lib/`, a missing or `.rbs` argument).
    #[test]
    fn ruby_file_presence_matches_expand_paths() {
        let dir = std::env::temp_dir().join(format!("rigor_gate_files_{}", std::process::id()));
        std::fs::create_dir_all(dir.join("empty")).unwrap();
        std::fs::create_dir_all(dir.join("lib/sub")).unwrap();
        std::fs::write(dir.join("lib/sub/a.rb"), "x = 1\n").unwrap();
        std::fs::write(dir.join("a.rbs"), "").unwrap();
        let s = |p: &str| dir.join(p).to_string_lossy().into_owned();
        let has = |roots: &[&str], ex: &[&str]| {
            let ex: Vec<String> = ex.iter().map(|e| (*e).to_string()).collect();
            reference_has_ruby_files(roots, None, None, &ex)
        };
        assert!(has(&[&s("lib")], &[]));
        assert!(has(&[&s("lib/sub/a.rb")], &["*"])); // explicit files are never excluded
        assert!(!has(&[&s("lib")], &["*/sub/*"]));
        assert!(!has(&[&s("empty")], &[]));
        assert!(!has(&[&s("a.rbs")], &[]));
        assert!(!has(&[&s("nope.rb")], &[]));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Family 8: a lockfile section the port does not parse (Bundler reads
    /// a `GIT` / `PATH` gem as locked; the port reads `GEM` only).
    #[test]
    fn lockfile_sections() {
        let dir = std::env::temp_dir().join(format!("rigor_gate_lock_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(lockfile_ok(&dir));
        std::fs::write(dir.join("Gemfile.lock"), "GEM\n  remote: x\n  specs:\n    a (1)\n\nPLATFORMS\n  ruby\n\nDEPENDENCIES\n  a\n").unwrap();
        assert!(lockfile_ok(&dir));
        std::fs::write(dir.join("Gemfile.lock"), "GIT\n  remote: x\n  specs:\n    activesupport (8)\n\nGEM\n  specs:\n").unwrap();
        assert!(!lockfile_ok(&dir));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Round 4, family A: a Unicode line break hides a key from a
    /// `\n`-only reader; the subset refuses those characters.
    #[test]
    fn subset_refuses_unicode_breaks_and_non_printables() {
        for br in ['\u{85}', '\u{2028}', '\u{2029}', '\u{feff}', '\u{7}'] {
            let text = format!("signature_paths:\n  - sig\n# note{br}cache: 5\n");
            assert!(!config_text_ok(&text), "{br:?}");
        }
        assert!(config_text_ok("signature_paths:\n  - sig # 日本語のコメント\n"));
        assert!(!config_text_ok("signature_paths:\r  - sig\n"));
    }

    /// Round 4, family E / issue #155: the gate reads the OptionParser-
    /// classified items — spellings the parser already rejected (unknown
    /// flags, `-file.rb`, `--`) never reach it.
    #[test]
    fn check_args_allow_list() {
        use crate::optparse::{Item, Value};
        let opt = |key: &'static str, v: Option<Value>| Item::Opt {
            key,
            negated: false,
            value: v,
        };
        let s = |v: &str| Some(Value::Str(crate::cli_text::CliText::from_str(v)));
        let pos = |v: &str| Item::Positional(crate::cli_text::CliText::from_str(v));
        assert!(check_args_ok(&[pos("app.rb"), opt("format", s("json"))]));
        // Output/exit-code-only and provably-identical flags keep the gate up.
        assert!(check_args_ok(&[
            opt("bleeding-edge", None),
            pos("app.rb"),
            opt("no-baseline", None),
            opt("bleeding-edge", s("a,b")),
            opt("bleeding-edge", s("")),
            opt("workers", Some(Value::Int(2))),
            opt("stats", None),
            opt("no-ci-detect", None),
            opt("fail-on", s("warning")),
            opt("no-cache", None),
            opt("clear-cache", None),
            opt("baseline-strict", None),
            opt("config", s("x.yml")),
        ]));
        for bad in [
            vec![opt("baseline", s("bl.yml")), pos("app.rb")],
            vec![opt("bogus", None), pos("app.rb")],
            vec![opt("verify-incremental", None), pos("app.rb")],
            vec![opt("incremental", None), pos("app.rb")],
            vec![opt("ruby", s("off")), pos("app.rb")],
            vec![opt("no-ruby", None), pos("app.rb")],
            vec![opt("format", s("yaml"))],
            vec![opt("config", s("~/x.yml"))],
            vec![opt("explain", None), pos("app.rb")],
            vec![opt("coverage", None)],
            vec![opt("cache-stats", None)],
            vec![opt("tmp-file", s("t.rb")), opt("instead-of", s("a.rb"))],
            vec![opt("no-tolerated-effects", None)],
            vec![opt("treat-all-as-inline-rbs", None)],
        ] {
            assert!(!check_args_ok(&bad), "{bad:?}");
        }
    }

    /// Round 4, family B: the user-global `$HOME/.bundle/config` is a
    /// bundle-`sig/` source upstream.
    #[test]
    fn global_bundle_config_counts() {
        let dir = std::env::temp_dir().join(format!("rigor_gate_bundle_{}", std::process::id()));
        let home = dir.join("home");
        std::fs::create_dir_all(home.join(".bundle")).unwrap();
        let h = Some(home.as_os_str());
        assert!(!bundle_sources_present(&dir, h));
        std::fs::write(home.join(".bundle/config"), "---\nBUNDLE_PATH: \"vendor/gems\"\n").unwrap();
        assert!(bundle_sources_present(&dir, h));
        assert!(bundle_sources_present(&dir.join("x"), None));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Round 4, family G: a spelling whose case differs from the on-disk
    /// name (only observable on a case-insensitive volume).
    #[test]
    fn case_mismatch_is_detected_where_the_volume_folds_case() {
        let dir = std::env::temp_dir().join(format!("rigor_gate_case_{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sig")).unwrap();
        let dir = std::fs::canonicalize(&dir).unwrap();
        assert!(spelled_case_is_on_disk(&dir.join("sig")));
        assert!(spelled_case_is_on_disk(&dir.join("nope/deeper")));
        if dir.join("SIG").exists() {
            assert!(!spelled_case_is_on_disk(&dir.join("SIG")));
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Round 5: `POSIXLY_CORRECT` (any value) and a `RIGOR_RACTOR_WORKERS`
    /// that is not an `Integer()` literal stand the scan down. The grammar is
    /// Ruby's — sign, whitespace padding, radix prefixes and `_` separators
    /// all parse (issue #157 — `crate::config::ruby_integer`).
    #[test]
    fn process_environment() {
        use std::ffi::OsStr;
        assert!(process_env_ok(None, None));
        for good in ["4", "0", "", " 2", "0x2", "-1", "+3", "0b10", "07", "1_0", " 42 \n"] {
            assert!(process_env_ok(None, Some(OsStr::new(good))), "{good:?}");
        }
        assert!(!process_env_ok(Some(OsStr::new("")), None));
        // `""` is `env_value && !env_value.empty?` → unset; the bare radix
        // prefixes are `Integer()` raises.
        for bad in ["abc", "2x", "1.5", "-", "1__0", "_1", "1_", "0x", "0b", "0o", "0d", "-0x"] {
            assert!(!process_env_ok(None, Some(OsStr::new(bad))), "{bad:?}");
        }
    }

    /// Round 5: indentation and trailing space are ASCII space only (a
    /// U+00A0 stays part of a plain scalar in libyaml).
    #[test]
    fn subset_trims_ascii_space_only() {
        assert!(!config_text_ok("signature_paths:\n\u{3000}- sig\n"));
        assert!(!config_text_ok("signature_paths:\n  - sig\u{a0}\n"));
    }

    #[test]
    fn signature_entries_need_parity() {
        assert!(!signature_entry_ok("~/sig", None));
        // Issue #159: `RootedGlob` reads the root literally upstream.
        assert!(signature_entry_ok("sig[1]", None));
        assert!(signature_entry_ok("s{x}", None));
        assert!(signature_entry_ok("sig", None));
    }
}
