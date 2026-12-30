#!/usr/bin/env python3
"""Regenerate the vendored effect catalogue and generated selector tables.

The vendored tree (ADR-0043 slices 1-2) is the reference's whole `data/effects/`
surface: `registry.yml` (the label vocabulary), `core.yml` (the per-method
catalogue), and — forward-staged from tag `v0.5.1` while the pin is `v0.4.9` —
`object_effects.yml` (ADR-135 WD3's object-effects table). The first two are
copied VERBATIM from the PINNED submodule; `object_effects.yml` is copied
verbatim from the pinned submodule's own object store at the staged tag because
it does not exist at the pin.

Three files are GENERATED from `Rigor::Effects::ObjectEffects` (the reference's
own reader, asked through an explicit Ruby 4.0.5 from a fresh cwd outside the
export — never parsed out of Ruby or YAML source, invariant I12):

- `crates/rigor-effects/vendor/effects/projections.yml` — every projection in
  `TABLE.projections` definition order (name, upstream constant, shape, value)
  plus the lowercase row-selector vocabulary;
- `crates/rigor-parse/src/object_effects_tables.rs` — the Rust selector tables;
- `crates/rigor-effects/vendor/effects/mutators.yml` — the compatibility view
  `core.yml`'s `mutators:` names read (`array`, `hash`, `string`, `set`).

`--check` is the drift GATE: it re-derives everything in memory and compares
bytes, including the generated Rust module. At the `v0.4.9` pin it verifies
`registry.yml` / `core.yml` against the pin and `object_effects.yml` /
`projections.yml` against the staged `v0.5.1` tag; once the pin itself carries
`data/effects/object_effects.yml` it verifies all four against the pin with no
staging branch.

Usage:
    python3 harness/vendor_effects.py [--check] [<data-effects-dir>]

    --check              do not write: compare the committed tree against the
                         source byte-for-byte and exit 1 on ANY difference,
                         printing both sha256s per file
    <data-effects-dir>   override the source directory (defaults to the pinned
                         submodule's `data/effects`); for a bisect, not for
                         routine use

Environment:
    RUBY                 explicit Ruby 4.0.5 interpreter (defaults to
                         `mise which ruby`, then `ruby`); the script refuses
                         any interpreter whose RUBY_VERSION is not 4.0.5 and
                         refuses a cwd inside `reference/rigor` (UPSTREAM.md's
                         oracle invocation hazard).

`PROVENANCE.md` is NOT generated — it records the pin, the date, the digests and
the carve-outs, which are a human's to write. It is carried across a
regeneration untouched, exactly as `vendor_rbs.py` carries its own.
"""
import hashlib
import io
import json
import os
import shutil
import subprocess
import sys
import tarfile
import tempfile

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
VENDOR = os.path.join(REPO, "crates/rigor-effects/vendor/effects")
SOURCE = os.path.join(REPO, "reference/rigor/data/effects")
REFERENCE = os.path.join(REPO, "reference/rigor")
TABLE_RS = os.path.join(REPO, "crates/rigor-parse/src/object_effects_tables.rs")

# The whole of upstream's `data/effects/`. Stated rather than globbed: a file
# upstream ADDS must be a deliberate decision here, not a silent copy.
FILES = ("registry.yml", "core.yml")
OBJECT_EFFECTS = "object_effects.yml"
PROJECTIONS = "projections.yml"
MUTATORS = "mutators.yml"

# The pin and the forward-staged tag for `object_effects.yml` (absent at the
# `v0.4.9` pin; it first lands in #3717). The staging is retired automatically
# once the pinned `data/effects/` carries the file.
PIN_TAG = "v0.4.9"
PIN_COMMIT = "d4a04a505a2e4534492027e9726c08bac9cfc3f5"
STAGED_TAG = "v0.5.1"
STAGED_COMMIT = "39fb67d80b97d044312c47961a9985a312dd8eba"
STAGED_TAG_OBJECT = "baf2d416365b20b19be61cb36e4dd594e7dfade5"
STAGED_OBJECT_EFFECTS_SHA256 = (
    "c961a00a325aae4800658d3742c18323d376ac3265fa428db1574e3968b34014"
)

# The compatibility view's sets, in upstream's `Catalog::MUTATOR_SETS` order,
# each read from the named projection of `object_effects.yml`.
MUTATOR_SETS = (
    ("array", "array_mutators"),
    ("hash", "hash_mutators"),
    ("string", "string_mutators"),
    ("set", "set_mutators"),
)
EXPECTED_COUNTS = {"array": 31, "hash": 20, "string": 42, "set": 19}

# Authored, not generated — carried across a regeneration (the `vendor_rbs.py`
# precedent for `PROVENANCE.md` + `overlay/`).
CARRIED = ("PROVENANCE.md",)

RUBY_VERSION_REQUIRED = "4.0.5"

# The Ruby script that asks the reference's own reader for every projection.
# It writes one canonical JSON object on stdout; Python renders the committed
# YAML and Rust bytes deterministically. The reference resolves the values —
# this script never parses `object_effects.yml` or the Ruby source itself.
RUBY_DUMP = r"""
require "json"

REQUIRED_RUBY_VERSION = "4.0.5"
raise "RUBY_VERSION is #{RUBY_VERSION}, expected #{REQUIRED_RUBY_VERSION}" unless
  RUBY_VERSION == REQUIRED_RUBY_VERSION

cwd = File.expand_path(Dir.pwd)
[ENV["FORBIDDEN_CWD"], ENV["FORBIDDEN_EXPORT"]].compact.each do |path|
  forbidden = File.expand_path(path)
  if cwd == forbidden || cwd.start_with?("#{forbidden}/")
    raise "refusing to run with cwd #{cwd} inside #{forbidden}"
  end
end

reader = ARGV.fetch(0)
require reader
table = Rigor::Effects::ObjectEffects::TABLE

def encode_value(shape, value)
  case shape
  when "set"
    { "kind" => "set", "items" => value.to_a.map(&:to_s).sort }
  when "array"
    { "kind" => "array", "items" => value.map(&:to_s) }
  when "by_class_set"
    { "kind" => "by_class_set",
      "entries" => value.to_h { |k, v| [k.to_s, v.to_a.map(&:to_s).sort] } }
  when "by_class"
    { "kind" => "by_class",
      "entries" => value.to_h { |k, v| [k.to_s, v.map(&:to_s)] } }
  when "by_class_indexed"
    { "kind" => "by_class_indexed",
      "entries" => value.to_h { |k, m|
        [k.to_s, m.to_h { |sel, idx| [sel.to_s, idx] }]
      } }
  when "groups"
    { "kind" => "groups",
      "entries" => value.to_h { |g, s| [g.to_s, s.to_a.map(&:to_s).sort] } }
  when "indexed"
    { "kind" => "indexed",
      "entries" => value.to_h { |sel, idx| [sel.to_s, idx] } }
  when "arities"
    { "kind" => "arities",
      "entries" => value.to_h { |sel, range| [sel.to_s, range.inspect] } }
  else
    raise "unknown projection shape #{shape.inspect}"
  end
end

vocabulary = (table.rows[:instance].values.flat_map(&:keys) +
              table.rows[:singleton].values.flat_map(&:keys))
             .map(&:to_s).grep_v(/\A[A-Z]/).uniq.sort

projections = table.projections.map do |name, spec|
  shape = String(spec.fetch("shape", "set"))
  {
    "name" => name.to_s,
    "constant" => String(spec.fetch("constant")),
    "shape" => shape,
    "value" => encode_value(shape, table.projection(name))
  }
end

STDOUT.write(JSON.generate({
  "ruby_version" => RUBY_VERSION,
  "vocabulary" => vocabulary,
  "projections" => projections
}))
"""


def sha256(path):
    with open(path, "rb") as handle:
        return hashlib.sha256(handle.read()).hexdigest()


def sha256_bytes(data):
    return hashlib.sha256(data).hexdigest()


def q(text):
    """A deterministic double-quoted scalar valid as YAML and as a Rust string."""
    return json.dumps(text, ensure_ascii=False)


def resolve_ruby():
    """The explicit Ruby 4.0.5 interpreter; never a bare one from inside a tree."""
    explicit = os.environ.get("RUBY")
    if explicit:
        candidate = explicit
    else:
        candidate = None
        mise = shutil.which("mise")
        if mise:
            try:
                out = subprocess.check_output(
                    [mise, "exec", f"ruby@{RUBY_VERSION_REQUIRED}", "--", "which", "ruby"],
                    cwd=REPO, text=True, stderr=subprocess.DEVNULL
                ).strip()
                if out and os.path.isfile(out):
                    candidate = out
            except (OSError, subprocess.CalledProcessError):
                candidate = None
        if candidate is None:
            candidate = shutil.which("ruby") or "ruby"
    try:
        version = subprocess.check_output(
            [candidate, "-e", "print RUBY_VERSION"], cwd=REPO, text=True,
            stderr=subprocess.DEVNULL
        ).strip()
    except (OSError, subprocess.CalledProcessError) as error:
        sys.exit(f"vendor_effects: cannot run Ruby interpreter {candidate!r}: {error}")
    if version != RUBY_VERSION_REQUIRED:
        sys.exit(
            f"vendor_effects: {candidate} is Ruby {version}, expected "
            f"{RUBY_VERSION_REQUIRED} — set RUBY= to the explicit 4.0.5 interpreter "
            "(never run bare ruby inside reference/rigor; UPSTREAM.md hazard)"
        )
    return candidate


def git_show(ref, path):
    try:
        return subprocess.check_output(
            ["git", "-C", REFERENCE, "show", f"{ref}:{path}"]
        )
    except subprocess.CalledProcessError as error:
        sys.exit(
            f"vendor_effects: cannot read {ref}:{path} from the pinned submodule's "
            f"object store: {error}\n"
            "  populate it with `git submodule update --init reference/rigor` and "
            "never point at another checkout (UPSTREAM.md hazard 3)."
        )


def verify_staged_tag():
    try:
        commit = subprocess.check_output(
            ["git", "-C", REFERENCE, "rev-parse", "--verify", f"{STAGED_TAG}^{{commit}}"],
            text=True, stderr=subprocess.DEVNULL
        ).strip()
    except (OSError, subprocess.CalledProcessError):
        sys.exit(
            f"vendor_effects: staged tag {STAGED_TAG} is absent from the pinned "
            "submodule's object store — `object_effects.yml` does not exist at the "
            f"pin and the forward-staged snapshot cannot be resolved.\n"
            "  fetch the tag in the submodule (never point at another checkout)."
        )
    if commit != STAGED_COMMIT:
        sys.exit(
            f"vendor_effects: {STAGED_TAG} resolves to {commit}, expected "
            f"{STAGED_COMMIT} — the staged snapshot's source moved."
        )
    try:
        tag_object = subprocess.check_output(
            ["git", "-C", REFERENCE, "rev-parse", "--verify", f"{STAGED_TAG}^{{tag}}"],
            text=True, stderr=subprocess.DEVNULL
        ).strip()
    except (OSError, subprocess.CalledProcessError):
        tag_object = None
    if tag_object and tag_object != STAGED_TAG_OBJECT:
        sys.exit(
            f"vendor_effects: annotated tag {STAGED_TAG} is {tag_object}, expected "
            f"{STAGED_TAG_OBJECT}."
        )
    return commit


def export_object_effects(ref, temp):
    """Export the reader + table at `ref` into `temp/export` via git archive."""
    export = os.path.join(temp, "export")
    os.makedirs(export, exist_ok=True)
    archive = subprocess.check_output(
        [
            "git", "-C", REFERENCE, "archive", ref,
            "data/effects/object_effects.yml",
            "lib/rigor/effects/object_effects.rb",
        ]
    )
    with tarfile.open(fileobj=io.BytesIO(archive)) as tar:
        tar.extractall(export)
    return export


def dump_projections(ruby, export, temp):
    """Ask the reference's `Rigor::Effects::ObjectEffects` for every projection."""
    script = os.path.join(temp, "dump_projections.rb")
    with open(script, "w", encoding="utf-8") as handle:
        handle.write(RUBY_DUMP)
    reader = os.path.join(export, "lib/rigor/effects/object_effects.rb")
    env = dict(os.environ)
    env["FORBIDDEN_CWD"] = REFERENCE
    env["FORBIDDEN_EXPORT"] = export
    try:
        raw = subprocess.check_output(
            [ruby, script, reader], cwd=temp, env=env
        )
    except subprocess.CalledProcessError as error:
        sys.exit(f"vendor_effects: projection dump failed: {error}")
    payload = json.loads(raw.decode("utf-8"))
    if payload.get("ruby_version") != RUBY_VERSION_REQUIRED:
        sys.exit(
            f"vendor_effects: dump reported Ruby {payload.get('ruby_version')!r}, "
            f"expected {RUBY_VERSION_REQUIRED}"
        )
    return payload


def render_projections(payload):
    """The deterministic `projections.yml` bytes."""
    lines = [
        "# GENERATED — do not hand-edit. `python3 harness/vendor_effects.py`",
        "#",
        "# Every `Rigor::Effects::ObjectEffects` projection of the vendored",
        f"# `object_effects.yml`, resolved by asking the reference's own reader at",
        f"# tag `{STAGED_TAG}` (forward-staged while the pin is `{PIN_TAG}`), plus the",
        "# lowercase row-selector vocabulary the source ratchet reads. Never parsed",
        "# out of the Ruby source (invariant I12).",
        "schema: 1",
        f"ruby_version: {q(payload['ruby_version'])}",
        "vocabulary:",
    ]
    for selector in sorted(set(payload["vocabulary"])):
        lines.append(f"  - {q(selector)}")
    lines.append("projections:")
    for projection in payload["projections"]:
        name = projection["name"]
        lines.append(f"  {name}:")
        lines.append(f"    constant: {q(projection['constant'])}")
        lines.append(f"    shape: {projection['shape']}")
        value = projection["value"]
        kind = value["kind"]
        if kind in ("set", "array"):
            items = value["items"]
            if not items:
                lines.append("    value: []")
            else:
                lines.append("    value:")
                for item in items:
                    lines.append(f"      - {q(item)}")
        elif kind in ("by_class_set", "by_class", "groups"):
            entries = value["entries"]
            if not entries:
                lines.append("    value: {}")
                continue
            lines.append("    value:")
            for key in sorted(entries):
                items = entries[key]
                if not items:
                    lines.append(f"      {q(key)}: []")
                else:
                    lines.append(f"      {q(key)}:")
                    for item in items:
                        lines.append(f"        - {q(item)}")
        elif kind == "indexed":
            entries = value["entries"]
            if not entries:
                lines.append("    value: {}")
                continue
            lines.append("    value:")
            for key in sorted(entries):
                indices = sorted(entries[key])
                rendered = ", ".join(str(i) for i in indices)
                lines.append(f"      {q(key)}: [{rendered}]")
        elif kind == "by_class_indexed":
            entries = value["entries"]
            if not entries:
                lines.append("    value: {}")
                continue
            lines.append("    value:")
            for klass in sorted(entries):
                inner = entries[klass]
                if not inner:
                    lines.append(f"      {q(klass)}: {{}}")
                    continue
                lines.append(f"      {q(klass)}:")
                for selector in sorted(inner):
                    indices = sorted(inner[selector])
                    rendered = ", ".join(str(i) for i in indices)
                    lines.append(f"        {q(selector)}: [{rendered}]")
        elif kind == "arities":
            entries = value["entries"]
            if not entries:
                lines.append("    value: {}")
                continue
            lines.append("    value:")
            for selector in sorted(entries):
                lines.append(f"      {q(selector)}: {q(entries[selector])}")
        else:
            raise ValueError(f"unknown projection kind {kind!r} for {name}")
    return ("\n".join(lines) + "\n").encode("utf-8")


def parse_arity(text):
    low, dots, high = text.partition("..")
    if not dots:
        return (int(low), int(low))
    return (int(low), int(high) if high else None)


def rust_str(text):
    return '"' + text.replace("\\", "\\\\").replace('"', '\\"') + '"'


def render_rust(payload, object_effects_sha, projections_sha):
    """The deterministic `crates/rigor-parse/src/object_effects_tables.rs`."""
    projections = payload["projections"]
    names = [p["name"] for p in projections]
    if len(names) != len(set(names)):
        raise ValueError("duplicate projection name")
    constants = [p["constant"] for p in projections]
    if len(constants) != len(set(constants)):
        raise ValueError("duplicate projection constant")
    by_name = {p["name"]: p for p in projections}

    lines = [
        "//! GENERATED — do not hand-edit. `python3 harness/vendor_effects.py`",
        "//!",
        "//! Selector tables resolved from the reference's `Rigor::Effects::ObjectEffects`",
        f"//! at tag `{STAGED_TAG}` (forward-staged while the pin is `{PIN_TAG}`), over the",
        "//! vendored `crates/rigor-effects/vendor/effects/object_effects.yml` and",
        "//! `projections.yml`. Every absent projection is present here, unconsumed, so a",
        "//! later slice wires a table rather than re-spelling selectors.",
        "",
        f"/// sha256 of `vendor/effects/object_effects.yml` ({STAGED_TAG} staged snapshot).",
        f"pub const OBJECT_EFFECTS_SHA256: &str = {rust_str(object_effects_sha)};",
        "",
        "/// sha256 of `vendor/effects/projections.yml`.",
        f"pub const PROJECTIONS_SHA256: &str = {rust_str(projections_sha)};",
        "",
        "/// Every projection name, in the table's definition order.",
        "pub const PROJECTION_NAMES: &[&str] = &[",
    ]
    for name in names:
        lines.append(f"    {rust_str(name)},")
    lines.extend([
        "];",
        "",
        "/// Every projection's `(name, upstream constant, shape)` in definition order.",
        "pub const PROJECTION_CONSTANTS: &[(&str, &str, &str)] = &[",
    ])
    for projection in projections:
        lines.append(
            f"    ({rust_str(projection['name'])}, {rust_str(projection['constant'])}, "
            f"{rust_str(projection['shape'])}),"
        )
    lines.extend([
        "];",
        "",
        "/// The lowercase selectors the table rows name (instance and singleton, minus",
        "/// capitalised spellings). Read by the source ratchet and the table test.",
        "pub const SELECTOR_VOCABULARY: &[&str] = &[",
    ])
    for selector in sorted(set(payload["vocabulary"])):
        lines.append(f"    {rust_str(selector)},")
    lines.append("];")

    def emit_str_list(items, indent):
        if not items:
            return "&[]"
        body = [f"{indent}    {rust_str(item)}," for item in items]
        return "&[\n" + "\n".join(body) + f"\n{indent}]"

    def emit_usize_list(indices):
        return "&[" + ", ".join(str(i) for i in indices) + "]"

    for projection in projections:
        name = projection["name"]
        const_name = name.upper()
        value = projection["value"]
        kind = value["kind"]
        lines.append("")
        lines.append(
            f"/// `{name}` — `{projection['constant']}` ({projection['shape']})."
        )
        if kind in ("set", "array"):
            items = value["items"]
            lines.append(f"pub const {const_name}: &[&str] = &[")
            for item in items:
                lines.append(f"    {rust_str(item)},")
            lines.append("];")
        elif kind in ("by_class_set", "by_class", "groups"):
            entries = value["entries"]
            lines.append(f"pub const {const_name}: &[(&str, &[&str])] = &[")
            for key in sorted(entries):
                items = entries[key]
                if not items:
                    lines.append(f"    ({rust_str(key)}, &[]),")
                else:
                    lines.append(f"    ({rust_str(key)}, &[")
                    for item in items:
                        lines.append(f"        {rust_str(item)},")
                    lines.append("    ]),")
            lines.append("];")
        elif kind == "indexed":
            entries = value["entries"]
            lines.append(f"pub const {const_name}: &[(&str, &[usize])] = &[")
            for key in sorted(entries):
                lines.append(
                    f"    ({rust_str(key)}, {emit_usize_list(sorted(entries[key]))}),"
                )
            lines.append("];")
        elif kind == "by_class_indexed":
            entries = value["entries"]
            lines.append("#[allow(clippy::type_complexity)]")
            lines.append(
                f"pub const {const_name}: &[(&str, &[(&str, &[usize])])] = &["
            )
            for klass in sorted(entries):
                inner = entries[klass]
                if not inner:
                    lines.append(f"    ({rust_str(klass)}, &[]),")
                else:
                    lines.append(f"    ({rust_str(klass)}, &[")
                    for selector in sorted(inner):
                        lines.append(
                            f"        ({rust_str(selector)}, "
                            f"{emit_usize_list(sorted(inner[selector]))}),"
                        )
                    lines.append("    ]),")
            lines.append("];")
        elif kind == "arities":
            entries = value["entries"]
            lines.append(
                f"pub const {const_name}: &[(&str, (u32, Option<u32>))] = &["
            )
            for selector in sorted(entries):
                low, high = parse_arity(entries[selector])
                high_rendered = "None" if high is None else f"Some({high})"
                lines.append(
                    f"    ({rust_str(selector)}, ({low}, {high_rendered})),"
                )
            lines.append("];")
        else:
            raise ValueError(f"unknown projection kind {kind!r} for {name}")

    def union(*names_for_union):
        out = []
        for projection_name in names_for_union:
            for selector in by_name[projection_name]["value"]["items"]:
                if selector not in out:
                    out.append(selector)
        return out

    shape_mutators = union(
        "array_mutators", "hash_shape_mutators", "hash_lookup_mutators",
        "string_mutators"
    )
    content_adders = union("array_content_adders", "hash_content_adders")

    lines.extend([
        "",
        "/// Derived union: `array_mutators` ∪ `hash_shape_mutators` ∪",
        "/// `hash_lookup_mutators` ∪ `string_mutators` (`SHAPE_MUTATORS`, 72).",
        "pub const SHAPE_MUTATORS: &[&str] = &[",
    ])
    for selector in shape_mutators:
        lines.append(f"    {rust_str(selector)},")
    lines.extend([
        "];",
        "",
        "/// Derived union: `array_content_adders` ∪ `hash_content_adders` (11).",
        "pub const CONTENT_ADDERS: &[&str] = &[",
    ])
    for selector in content_adders:
        lines.append(f"    {rust_str(selector)},")
    lines.extend(["];", ""])
    return "\n".join(lines).encode("utf-8")


def render_mutators(payload):
    """The `mutators.yml` compatibility view, as bytes."""
    by_name = {p["name"]: p for p in payload["projections"]}
    lines = [
        "# GENERATED — do not hand-edit. `python3 harness/vendor_effects.py`",
        "#",
        "# The by-reference mutator sets `core.yml`'s `mutators:` key names,",
        "# generated from the object-effects table projections (`projections.yml`).",
        "# Upstream keeps the lists as `Rigor::Effects::ObjectEffects` projections,",
        "# not as `%i[…]` literals; the port needs their contents because a selector",
        "# in its class's set is a receiver mutation on the row path AND the posture",
        "# path (`catalog.rb:194`, `:253`).",
        "#",
        "# Every selector is quoted: `<<`, `[]=`, `!` and the bang family are not",
        "# plain YAML scalars.",
        "schema: 1",
        "sets:",
    ]
    for set_name, projection_name in MUTATOR_SETS:
        projection = by_name[projection_name]
        selectors = projection["value"]["items"]
        if len(selectors) != EXPECTED_COUNTS[set_name]:
            raise ValueError(
                f"{projection_name}: {len(selectors)} selectors, expected "
                f"{EXPECTED_COUNTS[set_name]} — the pin changed what counts as a "
                "receiver mutation; re-read the diff as a SEMANTIC change and move "
                "EXPECTED_COUNTS + the crate's count test together"
            )
        lines.append(f"  {set_name}:")
        origin = f"{OBJECT_EFFECTS}: {projection_name} ({projection['constant']})"
        lines.append(f"    from: {q(origin)}")
        lines.append("    selectors:")
        lines.extend(f"      - {q(selector)}" for selector in selectors)
    return ("\n".join(lines) + "\n").encode("utf-8")


def check_source(source):
    if not os.path.isdir(source):
        sys.exit(
            f"vendor_effects: no such directory {source}\n"
            "  the reference submodule is probably unpopulated — run\n"
            "    git submodule update --init reference/rigor\n"
            "  and never point this at a local rigor checkout (UPSTREAM.md hazard 3)."
        )
    missing = [name for name in FILES if not os.path.isfile(os.path.join(source, name))]
    if missing:
        sys.exit(f"vendor_effects: {source} is missing {', '.join(missing)}")


def report_extra(source):
    """Upstream files this recipe does not vendor — a new one is a decision."""
    present = {n for n in os.listdir(source) if not n.startswith(".")}
    return sorted(present - set(FILES) - {OBJECT_EFFECTS})


def effective_sources(source):
    """Return `(object_effects_bytes, projections_payload, ruby, mode)`.

    At the pin (`object_effects.yml` absent from `data/effects/`), the table and
    its reader come from the pinned submodule's own object store at `v0.5.1`.
    After the bump (the pin carries the file), everything comes from the pin.
    """
    pin_has_object_effects = os.path.isfile(os.path.join(source, OBJECT_EFFECTS))
    custom = os.path.abspath(source) != os.path.abspath(SOURCE)
    ruby = resolve_ruby()
    temp = tempfile.mkdtemp(prefix="rigor-object-effects-")
    try:
        if pin_has_object_effects:
            if custom:
                export = os.path.join(temp, "export")
                os.makedirs(os.path.join(export, "data/effects"), exist_ok=True)
                os.makedirs(os.path.join(export, "lib/rigor/effects"), exist_ok=True)
                shutil.copyfile(
                    os.path.join(source, OBJECT_EFFECTS),
                    os.path.join(export, "data/effects", OBJECT_EFFECTS),
                )
                shutil.copyfile(
                    os.path.join(source, os.pardir, os.pardir, "lib/rigor/effects/object_effects.rb"),
                    os.path.join(export, "lib/rigor/effects/object_effects.rb"),
                )
                mode = "pin"
            else:
                export = export_object_effects("HEAD", temp)
                mode = "pin"
            object_effects = open(
                os.path.join(export, "data/effects", OBJECT_EFFECTS), "rb"
            ).read()
        else:
            if custom:
                sys.exit(
                    f"vendor_effects: {source} has no {OBJECT_EFFECTS}; an override "
                    "directory is used verbatim and has no staged-tag fallback."
                )
            verify_staged_tag()
            export = export_object_effects(STAGED_TAG, temp)
            object_effects = open(
                os.path.join(export, "data/effects", OBJECT_EFFECTS), "rb"
            ).read()
            if sha256_bytes(object_effects) != STAGED_OBJECT_EFFECTS_SHA256:
                sys.exit(
                    f"vendor_effects: staged {OBJECT_EFFECTS} sha256 is "
                    f"{sha256_bytes(object_effects)}, expected "
                    f"{STAGED_OBJECT_EFFECTS_SHA256} — the staged snapshot moved."
                )
            mode = "staged"
        payload = dump_projections(ruby, export, temp)
        return object_effects, payload, ruby, mode
    finally:
        shutil.rmtree(temp, ignore_errors=True)


def main():
    args = [a for a in sys.argv[1:] if not a.startswith("--")]
    check = "--check" in sys.argv
    if len(args) > 1:
        print(__doc__)
        return 2
    source = os.path.abspath(args[0]) if args else SOURCE
    check_source(source)

    print(f"source:   {source}")
    print(f"vendor:   {VENDOR}")
    extra = report_extra(source)
    if extra:
        print(f"NOTE:     upstream also ships {', '.join(extra)} — not vendored by this recipe")

    object_effects, payload, ruby, mode = effective_sources(source)
    print(f"ruby:     {ruby} ({RUBY_VERSION_REQUIRED})")
    if mode == "staged":
        print(
            f"staged:   {OBJECT_EFFECTS} + projections from {STAGED_TAG} "
            f"({STAGED_COMMIT[:9]}) in the pinned submodule's object store; "
            f"pin is {PIN_TAG} ({PIN_COMMIT[:9]})"
        )
    else:
        print(f"pin:      all files from {PIN_TAG} ({PIN_COMMIT[:9]})")

    projections = render_projections(payload)
    mutators = render_mutators(payload)
    object_effects_sha = sha256_bytes(object_effects)
    projections_sha = sha256_bytes(projections)
    rust = render_rust(payload, object_effects_sha, projections_sha)

    derived = {
        OBJECT_EFFECTS: object_effects,
        PROJECTIONS: projections,
        MUTATORS: mutators,
    }
    targets = {
        "registry.yml": os.path.join(source, "registry.yml"),
        "core.yml": os.path.join(source, "core.yml"),
        OBJECT_EFFECTS: OBJECT_EFFECTS,
        PROJECTIONS: PROJECTIONS,
        MUTATORS: MUTATORS,
        os.path.relpath(TABLE_RS, REPO): rust,
    }

    def source_bytes(name):
        if name in derived:
            return derived[name]
        target = targets[name]
        if isinstance(target, bytes):
            return target
        return open(target, "rb").read()

    if check:
        mismatched = []
        for name in (
            "registry.yml", "core.yml", OBJECT_EFFECTS, PROJECTIONS, MUTATORS,
            os.path.relpath(TABLE_RS, REPO),
        ):
            src = source_bytes(name)
            dst_path = (
                TABLE_RS if name == os.path.relpath(TABLE_RS, REPO)
                else os.path.join(VENDOR, name)
            )
            dst = open(dst_path, "rb").read() if os.path.isfile(dst_path) else None
            src_digest = sha256_bytes(src)
            dst_digest = sha256_bytes(dst) if dst is not None else "ABSENT"
            status = "ok" if dst is not None and src_digest == dst_digest else "MISMATCH"
            label = "derived" if name in (PROJECTIONS, MUTATORS) else (
                "generated" if name == os.path.relpath(TABLE_RS, REPO) else
                ("staged" if name == OBJECT_EFFECTS and mode == "staged" else "pin")
            )
            print(f"  {name:<48} {status}  ({label})")
            print(f"    source {src_digest}")
            print(f"    vendor {dst_digest}")
            if status != "ok":
                mismatched.append(name)
        if mismatched:
            print("CHECK: MISMATCH vs the source — re-vendor, and read the diff as a")
            print("       SEMANTIC change, not a copy (UPSTREAM.md step 3).")
            return 1
        print("CHECK: committed tree matches the source exactly.")
        return 0

    for name in FILES:
        shutil.copyfile(os.path.join(source, name), os.path.join(VENDOR, name))
    with open(os.path.join(VENDOR, OBJECT_EFFECTS), "wb") as handle:
        handle.write(object_effects)
    with open(os.path.join(VENDOR, PROJECTIONS), "wb") as handle:
        handle.write(projections)
    with open(os.path.join(VENDOR, MUTATORS), "wb") as handle:
        handle.write(mutators)
    with open(TABLE_RS, "wb") as handle:
        handle.write(rust)
    carried = [n for n in CARRIED if os.path.isfile(os.path.join(VENDOR, n))]
    print(
        f"WROTE:    {len(FILES) + 4} file(s)  "
        f"({', '.join(carried) or 'nothing'} carried over; update PROVENANCE.md by hand)"
    )
    for name in (
        "registry.yml", "core.yml", OBJECT_EFFECTS, PROJECTIONS, MUTATORS,
        os.path.relpath(TABLE_RS, REPO),
    ):
        path = TABLE_RS if name == os.path.relpath(TABLE_RS, REPO) else os.path.join(VENDOR, name)
        print(f"  {name:<48} {sha256(path)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
