//! The port's source ratchet for selector lists outside the object-effects
//! tables (ADR-135 I3, upstream `object_effects_ratchet_spec.rb`).
//!
//! A selector list is a Rust array literal or `|` or-pattern run whose direct
//! elements include two or more string/byte-string literals naming selectors
//! the vendored `object_effects.yml` rows. It counts once at the outermost such
//! collection, skips `#[cfg(test)]` items and the generated table module, and
//! pins an exact per-file count map in both directions. A list that becomes a
//! generated-table lookup lowers its row here; a new list of selectors belongs
//! in `object_effects.yml` instead.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use rigor_effects::OBJECT_EFFECTS_YML;
use serde_yaml::Value;

const GENERATED_TABLE: &str = "crates/rigor-parse/src/object_effects_tables.rs";
const GENERATED_RS: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../rigor-parse/src/object_effects_tables.rs"
));

/// The pinned map: every production `crates/*/src/**/*.rs` file with a
/// selector list, and how many it has. Only a lowering slice changes it.
const PINNED: &[(&str, usize)] = &[
    ("crates/rigor-cli/src/effects/collect.rs", 2),
    ("crates/rigor-cli/src/sig_gen.rs", 1),
    ("crates/rigor-cli/src/sig_gen/meta_class.rs", 1),
    ("crates/rigor-cli/src/sig_gen/module_function.rs", 1),
    ("crates/rigor-infer/src/block_call.rs", 7),
    ("crates/rigor-infer/src/call_dispatch.rs", 11),
    // `StatementEvaluator#container_or_write_node?` spellings (#1521); not an
    // object-effects projection, pinned as a reason row.
    ("crates/rigor-infer/src/certainty_gate.rs", 1),
    ("crates/rigor-infer/src/const_resolver/nesting.rs", 1),
    ("crates/rigor-infer/src/dead.rs", 2),
    ("crates/rigor-infer/src/def_local_marks.rs", 2),
    ("crates/rigor-infer/src/evaluator.rs", 8),
    ("crates/rigor-infer/src/expr_type.rs", 15),
    ("crates/rigor-infer/src/flow_eval.rs", 6),
    // RemoverHolderScan REFLECTIVE_CALLS and the then/yield_self
    // receiver-result arm (#3838/#3848 alias floor): the reference spells
    // these in RemoverHolderScan, not as an object-effects projection.
    ("crates/rigor-infer/src/flow_writes.rs", 9),
    // Constant<Regexp> reader names (#1400); not an object-effects projection.
    ("crates/rigor-infer/src/folding.rs", 27),
    ("crates/rigor-infer/src/loop_edges.rs", 4),
    // LoopStoreSites rewriter names (#1457); not an object-effects projection.
    ("crates/rigor-infer/src/loop_store_sites.rs", 1),
    ("crates/rigor-infer/src/match_globals.rs", 2),
    ("crates/rigor-infer/src/match_rebinding.rs", 9),
    // Mutation-content method names (#1457); not an object-effects projection.
    ("crates/rigor-infer/src/mutation_content.rs", 5),
    ("crates/rigor-infer/src/narrowing.rs", 4),
    ("crates/rigor-infer/src/nilable.rs", 1),
    // Equality operators for `nil_question_operand` (#1473): a narrowing rule,
    // not an object-effects projection, pinned as a reason row.
    ("crates/rigor-infer/src/optimistic_origin.rs", 1),
    ("crates/rigor-infer/src/reach.rs", 1),
    ("crates/rigor-infer/src/reach_index.rs", 4),
    ("crates/rigor-infer/src/reach_index/block_fold.rs", 1),
    ("crates/rigor-infer/src/record_guards.rs", 1),
    ("crates/rigor-infer/src/source_index/cruby_definers.rs", 27),
    ("crates/rigor-infer/src/source_index/def_attribution.rs", 1),
    ("crates/rigor-infer/src/source_index/literal_fold.rs", 2),
    ("crates/rigor-infer/src/source_index/method_returns.rs", 1),
    ("crates/rigor-infer/src/source_index/refine_walk.rs", 5),
    // Per-object definers (#1475) and opaque sinks (#1482) for UnmodelledUse;
    // not object-effects projections, pinned as reason rows.
    ("crates/rigor-infer/src/unmodelled_use.rs", 2),
    ("crates/rigor-infer/src/version_guard.rs", 2),
    ("crates/rigor-parse/src/ast/ancestry_facts.rs", 8),
    // rebound-block-self eval names (#3698); not an object-effects
    // projection, pinned as a reason row.
    ("crates/rigor-parse/src/ast/constants.rs", 1),
    ("crates/rigor-parse/src/ast/element_mutation.rs", 1),
    // Mixin include/extend/prepend / reflective names (#1478); not an
    // object-effects projection, pinned as a reason row.
    ("crates/rigor-parse/src/ast/mixin_marks.rs", 8),
    ("crates/rigor-parse/src/ast/operand_effects.rs", 1),
    ("crates/rigor-parse/src/ast/rebind_sites.rs", 4),
    ("crates/rigor-rules/src/call_arguments.rs", 2),
    ("crates/rigor-rules/src/call_toplevel.rs", 2),
    ("crates/rigor-rules/src/driver.rs", 1),
    ("crates/rigor-rules/src/flow.rs", 2),
    ("crates/rigor-types/src/display.rs", 1),
];

#[derive(Clone, Debug, PartialEq)]
enum Kind {
    Ident(String),
    Str(String),
    Punct(char),
}

#[derive(Clone, Debug)]
struct Tok {
    kind: Kind,
    line: usize,
}

impl Tok {
    fn punct(&self, c: char) -> bool {
        matches!(self.kind, Kind::Punct(ch) if ch == c)
    }

    fn ident(&self, expected: &str) -> bool {
        matches!(&self.kind, Kind::Ident(name) if name == expected)
    }
}

fn lex(source: &str) -> Vec<Tok> {
    let chars: Vec<char> = source.chars().collect();
    let len = chars.len();
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut line = 1usize;
    while i < len {
        let c = chars[i];
        if c == '\n' {
            line += 1;
            i += 1;
            continue;
        }
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c == '/' && chars.get(i + 1) == Some(&'/') {
            i += 2;
            while i < len && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '/' && chars.get(i + 1) == Some(&'*') {
            i += 2;
            let mut depth = 1usize;
            while i < len && depth > 0 {
                if chars[i] == '\n' {
                    line += 1;
                    i += 1;
                } else if chars[i] == '/' && chars.get(i + 1) == Some(&'*') {
                    depth += 1;
                    i += 2;
                } else if chars[i] == '*' && chars.get(i + 1) == Some(&'/') {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        // Raw strings (`r"..."`, `r#"..."#`, `br#"..."#`), raw identifiers
        // (`r#ident`), and byte strings (`b"..."`).
        let raw_start = if c == 'r' {
            Some(i)
        } else if c == 'b' && chars.get(i + 1) == Some(&'r') {
            Some(i + 1)
        } else {
            None
        };
        if let Some(r) = raw_start {
            let mut j = r + 1;
            let mut hashes = 0usize;
            while chars.get(j) == Some(&'#') {
                hashes += 1;
                j += 1;
            }
            if chars.get(j) == Some(&'"') {
                let token_line = line;
                j += 1;
                let mut content = String::new();
                while j < len {
                    if chars[j] == '"' {
                        let mut k = j + 1;
                        let mut seen = 0usize;
                        while seen < hashes && chars.get(k) == Some(&'#') {
                            seen += 1;
                            k += 1;
                        }
                        if seen == hashes {
                            j = k;
                            break;
                        }
                    }
                    if chars[j] == '\n' {
                        line += 1;
                    }
                    content.push(chars[j]);
                    j += 1;
                }
                out.push(Tok { kind: Kind::Str(content), line: token_line });
                i = j;
                continue;
            }
            if c == 'r' && hashes == 1 && chars.get(j).is_some_and(|ch| ch.is_alphabetic() || *ch == '_') {
                // Raw identifier: skip the `r#`, read the identifier.
                let mut name = String::new();
                while j < len && (chars[j].is_alphanumeric() || chars[j] == '_') {
                    name.push(chars[j]);
                    j += 1;
                }
                out.push(Tok { kind: Kind::Ident(name), line });
                i = j;
                continue;
            }
        }
        if c == '"' || (c == 'b' && chars.get(i + 1) == Some(&'"')) {
            let token_line = line;
            let mut j = if c == 'b' { i + 2 } else { i + 1 };
            let mut content = String::new();
            while j < len {
                let ch = chars[j];
                if ch == '"' {
                    j += 1;
                    break;
                }
                if ch == '\\' {
                    j += 1;
                    if j >= len {
                        break;
                    }
                    let esc = chars[j];
                    match esc {
                        'n' => {
                            content.push('\n');
                            j += 1;
                        }
                        'r' => {
                            content.push('\r');
                            j += 1;
                        }
                        't' => {
                            content.push('\t');
                            j += 1;
                        }
                        '\\' => {
                            content.push('\\');
                            j += 1;
                        }
                        '"' => {
                            content.push('"');
                            j += 1;
                        }
                        '\'' => {
                            content.push('\'');
                            j += 1;
                        }
                        '0' => {
                            content.push('\0');
                            j += 1;
                        }
                        '\n' => {
                            line += 1;
                            j += 1;
                            while j < len && chars[j].is_whitespace() {
                                if chars[j] == '\n' {
                                    line += 1;
                                }
                                j += 1;
                            }
                        }
                        'x' => {
                            if j + 2 < len {
                                let hex: String = chars[j + 1..j + 3].iter().collect();
                                if let Ok(value) = u8::from_str_radix(&hex, 16) {
                                    content.push(value as char);
                                }
                                j += 3;
                            } else {
                                j += 1;
                            }
                        }
                        'u' => {
                            j += 1;
                            if chars.get(j) == Some(&'{') {
                                j += 1;
                                let mut hex = String::new();
                                while j < len && chars[j] != '}' {
                                    hex.push(chars[j]);
                                    j += 1;
                                }
                                j += 1;
                                if let Ok(value) = u32::from_str_radix(&hex, 16) {
                                    if let Some(ch) = char::from_u32(value) {
                                        content.push(ch);
                                    }
                                }
                            }
                        }
                        other => {
                            content.push(other);
                            j += 1;
                        }
                    }
                } else {
                    if ch == '\n' {
                        line += 1;
                    }
                    content.push(ch);
                    j += 1;
                }
            }
            out.push(Tok { kind: Kind::Str(content), line: token_line });
            i = j;
            continue;
        }
        if c == '\'' || (c == 'b' && chars.get(i + 1) == Some(&'\'')) {
            let mut j = if c == 'b' { i + 2 } else { i + 1 };
            // A lifetime (`'static`, `'_`) has no closing quote right after
            // the identifier; a char literal (`'a'`, `'\n'`) does.
            if chars.get(j) == Some(&'\\') {
                j += 1;
                while j < len && chars[j] != '\'' {
                    if chars[j] == '\\' {
                        j += 1;
                    }
                    if j < len && chars[j] == '\n' {
                        line += 1;
                    }
                    j += 1;
                }
                if j < len {
                    j += 1;
                }
            } else if chars.get(j + 1) == Some(&'\'') {
                j += 2;
            } else {
                while j < len && (chars[j].is_alphanumeric() || chars[j] == '_') {
                    j += 1;
                }
            }
            i = j;
            continue;
        }
        if c.is_alphabetic() || c == '_' {
            let mut name = String::new();
            while i < len && (chars[i].is_alphanumeric() || chars[i] == '_') {
                name.push(chars[i]);
                i += 1;
            }
            out.push(Tok { kind: Kind::Ident(name), line });
            continue;
        }
        out.push(Tok { kind: Kind::Punct(c), line });
        i += 1;
    }
    out
}

fn is_cfg_test(tokens: &[Tok], i: usize) -> Option<usize> {
    let expect = |offset: usize, check: &dyn Fn(&Tok) -> bool| {
        tokens.get(i + offset).is_some_and(check)
    };
    if expect(0, &|t| t.punct('#'))
        && expect(1, &|t| t.punct('['))
        && expect(2, &|t| t.ident("cfg"))
        && expect(3, &|t| t.punct('('))
        && expect(4, &|t| t.ident("test"))
        && expect(5, &|t| t.punct(')'))
        && expect(6, &|t| t.punct(']'))
    {
        Some(i + 7)
    } else {
        None
    }
}

fn skip_item(tokens: &[Tok], mut i: usize) -> usize {
    let n = tokens.len();
    // Skip any further outer attributes.
    loop {
        if i + 1 < n && tokens[i].punct('#') && tokens[i + 1].punct('[') {
            let mut depth = 0usize;
            let mut j = i + 1;
            while j < n {
                if tokens[j].punct('[') {
                    depth += 1;
                } else if tokens[j].punct(']') {
                    depth -= 1;
                    if depth == 0 {
                        j += 1;
                        break;
                    }
                }
                j += 1;
            }
            i = j;
        } else {
            break;
        }
    }
    // Skip visibility (`pub`, `pub(crate)`, …) and item modifiers.
    loop {
        if i >= n {
            return n;
        }
        if tokens[i].ident("pub") {
            i += 1;
            if i < n && tokens[i].punct('(') {
                let mut depth = 0usize;
                while i < n {
                    if tokens[i].punct('(') {
                        depth += 1;
                    } else if tokens[i].punct(')') {
                        depth -= 1;
                        if depth == 0 {
                            i += 1;
                            break;
                        }
                    }
                    i += 1;
                }
            }
        } else if tokens[i].ident("unsafe") || tokens[i].ident("async") {
            i += 1;
        } else if tokens[i].ident("extern") {
            i += 1;
            if i < n {
                if let Kind::Str(_) = tokens[i].kind {
                    i += 1;
                }
            }
        } else {
            break;
        }
    }
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut brace = 0usize;
    let mut j = i;
    while j < n {
        match tokens[j].kind {
            Kind::Punct('(') => paren += 1,
            Kind::Punct(')') => paren = paren.saturating_sub(1),
            Kind::Punct('[') => bracket += 1,
            Kind::Punct(']') => bracket = bracket.saturating_sub(1),
            Kind::Punct('{') => {
                if paren == 0 && bracket == 0 && brace == 0 {
                    let mut depth = 1usize;
                    j += 1;
                    while j < n && depth > 0 {
                        if tokens[j].punct('{') {
                            depth += 1;
                        } else if tokens[j].punct('}') {
                            depth -= 1;
                        }
                        j += 1;
                    }
                    return j;
                }
                brace += 1;
            }
            Kind::Punct('}') => brace = brace.saturating_sub(1),
            Kind::Punct(';') if paren == 0 && bracket == 0 && brace == 0 => return j + 1,
            _ => {}
        }
        j += 1;
    }
    n
}

fn active_tokens(source: &str) -> Vec<Tok> {
    let tokens = lex(source);
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < tokens.len() {
        if let Some(after_attr) = is_cfg_test(&tokens, i) {
            i = skip_item(&tokens, after_attr);
            continue;
        }
        out.push(tokens[i].clone());
        i += 1;
    }
    out
}

fn site_names(tokens: &[Tok]) -> Vec<String> {
    let mut sites: Vec<(String, usize, bool)> = Vec::new();
    let mut depth = 0usize;
    let mut out = vec![String::new(); tokens.len()];
    for (i, token) in tokens.iter().enumerate() {
        match &token.kind {
            Kind::Punct('{') => depth += 1,
            Kind::Punct('}') => {
                depth = depth.saturating_sub(1);
                while let Some((_, site_depth, _)) = sites.last() {
                    if *site_depth >= depth {
                        sites.pop();
                    } else {
                        break;
                    }
                }
            }
            Kind::Punct(';') => {
                while let Some((_, site_depth, is_fn)) = sites.last() {
                    if !*is_fn && *site_depth == depth {
                        sites.pop();
                    } else {
                        break;
                    }
                }
            }
            Kind::Ident(keyword) if keyword == "fn" => {
                if let Some(Tok { kind: Kind::Ident(name), .. }) = tokens.get(i + 1) {
                    if !matches!(name.as_str(), "(" | "unsafe" | "extern") {
                        sites.push((name.clone(), depth, true));
                    }
                }
            }
            Kind::Ident(keyword) if keyword == "const" || keyword == "static" => {
                let modifier = matches!(
                    tokens.get(i + 1).map(|t| &t.kind),
                    Some(Kind::Ident(next)) if matches!(next.as_str(), "fn" | "unsafe" | "extern")
                );
                if !modifier {
                    if let Some(Tok { kind: Kind::Ident(name), .. }) = tokens.get(i + 1) {
                        sites.push((name.clone(), depth, false));
                    }
                }
            }
            _ => {}
        }
        out[i] = sites
            .last()
            .map(|(name, _, _)| name.clone())
            .unwrap_or_else(|| "<file>".to_string());
    }
    out
}

#[derive(Debug, Clone)]
struct Site {
    path: String,
    line: usize,
    site: String,
    kind: &'static str,
}

fn scan_source(
    path: &str,
    source: &str,
    vocabulary: &BTreeSet<String>,
    sites_out: &mut Vec<Site>,
) -> usize {
    let tokens = active_tokens(source);
    let names = site_names(&tokens);
    let n = tokens.len();

    // Matching `[` / `]` and each bracket's nearest enclosing bracket.
    let mut matching = vec![None; n];
    let mut parent = vec![None; n];
    let mut stack: Vec<usize> = Vec::new();
    for (i, token) in tokens.iter().enumerate() {
        if token.punct('[') {
            parent[i] = stack.last().copied();
            stack.push(i);
        } else if token.punct(']') {
            if let Some(open) = stack.pop() {
                matching[open] = Some(i);
            }
        }
    }

    // A bracket qualifies when its direct elements include two or more
    // vocabulary string literals.
    let mut qualifies = vec![false; n];
    for (i, token) in tokens.iter().enumerate() {
        if !token.punct('[') {
            continue;
        }
        let Some(close) = matching[i] else { continue };
        let mut nested = 0usize;
        let mut direct = 0usize;
        for token in &tokens[i + 1..close] {
            match &token.kind {
                Kind::Punct('(' | '[' | '{') => nested += 1,
                Kind::Punct(')' | ']' | '}') => nested = nested.saturating_sub(1),
                Kind::Str(value) if nested == 0 && vocabulary.contains(value) => direct += 1,
                _ => {}
            }
        }
        if direct >= 2 {
            qualifies[i] = true;
        }
    }
    let mut count = 0usize;
    for (i, token) in tokens.iter().enumerate() {
        if !qualifies[i] {
            continue;
        }
        let mut ancestor = parent[i];
        let mut suppressed = false;
        while let Some(open) = ancestor {
            if qualifies[open] {
                suppressed = true;
                break;
            }
            ancestor = parent[open];
        }
        if suppressed {
            continue;
        }
        count += 1;
        sites_out.push(Site {
            path: path.to_string(),
            line: token.line,
            site: names[i].clone(),
            kind: "array",
        });
    }

    // Or-pattern / `matches!` runs: two or more string literals joined by `|`.
    let mut i = 0usize;
    while i < n {
        if let Kind::Str(_) = &tokens[i].kind {
            let start = i;
            let mut literals: Vec<String> = Vec::new();
            let mut j = i;
            while let Kind::Str(value) = &tokens[j].kind {
                literals.push(value.clone());
                if j + 2 < n && tokens[j + 1].punct('|') {
                    if let Kind::Str(_) = &tokens[j + 2].kind {
                        j += 2;
                        continue;
                    }
                }
                j += 1;
                break;
            }
            let vocab_count = literals.iter().filter(|s| vocabulary.contains(*s)).count();
            if literals.len() >= 2 && vocab_count >= 2 {
                count += 1;
                sites_out.push(Site {
                    path: path.to_string(),
                    line: tokens[start].line,
                    site: names[start].clone(),
                    kind: "or-pattern",
                });
            }
            i = j;
            continue;
        }
        i += 1;
    }
    count
}

fn production_sources(root: &Path) -> Vec<(String, String)> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                out.push(path);
            }
        }
    }
    let mut files = Vec::new();
    let crates_dir = root.join("crates");
    let Ok(crates) = fs::read_dir(&crates_dir) else {
        panic!("crates directory missing at {}", crates_dir.display());
    };
    for entry in crates.flatten() {
        let src = entry.path().join("src");
        if src.is_dir() {
            walk(&src, &mut files);
        }
    }
    let mut out = Vec::new();
    for path in files {
        let relative = path
            .strip_prefix(root)
            .expect("under repo root")
            .to_string_lossy()
            .replace('\\', "/");
        if relative == GENERATED_TABLE {
            continue;
        }
        // Test-only module files (`mod tests;` / `mod foo_tests;` under
        // `#[cfg(test)]` in their parent) hold no production code; inline
        // `#[cfg(test)]` items inside production files are skipped by
        // `active_tokens`.
        let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if file_name == "tests.rs" || file_name.ends_with("_tests.rs") {
            continue;
        }
        let source = fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        out.push((relative, source));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn vocabulary() -> BTreeSet<String> {
    let table: Value = serde_yaml::from_str(OBJECT_EFFECTS_YML).expect("object_effects.yml parses");
    let mut out = BTreeSet::new();
    for side in ["rows", "singleton_rows"] {
        let rows = table
            .as_mapping()
            .and_then(|map| map.get(Value::String(side.to_string())))
            .and_then(Value::as_mapping)
            .expect("rows mapping");
        for (_, selectors) in rows {
            for (selector, _) in selectors.as_mapping().expect("selector mapping") {
                let name = selector.as_str().expect("selector string");
                if !name.starts_with(|c: char| c.is_ascii_uppercase()) {
                    out.insert(name.to_string());
                }
            }
        }
    }
    out
}

fn rust_string_list(source: &str, constant: &str) -> Vec<String> {
    let header = format!("pub const {constant}: &[&str] = &[");
    let start = source.find(&header).expect("generated constant present") + header.len();
    let rest = &source[start..];
    let end = rest.find("];").expect("generated constant ends");
    rest[..end]
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            line.strip_prefix('"')
                .and_then(|s| s.strip_suffix("\","))
                .map(str::to_string)
        })
        .collect()
}

#[test]
fn selector_literals_match_the_pinned_ratchet() {
    let vocabulary = vocabulary();
    assert_eq!(vocabulary.len(), 242);
    let generated: BTreeSet<String> = rust_string_list(GENERATED_RS, "SELECTOR_VOCABULARY")
        .into_iter()
        .collect();
    assert_eq!(generated, vocabulary, "generated SELECTOR_VOCABULARY disagrees with object_effects.yml");
    assert!(vocabulary.contains("<<"));
    assert!(vocabulary.contains("each"));
    assert!(vocabulary.contains("tap"));
    assert!(!vocabulary.contains("Array"));

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let sources = production_sources(&root);
    assert!(sources.len() >= 150, "scanned only {} files", sources.len());
    assert!(
        !sources.iter().any(|(path, _)| path == GENERATED_TABLE),
        "the generated table module must be excluded"
    );

    let mut measured: BTreeMap<String, usize> = BTreeMap::new();
    let mut sites: Vec<Site> = Vec::new();
    for (path, source) in &sources {
        let count = scan_source(path, source, &vocabulary, &mut sites);
        if count > 0 {
            measured.insert(path.clone(), count);
        }
    }
    let total: usize = measured.values().sum();
    let mut report = format!("measured: {total} selector lists in {} files\n", measured.len());
    for (path, count) in &measured {
        report.push_str(&format!("  {count:>3}  {path}\n"));
    }
    let _ = std::io::stdout().write_all(report.as_bytes());

    let expected: BTreeMap<String, usize> =
        PINNED.iter().map(|(path, count)| ((*path).to_string(), *count)).collect();
    let mut changed = Vec::new();
    let keys: BTreeSet<String> = expected.keys().chain(measured.keys()).cloned().collect();
    for key in keys {
        match (expected.get(&key), measured.get(&key)) {
            (Some(want), Some(got)) if want == got => {}
            (want, got) => changed.push(format!(
                "{key}: pinned {}, scanned {}",
                want.map_or_else(|| "0".to_string(), usize::to_string),
                got.map_or_else(|| "0".to_string(), usize::to_string)
            )),
        }
    }
    if !changed.is_empty() {
        let mut message = String::from(
            "A ratchet row moved. Lower it when a list became a generated-table lookup; \
             a new list of selectors belongs in `object_effects.yml`.\n",
        );
        for line in &changed {
            message.push_str(&format!("  {line}\n"));
        }
        message.push_str("Affected sites:\n");
        for site in &sites {
            if changed.iter().any(|line| line.starts_with(&format!("{}:", site.path))) {
                message.push_str(&format!(
                    "  {}:{} in {} ({})\n",
                    site.path, site.line, site.site, site.kind
                ));
            }
        }
        message.push_str("Current map:\n");
        for (path, count) in &measured {
            message.push_str(&format!("    ({path:?}, {count}),\n"));
        }
        panic!("{message}");
    }
    assert!(changed.is_empty(), "selector-list ratchet moved: {changed:?}");
    assert_eq!(total, 199, "the pinned ratchet total moved");
    assert_eq!(measured.len(), 45, "the pinned ratchet file count moved");
}

#[test]
fn counts_each_form_once_at_the_outermost_and_skips_cfg_test() {
    let source = r#"
        const ADDERS: &[&str] = &["push", "<<", "size", "frobnicate"];
        const NESTED: &[(&str, &[&str])] = &[("Array", &["pop", "shift"])];
        const ONE: &[&str] = &["push", "frobnicate"];
        const NOT_VOCAB: &[&str] = &["frobnicate", "nope"];
        const BYTE_STR: &[&[u8]] = &[b"dup", b"clone"];
        fn m(x: &str) -> bool {
            matches!(x, "push" | "pop") || x == "clear"
        }
        fn n(x: &str) -> u8 {
            match x {
                "clear" | "fill" => 1,
                "push" | "frobnicate" => 2,
                _ => 3,
            }
        }
        #[cfg(test)]
        mod tests {
            const IGNORED: &[&str] = &["push", "pop"];
            fn ignored() { let _ = matches!("clear" | "fill"); }
        }
        fn outer() -> &'static [&'static [&'static str]] {
            &[&["push", "pop"], &["clear", "fill"]]
        }
    "#;
    let vocab: BTreeSet<String> =
        ["push", "<<", "size", "pop", "shift", "dup", "clone", "clear", "fill"]
            .into_iter()
            .map(str::to_string)
            .collect();
    let mut sites = Vec::new();
    let count = scan_source("x.rs", source, &vocab, &mut sites);
    // ADDERS, NESTED, BYTE_STR, m, n (match arm only; `x == "clear"` is a
    // comparison), and the two inner arrays of `outer` (outer itself has no
    // direct string elements) = 7.
    assert_eq!(count, 7, "sites: {sites:?}");
    assert!(sites.iter().all(|site| site.site != "tests" && site.site != "ignored"));
    assert!(sites.iter().any(|site| site.site == "ADDERS"));
    assert!(sites.iter().any(|site| site.site == "NESTED"));
    assert!(sites.iter().any(|site| site.site == "BYTE_STR"));
    assert!(sites.iter().any(|site| site.site == "m"));
    assert!(sites.iter().any(|site| site.site == "n"));
    assert_eq!(sites.iter().filter(|site| site.site == "outer").count(), 2);
}
