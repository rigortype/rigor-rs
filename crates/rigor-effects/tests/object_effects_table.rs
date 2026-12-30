//! The non-interpreter half of upstream's object-effects checks, ported over
//! the vendored `object_effects.yml` and the generated `projections.yml`.
//!
//! Upstream's `object_effects_oracle_spec.rb` runs five CRuby oracles over
//! every sampled row; those stay a bump-time reference ritual (see
//! `vendor/effects/PROVENANCE.md`). Everything here is a pure function of the
//! committed bytes: schema and facet vocabulary, the 399 rows and sample
//! witnesses, the generated-method rules, all 85 projection names / constants
//! / shapes, the 242-selector vocabulary, the embedded digests, and exact
//! equality of the generated Rust module against `projections.yml`.

use std::collections::{BTreeMap, BTreeSet};

use rigor_effects::{
    OBJECT_EFFECTS_SHA256, OBJECT_EFFECTS_YML, PROJECTIONS_SHA256, PROJECTIONS_YML, sha256_hex,
};
use serde_yaml::Value;
use serde_yaml::mapping::Mapping;

const GENERATED_RS: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../rigor-parse/src/object_effects_tables.rs"
));

fn mapping(value: &Value) -> &Mapping {
    value.as_mapping().expect("a YAML mapping")
}

fn map_field<'a>(map: &'a Mapping, key: &str) -> &'a Value {
    map.get(&Value::String(key.to_string()))
        .unwrap_or_else(|| panic!("missing key {key:?}"))
}

fn field<'a>(value: &'a Value, key: &str) -> &'a Value {
    map_field(mapping(value), key)
}

fn string(value: &Value) -> &str {
    value.as_str().expect("a YAML string")
}

fn projection_shape(spec: &Value) -> &str {
    mapping(spec)
        .get(&Value::String("shape".to_string()))
        .and_then(Value::as_str)
        .unwrap_or("set")
}

fn sequence(value: &Value) -> &[Value] {
    value.as_sequence().expect("a YAML sequence")
}

fn string_set(values: &[&str]) -> BTreeSet<String> {
    values.iter().map(|s| (*s).to_string()).collect()
}

fn facet_vocabulary(facet: &str) -> Option<BTreeSet<String>> {
    let values: &[&str] = match facet {
        "receiver" => &[
            "reads", "adds", "removes", "reorders", "rewrites", "replaces", "reconfigures",
        ],
        "removes" => &[
            "nil", "argument", "argument_elements", "block_truthy", "block_falsey",
            "position", "splice", "all", "duplicates", "nested",
        ],
        "parts" => &["elements", "keys", "values"],
        "result" => &[
            "value", "fresh", "fresh_parts", "part", "self", "self_block", "block",
            "holds_self", "arg0", "arg1", "arg2",
        ],
        "arguments" => &["kept", "kept_by_result", "parts_kept", "borrowed"],
        "block" => &["immediate", "deferred"],
        "yields" => &[
            "parts", "fresh_parts", "self", "memo_first", "memo_last", "arguments",
        ],
        "block_value" => &["discarded"],
        "part_arity" => &["0", "1", "1..", "1..2"],
        _ => return None,
    };
    Some(string_set(values))
}

fn collect_strings(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(text) => out.push(text.clone()),
        Value::Sequence(items) => {
            for item in items {
                collect_strings(item, out);
            }
        }
        Value::Mapping(map) => {
            for item in map.values() {
                collect_strings(item, out);
            }
        }
        other => panic!("expected string-shaped facet value, got {other:?}"),
    }
}

fn collect_bools(value: &Value, out: &mut Vec<bool>) {
    match value {
        Value::Bool(flag) => out.push(*flag),
        Value::Sequence(items) => {
            for item in items {
                collect_bools(item, out);
            }
        }
        other => panic!("expected boolean-shaped facet value, got {other:?}"),
    }
}

fn row_map<'a>(doc: &'a Value, side: &str) -> &'a Mapping {
    mapping(field(doc, side))
}

fn every_row<'a>(doc: &'a Value) -> Vec<(&'a str, &'a str, &'a Mapping)> {
    let mut out = Vec::new();
    for side in ["rows", "singleton_rows"] {
        for (owner, selectors) in row_map(doc, side) {
            let owner = string(owner);
            for (selector, facets) in mapping(selectors) {
                out.push((owner, string(selector), mapping(facets)));
            }
        }
    }
    out
}

fn derived_vocabulary(doc: &Value) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for side in ["rows", "singleton_rows"] {
        for (_, selectors) in row_map(doc, side) {
            for (selector, _) in mapping(selectors) {
                let name = string(selector);
                if !name.starts_with(|c: char| c.is_ascii_uppercase()) {
                    out.insert(name.to_string());
                }
            }
        }
    }
    out
}

fn load() -> (Value, Value) {
    let table: Value = serde_yaml::from_str(OBJECT_EFFECTS_YML).expect("object_effects.yml parses");
    let projections: Value =
        serde_yaml::from_str(PROJECTIONS_YML).expect("projections.yml parses");
    (table, projections)
}

#[test]
fn the_embedded_digests_match_the_generated_module() {
    assert_eq!(sha256_hex(OBJECT_EFFECTS_YML.as_bytes()), OBJECT_EFFECTS_SHA256);
    assert_eq!(sha256_hex(PROJECTIONS_YML.as_bytes()), PROJECTIONS_SHA256);
    assert!(GENERATED_RS.contains(&format!(
        "pub const OBJECT_EFFECTS_SHA256: &str = \"{OBJECT_EFFECTS_SHA256}\";"
    )));
    assert!(GENERATED_RS.contains(&format!(
        "pub const PROJECTIONS_SHA256: &str = \"{PROJECTIONS_SHA256}\";"
    )));
}

#[test]
fn the_table_has_the_schema_vocabulary_and_399_rows() {
    let (table, projections) = load();
    assert_eq!(field(&table, "schema").as_u64(), Some(1));
    assert_eq!(
        mapping(field(&table, "samples")).keys().map(string).collect::<BTreeSet<_>>(),
        BTreeSet::from(["oracle", "hand"])
    );

    let mut wrong = Vec::new();
    let rows = every_row(&table);
    assert_eq!(rows.len(), 399);
    assert_eq!(
        rows.iter().filter(|(_, _, facets)| {
            // singleton rows are counted through the side map below
            let _ = facets;
            true
        }).count(),
        399
    );
    let instance_count: usize =
        row_map(&table, "rows").values().map(|sels| mapping(sels).len()).sum();
    let singleton_count: usize =
        row_map(&table, "singleton_rows").values().map(|sels| mapping(sels).len()).sum();
    assert_eq!(instance_count, 390);
    assert_eq!(singleton_count, 9);

    for (owner, selector, facets) in &rows {
        let label = format!("{owner}#{selector}");
        for (facet, value) in *facets {
            let facet = string(facet);
            if facet == "why" {
                assert!(!string(value).is_empty(), "{label}: empty why");
                continue;
            }
            if facet == "empties" {
                let mut values = Vec::new();
                collect_bools(value, &mut values);
                if values.iter().any(|v| !matches!(v, true | false)) {
                    wrong.push(format!("{label}: empties"));
                }
                continue;
            }
            if facet == "rebinds_self" {
                let mut values = Vec::new();
                collect_bools(value, &mut values);
                if values.iter().any(|v| !*v) {
                    wrong.push(format!("{label}: rebinds_self"));
                }
                continue;
            }
            if facet == "samples" {
                let mut values = Vec::new();
                collect_strings(value, &mut values);
                for sample in values {
                    if !matches!(sample.as_str(), "oracle" | "hand") {
                        wrong.push(format!("{label}: sample {sample}"));
                    }
                }
                continue;
            }
            let Some(allowed) = facet_vocabulary(facet) else {
                wrong.push(format!("{label}: facet {facet}"));
                continue;
            };
            let mut values = Vec::new();
            collect_strings(value, &mut values);
            for item in values {
                if !allowed.contains(&item) {
                    wrong.push(format!("{label}: {facet} {item}"));
                }
            }
        }
        // Every reads / fresh / borrowed / immediate claim names a sample;
        // a hand sample names its witness.
        let values = |name: &str| -> Vec<String> {
            let mut out = Vec::new();
            if let Some(value) = facets.get(&Value::String(name.to_string())) {
                collect_strings(value, &mut out);
            }
            out
        };
        let claims = values("receiver") == ["reads"]
            || values("result").iter().any(|v| v == "fresh")
            || values("arguments").iter().any(|v| v == "borrowed")
            || values("block").iter().any(|v| v == "immediate");
        let samples = values("samples");
        if claims && samples.is_empty() {
            wrong.push(format!("{label}: no samples"));
        }
        if samples.iter().any(|s| s == "hand") {
            let why = facets
                .get(&Value::String("why".to_string()))
                .and_then(Value::as_str)
                .unwrap_or("");
            if why.is_empty() {
                wrong.push(format!("{label}: hand sample with no why"));
            }
        }
    }
    assert_eq!(wrong, Vec::<String>::new());

    // positions cover every owner whose rows state a `parts` facet, and are
    // all used.
    let positions = mapping(field(&table, "positions"));
    let mut parts_owners = BTreeSet::new();
    for (owner, _, facets) in &rows {
        if facets.contains_key(&Value::String("parts".to_string())) {
            parts_owners.insert((*owner).to_string());
        }
    }
    let position_owners: BTreeSet<String> = positions.keys().map(string).map(str::to_string).collect();
    assert_eq!(parts_owners, position_owners);

    // The five generated-method rules.
    let generated = mapping(field(&table, "generated"));
    let generated_names: BTreeSet<String> = generated.keys().map(string).map(str::to_string).collect();
    assert_eq!(
        generated_names,
        ["attr_reader", "attr_writer", "struct_member_reader", "struct_member_writer", "delegator"]
            .into_iter()
            .map(str::to_string)
            .collect()
    );
    for (kind, rule) in generated {
        let why = field(rule, "why");
        assert!(!string(why).is_empty(), "generated rule {} has no why", string(kind));
    }

    // Projections: 85 names, unique constants, known shapes.
    let declared = mapping(field(&table, "projections"));
    assert_eq!(declared.len(), 85);
    let mut shapes = BTreeMap::new();
    let mut constants = BTreeSet::new();
    for (name, spec) in declared {
        let name = string(name);
        let constant = string(field(spec, "constant"));
        let shape = projection_shape(spec).to_string();
        assert!(constant.starts_with("Rigor::"), "{name}: constant {constant}");
        assert!(constants.insert(constant.to_string()), "{name}: duplicate constant");
        assert!(
            matches!(
                shape.as_str(),
                "set" | "array" | "by_class_set" | "by_class" | "by_class_indexed"
                    | "groups" | "indexed" | "arities"
            ),
            "{name}: unknown shape {shape}"
        );
        *shapes.entry(shape).or_insert(0usize) += 1;
        // Every selector a projection names is in the row vocabulary, apart
        // from a curated projection's `violations:` entries (a name its query
        // does not hold for and which may have no row yet).
        let vocab = derived_vocabulary(&table);
        let violations: BTreeSet<String> = mapping(spec)
            .get(&Value::String("violations".to_string()))
            .map(|value| mapping(value).keys().map(string).map(str::to_string).collect())
            .unwrap_or_default();
        for key in ["names", "except", "plus", "violations"] {
            if let Some(value) = mapping(spec).get(&Value::String(key.to_string())) {
                if key == "names" {
                    let mut names = Vec::new();
                    match value {
                        Value::Mapping(map) => {
                            for list in map.values() {
                                for item in sequence(list) {
                                    names.push(string(item).to_string());
                                }
                            }
                        }
                        Value::Sequence(items) => {
                            for item in items {
                                names.push(string(item).to_string());
                            }
                        }
                        _ => panic!("{name}: names shape"),
                    }
                    for item in names {
                        if violations.contains(&item) {
                            continue;
                        }
                        assert!(vocab.contains(&item), "{name}: name {item} not in vocabulary");
                    }
                } else {
                    for key_value in mapping(value).keys() {
                        let item = string(key_value);
                        if violations.contains(item) {
                            continue;
                        }
                        assert!(vocab.contains(item), "{name}: {key} {item} not in vocabulary");
                    }
                }
            }
        }
    }
    assert_eq!(
        shapes,
        BTreeMap::from([
            ("arities".to_string(), 1),
            ("array".to_string(), 17),
            ("by_class".to_string(), 3),
            ("by_class_indexed".to_string(), 2),
            ("by_class_set".to_string(), 5),
            ("groups".to_string(), 1),
            ("indexed".to_string(), 1),
            ("set".to_string(), 55),
        ])
    );

    // The projection dump agrees with the table, in definition order.
    assert_eq!(field(&projections, "schema").as_u64(), Some(1));
    assert_eq!(string(field(&projections, "ruby_version")), "4.0.5");
    let vocabulary: Vec<String> =
        sequence(field(&projections, "vocabulary")).iter().map(string).map(str::to_string).collect();
    let derived: Vec<String> = derived_vocabulary(&table).into_iter().collect();
    assert_eq!(vocabulary, derived);
    assert_eq!(vocabulary.len(), 242);
    let dumped = mapping(field(&projections, "projections"));
    assert_eq!(dumped.len(), 85);
    let declared_names: Vec<String> =
        declared.keys().map(string).map(str::to_string).collect();
    let dumped_names: Vec<String> = dumped.keys().map(string).map(str::to_string).collect();
    assert_eq!(dumped_names, declared_names);
    for (name, spec) in declared {
        let name = string(name);
        let dump = field(&projections, "projections");
        let dumped_spec = field(dump, name);
        assert_eq!(
            string(field(dumped_spec, "constant")),
            string(field(spec, "constant")),
            "{name}: constant"
        );
        let shape = projection_shape(spec);
        assert_eq!(string(field(dumped_spec, "shape")), shape, "{name}: shape");
    }

    // The generated module's SELECTOR_VOCABULARY agrees with the dump.
    let generated_vocab = rust_string_list(GENERATED_RS, "SELECTOR_VOCABULARY");
    assert_eq!(generated_vocab, vocabulary);

    // The generated Rust module is byte-identical to a fresh rendering of the
    // dump.
    assert_eq!(
        render_generated_rust(&table, &projections),
        GENERATED_RS,
        "crates/rigor-parse/src/object_effects_tables.rs is stale — \
         run `python3 harness/vendor_effects.py`"
    );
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
            line.strip_prefix('"').and_then(|s| s.strip_suffix("\","))
                .map(str::to_string)
        })
        .collect()
}

// ---------------------------------------------------------------------------
// The exact renderer for `crates/rigor-parse/src/object_effects_tables.rs`.
// Kept in the test so a hand-edit of the generated module fails `cargo test`
// even where `harness/vendor_effects.py --check` cannot run.
// ---------------------------------------------------------------------------

fn q(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

fn sorted_keys(map: &Mapping) -> Vec<String> {
    let mut keys: Vec<String> = map.keys().map(string).map(str::to_string).collect();
    keys.sort();
    keys
}

fn render_generated_rust(table: &Value, projections: &Value) -> String {
    let dumped = mapping(field(projections, "projections"));
    let names: Vec<String> = dumped.keys().map(string).map(str::to_string).collect();
    let mut lines: Vec<String> = vec![
        "//! GENERATED — do not hand-edit. `python3 harness/vendor_effects.py`".into(),
        "//!".into(),
        "//! Selector tables resolved from the reference's `Rigor::Effects::ObjectEffects`".into(),
        "//! at tag `v0.5.1` (forward-staged while the pin is `v0.4.9`), over the".into(),
        "//! vendored `crates/rigor-effects/vendor/effects/object_effects.yml` and".into(),
        "//! `projections.yml`. Every absent projection is present here, unconsumed, so a".into(),
        "//! later slice wires a table rather than re-spelling selectors.".into(),
        String::new(),
        "/// sha256 of `vendor/effects/object_effects.yml` (v0.5.1 staged snapshot).".into(),
        format!("pub const OBJECT_EFFECTS_SHA256: &str = {};", q(OBJECT_EFFECTS_SHA256)),
        String::new(),
        "/// sha256 of `vendor/effects/projections.yml`.".into(),
        format!("pub const PROJECTIONS_SHA256: &str = {};", q(PROJECTIONS_SHA256)),
        String::new(),
        "/// Every projection name, in the table's definition order.".into(),
        "pub const PROJECTION_NAMES: &[&str] = &[".into(),
    ];
    for name in &names {
        lines.push(format!("    {},", q(name)));
    }
    lines.push("];".into());
    lines.push(String::new());
    lines.push("/// Every projection's `(name, upstream constant, shape)` in definition order.".into());
    lines.push("pub const PROJECTION_CONSTANTS: &[(&str, &str, &str)] = &[".into());
    for name in &names {
        let spec = map_field(dumped, name);
        let shape = field(spec, "shape").as_str().unwrap_or("set");
        lines.push(format!(
            "    ({}, {}, {}),",
            q(name),
            q(string(field(spec, "constant"))),
            q(shape)
        ));
    }
    lines.push("];".into());
    lines.push(String::new());
    lines.push("/// The lowercase selectors the table rows name (instance and singleton, minus".into());
    lines.push("/// capitalised spellings). Read by the source ratchet and the table test.".into());
    lines.push("pub const SELECTOR_VOCABULARY: &[&str] = &[".into());
    for selector in derived_vocabulary(table) {
        lines.push(format!("    {},", q(&selector)));
    }
    lines.push("];".into());

    for name in &names {
        let spec = map_field(dumped, name);
        let constant = string(field(spec, "constant"));
        let shape = string(field(spec, "shape"));
        let value = field(spec, "value");
        let const_name = name.to_uppercase();
        lines.push(String::new());
        lines.push(format!("/// `{name}` — `{constant}` ({shape})."));
        match shape {
            "set" | "array" => {
                lines.push(format!("pub const {const_name}: &[&str] = &["));
                for item in sequence(value) {
                    lines.push(format!("    {},", q(string(item))));
                }
                lines.push("];".into());
            }
            "by_class_set" | "by_class" | "groups" => {
                lines.push(format!("pub const {const_name}: &[(&str, &[&str])] = &["));
                let map = mapping(value);
                for key in sorted_keys(map) {
                    let items = sequence(map_field(mapping(value), &key));
                    if items.is_empty() {
                        lines.push(format!("    ({}, &[]),", q(&key)));
                    } else {
                        lines.push(format!("    ({}, &[", q(&key)));
                        for item in items {
                            lines.push(format!("        {},", q(string(item))));
                        }
                        lines.push("    ]),".into());
                    }
                }
                lines.push("];".into());
            }
            "indexed" => {
                lines.push(format!("pub const {const_name}: &[(&str, &[usize])] = &["));
                let map = mapping(value);
                for key in sorted_keys(map) {
                    let mut indices: Vec<u64> =
                        sequence(map_field(mapping(value), &key)).iter().map(|v| v.as_u64().unwrap()).collect();
                    indices.sort_unstable();
                    let rendered: Vec<String> = indices.iter().map(u64::to_string).collect();
                    lines.push(format!("    ({}, &[{}]),", q(&key), rendered.join(", ")));
                }
                lines.push("];".into());
            }
            "by_class_indexed" => {
                lines.push("#[allow(clippy::type_complexity)]".into());
                lines.push(format!(
                    "pub const {const_name}: &[(&str, &[(&str, &[usize])])] = &["
                ));
                let map = mapping(value);
                for klass in sorted_keys(map) {
                    let inner = mapping(map_field(mapping(value), &klass));
                    if inner.is_empty() {
                        lines.push(format!("    ({}, &[]),", q(&klass)));
                    } else {
                        lines.push(format!("    ({}, &[", q(&klass)));
                        for selector in sorted_keys(inner) {
                            let mut indices: Vec<u64> = sequence(map_field(mapping(map_field(mapping(value), &klass)), &selector))
                                .iter()
                                .map(|v| v.as_u64().unwrap())
                                .collect();
                            indices.sort_unstable();
                            let rendered: Vec<String> =
                                indices.iter().map(u64::to_string).collect();
                            lines.push(format!(
                                "        ({}, &[{}]),",
                                q(&selector),
                                rendered.join(", ")
                            ));
                        }
                        lines.push("    ]),".into());
                    }
                }
                lines.push("];".into());
            }
            "arities" => {
                lines.push(format!(
                    "pub const {const_name}: &[(&str, (u32, Option<u32>))] = &["
                ));
                let map = mapping(value);
                for selector in sorted_keys(map) {
                    let text = string(map_field(mapping(value), &selector));
                    let (low, high) = match text.split_once("..") {
                        None => {
                            let n: u32 = text.parse().unwrap();
                            (n, Some(n))
                        }
                        Some((low, high)) => (
                            low.parse().unwrap(),
                            if high.is_empty() { None } else { Some(high.parse().unwrap()) },
                        ),
                    };
                    let high_text = match high {
                        None => "None".to_string(),
                        Some(high) => format!("Some({high})"),
                    };
                    lines.push(format!(
                        "    ({}, ({low}, {high_text})),",
                        q(&selector)
                    ));
                }
                lines.push("];".into());
            }
            other => panic!("unknown projection shape {other}"),
        }
    }

    let union = |parts: &[&str]| -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for projection in parts {
            let value = map_field(dumped, projection);
            for item in sequence(map_field(mapping(value), "value")) {
                let selector = string(item).to_string();
                if !out.contains(&selector) {
                    out.push(selector);
                }
            }
        }
        out
    };
    let shape_mutators = union(&[
        "array_mutators",
        "hash_shape_mutators",
        "hash_lookup_mutators",
        "string_mutators",
    ]);
    let content_adders = union(&["array_content_adders", "hash_content_adders"]);

    lines.push(String::new());
    lines.push("/// Derived union: `array_mutators` ∪ `hash_shape_mutators` ∪".into());
    lines.push("/// `hash_lookup_mutators` ∪ `string_mutators` (`SHAPE_MUTATORS`, 72).".into());
    lines.push("pub const SHAPE_MUTATORS: &[&str] = &[".into());
    for selector in shape_mutators {
        lines.push(format!("    {},", q(&selector)));
    }
    lines.push("];".into());
    lines.push(String::new());
    lines.push("/// Derived union: `array_content_adders` ∪ `hash_content_adders` (11).".into());
    lines.push("pub const CONTENT_ADDERS: &[&str] = &[".into());
    for selector in content_adders {
        lines.push(format!("    {},", q(&selector)));
    }
    lines.push("];".into());
    lines.push(String::new());
    lines.join("\n")
}
