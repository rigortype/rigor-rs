#!/usr/bin/env ruby
# frozen_string_literal: true

# The committed CRuby 4.0.5 oracle table for the v0.5.1 slot landing kernel
# (ADR-116 WD15, upstream #3487 slice G1 / #3571; rigor-rs#1499, Phase 1.6).
#
# Drives the v0.5.1 `SlotOracle::Kernel` / `Range` / `Source` dimensions
# against the interpreter running this script and writes a deterministic
# snapshot under harness/oracle_tables/snapshots/slot_landing.jsonl. The rows
# hold CRuby's OBSERVED landings (decoded sentinel indices), never the Ruby
# kernel's answer, so the Rust port is held to the interpreter.
#
# `--check` regenerates from the live interpreter and diffs the committed
# snapshot byte for byte, exiting non-zero on any difference.
#
# The generating Ruby is NAMED: Ruby 4.0.5 (the pin's `.tool-versions` Ruby,
# the host with the oracle's gems, and the Ruby upstream measured the kernel
# against). Never run this with a bare `ruby`; a different RUBY_VERSION is
# refused unless `--allow-ruby` is passed.
#
# The v0.5.1 oracle inputs are the verbatim copies committed under
# harness/slot_landing/v051/ (source tag v0.5.1, commit
# 39fb67d80b97d044312c47961a9985a312dd8eba); no reference checkout and no
# REFERENCE_RIGOR_DIR is read.
#
# Usage (explicit Ruby 4.0.5 binary, from anywhere):
#   /Users/megurine/.local/share/mise/installs/ruby/4.0.5/bin/ruby \
#     harness/slot_landing_oracle.rb [--check] [--allow-ruby]

require "json"
require "digest"

REPO = File.expand_path("..", __dir__)
V051 = File.join(REPO, "harness/slot_landing/v051")
SNAPSHOT_PATH = File.join(REPO, "harness/oracle_tables/snapshots/slot_landing.jsonl")

$LOAD_PATH.unshift(File.join(V051, "lib")) unless $LOAD_PATH.include?(File.join(V051, "lib"))
$LOAD_PATH.unshift(File.join(V051, "spec/support")) unless $LOAD_PATH.include?(File.join(V051, "spec/support"))

require "slot_oracle_dimensions"

EXPECTED_RUBY_VERSION = "4.0.5"
SOURCE_TAG = "v0.5.1"
SOURCE_COMMIT = "39fb67d80b97d044312c47961a9985a312dd8eba"
SOURCE_FILES = {
  "lib/rigor/inference/slot_landing.rb" =>
    "c6740f5f4bb66d6d919143678dbb7f4801c96f09aa7d4e1ee3d01bc57e21b623",
  "lib/rigor/inference/slot_demand.rb" =>
    "44b68be3efca0115ba7ac61acd58d726fd2e4e51606a7b2ccdfe24a5c380e389",
  "spec/support/slot_oracle.rb" =>
    "f158c7445aabf478727bc67b8ba9926dc046b7b2a75357e90e6baa9c9eabf68a",
  "spec/support/slot_oracle_dimensions.rb" =>
    "90ad309d2dc25a63f9caa9b6780873ec0ce5b5d3cd8536b4f5889aa59004e8c7"
}.freeze

# The v0.5.1 spec's pinned shape counts (slot_landing_oracle_spec.rb).
PINNED_SHAPES = {
  "Kernel.fixed" => 1728,
  "Kernel.multiple_assignment" => 184,
  "Kernel.lone_array" => 1296,
  "Kernel.rule_k" => 13_608,
  "Kernel.rule_k_cells" => 1,
  "Kernel.rest_ranges" => 576,
  "Kernel.forbidden_keywords" => 2160,
  "Kernel.strict_keywords" => 1440,
  "Kernel.array_ending_in_hash" => 2304,
  "Kernel.array_beside_keyword" => 1728,
  "Range.bounded" => 2016,
  "Range.union_of_fixed" => 4032,
  "Range.unbounded" => 576,
  "Range.spread" => 4260,
  "Source.projection" => 1619,
  "Source.landing" => 25_904,
  "Source.rbs_projection" => 216
}.freeze

PINNED_RULE_K_CELLS = {
  none: [false, true, :maybe],
  declared: [false, false, false],
  forbidden: [false, :error, false]
}.freeze

# Deterministic sampling strides for the large cross-check dimensions (the
# committed row count per dimension is pinned in the header).
RULE_K_STRIDE = 8
FORBIDDEN_STRIDE = 2
ARRAY_ENDING_STRIDE = 2
ARRAY_BESIDE_STRIDE = 2
BOUNDED_STRIDE = 2
UNBOUNDED_STRIDE = 2
SPREAD_STRIDE = 4
SOURCE_LANDING_STRIDE = 8

class SnapshotBuilder
  attr_reader :rows

  def initialize
    @rows = Hash.new { |hash, key| hash[key] = [] }
    @seen = Hash.new { |hash, key| hash[key] = {} }
  end

  def record(dimension, key, row)
    bucket = @seen[dimension]
    if bucket.key?(key)
      raise "duplicate observation key #{key.inspect} with a different answer" unless bucket[key] == row

      return
    end

    bucket[key] = row
    @rows[dimension] << row
  end
end

def encode_value(value)
  value.is_a?(Symbol) ? value.to_s : value
end

def encode_landing(landing)
  return nil if landing.nil?

  slots, rest = landing
  [slots.map { |value| encode_value(value) }, rest&.map { |value| encode_value(value) }]
end

def encode_observed(observed)
  return nil if observed.nil?

  slots, rest = observed
  [slots.map { |seen, missing| [seen, missing] }, rest]
end

def encode_demand(demand)
  required, optional, rest, post, keywords = demand
  [required, optional, rest, post, keywords.to_s]
end

def encode_cell(answer)
  answer.is_a?(Symbol) ? answer.to_s : answer
end

def normalize_pin(value)
  case value
  when Array then value.map { |element| normalize_pin(element) }
  when Hash then value.to_h { |key, element| [key.to_s, normalize_pin(element)] }
  when Symbol then value.to_s
  else value
  end
end

def check_source_files!
  SOURCE_FILES.each do |relative, expected|
    path = File.join(V051, relative)
    actual = Digest::SHA256.file(path).hexdigest
    next if actual == expected

    abort "slot_landing_oracle: #{relative} sha256 #{actual} != pinned #{expected}"
  end
end

# Run the v0.5.1 dimensions against CRuby and the kernel: every shape count
# must equal the spec's pinned number and there must be no disagreement.
def verify_dimensions!
  results = {
    "Kernel.fixed" => SlotOracle::Kernel.fixed,
    "Kernel.multiple_assignment" => SlotOracle::Kernel.multiple_assignment,
    "Kernel.lone_array" => SlotOracle::Kernel.lone_array,
    "Kernel.rule_k" => SlotOracle::Kernel.rule_k,
    "Kernel.rule_k_cells" => SlotOracle::Kernel.rule_k_cells,
    "Kernel.rest_ranges" => SlotOracle::Kernel.rest_ranges,
    "Kernel.forbidden_keywords" => SlotOracle::Kernel.forbidden_keywords,
    "Kernel.strict_keywords" => SlotOracle::Kernel.strict_keywords,
    "Kernel.array_ending_in_hash" => SlotOracle::Kernel.array_ending_in_hash,
    "Kernel.array_beside_keyword" => SlotOracle::Kernel.array_beside_keyword,
    "Range.bounded" => SlotOracle::Range.bounded,
    "Range.union_of_fixed" => SlotOracle::Range.union_of_fixed,
    "Range.unbounded" => SlotOracle::Range.unbounded,
    "Range.spread" => SlotOracle::Range.spread,
    "Source.projection" => SlotOracle::Source.projection,
    "Source.landing" => SlotOracle::Source.landing,
    "Source.rbs_projection" => SlotOracle::Source.rbs_projection
  }
  results.each do |dimension, result|
    if dimension == "Kernel.rule_k_cells"
      unless result == PINNED_RULE_K_CELLS
        abort "slot_landing_oracle: rule K cells #{result.inspect} != pinned #{PINNED_RULE_K_CELLS.inspect}"
      end

      next
    end
    shapes, disagreements = result
    unless shapes == PINNED_SHAPES.fetch(dimension)
      abort "slot_landing_oracle: #{dimension} shapes #{shapes} != pinned #{PINNED_SHAPES.fetch(dimension)}"
    end
    next if disagreements.empty?

    abort "slot_landing_oracle: #{dimension} has #{disagreements.size} disagreement(s): #{disagreements.first.inspect}"
  end
  results
end

def collect_fixed(builder)
  SlotOracle.demands.product((0..7).to_a) do |demand, count|
    values = SlotOracle.sentinels(count)
    SlotOracle::MODES.each do |kind, how, strict|
      got = SlotOracle.cruby(kind, demand, values, how: how)
      builder.record("Kernel.fixed", [:fixed, kind, how, strict, demand, count],
                     ["fixed", kind.to_s, how.to_s, strict, demand, count, encode_landing(got)])
    end
  end
end

def collect_multiple_assignment(builder)
  SlotOracle.demands(optional: 0..0).product((0..7).to_a) do |(front, _, rest, back), count|
    next if (front + back).zero? && !rest

    values = SlotOracle.sentinels(count)
    got = SlotOracle.decode(SlotOracle.multiple_assignment(front, rest, back).call(values), values)
    demand = [front, 0, rest, back]
    builder.record("Kernel.multiple_assignment", [:multiple_assignment, demand, count],
                   ["multiple_assignment", demand, count, encode_landing(got)])
  end
end

def collect_lone_array(builder)
  SlotOracle.demands.product((0..5).to_a) do |demand, size|
    array = SlotOracle.sentinels(size, "e")
    SlotOracle::MODES.each do |kind, how, strict|
      supply = !strict && SlotOracle::LANDING.auto_splat?(*demand) ? array : [array]
      got = SlotOracle.cruby(kind, demand, [array], how: how, supply: supply)
      builder.record("Kernel.lone_array", [:lone_array, kind, how, strict, demand, size, supply.size],
                     ["lone_array", kind.to_s, how.to_s, strict, demand, size, supply.size,
                      encode_landing(got)])
    end
  end
end

def collect_rule_k(builder)
  supplies = { absent: [nil, :absent], present: [{ k: :v }, :present], empty_splat: [{}, :absent] }
  shape = 0
  SlotOracle.demands.product(%i[none optional rest], supplies.keys, (0..6).to_a) do |demand, tail, supply, count|
    values = SlotOracle.sentinels(count)
    keywords, = supplies.fetch(supply)
    SlotOracle::MODES.each do |kind, how, strict|
      got = SlotOracle.cruby(kind, demand, values, how: how, keywords: keywords, tail: tail)
      if (shape % RULE_K_STRIDE).zero?
        builder.record("Kernel.rule_k", [:rule_k, kind, how, strict, demand, tail, supply, count],
                       ["rule_k", kind.to_s, how.to_s, strict, demand, tail.to_s, supply.to_s, count,
                        encode_landing(got)])
      end
      shape += 1
    end
  end
end

def collect_rule_k_cells(builder)
  cells = SlotOracle::Kernel.rule_k_cells
  %i[none declared forbidden].each do |demand|
    %i[absent present maybe].each_with_index do |supply, index|
      answer = cells.fetch(demand).fetch(index)
      builder.record("Kernel.rule_k_cells", [:rule_k_cell, demand, supply],
                     ["rule_k_cell", demand.to_s, supply.to_s, encode_cell(answer)])
    end
  end
end

def collect_forbidden_keywords(builder)
  supplies = { absent: [nil, :absent], empty_splat: [{}, :absent], present: [{ k: :v }, :present] }
  shape = 0
  SlotOracle.demands.product(supplies.keys, (0..4).to_a) do |demand, supply, count|
    keywords, = supplies.fetch(supply)
    [[:lambda, true], [:proc, false]].each do |kind, strict|
      got = SlotOracle.cruby(kind, demand, SlotOracle.sentinels(count), keywords: keywords, tail: :forbidden)
      if (shape % FORBIDDEN_STRIDE).zero?
        builder.record("Kernel.forbidden_keywords", [:forbidden, kind, demand, supply, count],
                       ["forbidden_keywords", kind.to_s, demand, supply.to_s, count, encode_landing(got)])
      end
      shape += 1
    end
  end
end

def collect_strict_keywords(builder)
  SlotOracle.demands.product((0..4).to_a, %i[lambda proc]) do |demand, count, kind|
    values = SlotOracle.sentinels(count)
    missing = SlotOracle.cruby(kind, demand, values, tail: :required)
    unknown = SlotOracle.cruby(kind, demand, values, keywords: { z: :v }, tail: :optional)
    builder.record("Kernel.strict_keywords", [:keyword_raises, kind, demand, count],
                   ["keyword_raises", kind.to_s, demand, count, encode_landing(missing),
                    encode_landing(unknown)])
  end
end

def collect_array_ending_in_hash(builder)
  shape = 0
  SlotOracle.demands.product(%i[none optional rest forbidden], (0..3).to_a, %i[call yield]) do |demand, tail, size, how|
    array = SlotOracle.sentinels(size, "e") + [{ k: :v }]
    supply = SlotOracle::LANDING.auto_splat?(*demand) ? array : [array]
    got = SlotOracle.cruby(:proc, demand, [array], how: how, tail: tail, supply: supply)
    if (shape % ARRAY_ENDING_STRIDE).zero?
      builder.record("Kernel.array_ending_in_hash", [:array_ending, how, demand, tail, size, supply.size],
                     ["array_ending_in_hash", how.to_s, demand, tail.to_s, size, supply.size,
                      encode_landing(got)])
    end
    shape += 1
  end
end

def collect_array_beside_keyword(builder)
  shape = 0
  SlotOracle.demands.product(%i[none optional rest], (0..3).to_a, %i[call yield]) do |demand, tail, size, how|
    array = SlotOracle.sentinels(size, "e")
    got = SlotOracle.cruby(:proc, demand, [array], how: how, keywords: { k: :v }, tail: tail, supply: [array])
    if (shape % ARRAY_BESIDE_STRIDE).zero?
      builder.record("Kernel.array_beside_keyword", [:array_beside, how, demand, tail, size],
                     ["array_beside_keyword", how.to_s, demand, tail.to_s, size, encode_landing(got)])
    end
    shape += 1
  end
end

def collect_range_bounded(builder)
  shape = 0
  SlotOracle.demands.product(SlotOracle::Range::INTERVALS, SlotOracle::Range::VALUES.keys,
                             SlotOracle::RANGE_MODES) do |demand, (min, max), kind_of_value, mode|
    next if kind_of_value == :arrays && (min..max).cover?(1)

    kind, how, strict = mode
    got = SlotOracle::Range.observed(kind, how, demand, min..max,
                                     SlotOracle::Range::VALUES.fetch(kind_of_value))
    if (shape % BOUNDED_STRIDE).zero?
      builder.record("Range.bounded", [:range_bounded, kind, how, strict, demand, min, max, kind_of_value],
                     ["range_bounded", kind.to_s, how.to_s, strict, demand, min, max, kind_of_value.to_s,
                      encode_observed(got)])
    end
    shape += 1
  end
end

def collect_range_unbounded(builder, horizon)
  shape = 0
  SlotOracle.demands.product((0..3).to_a, SlotOracle::RANGE_MODES) do |demand, min, (kind, how, strict)|
    near = SlotOracle::Range.observed(kind, how, demand, min..horizon)
    far = SlotOracle::Range.observed(kind, how, demand, min..(horizon + 1))
    if (shape % UNBOUNDED_STRIDE).zero?
      builder.record("Range.unbounded", [:range_unbounded, kind, how, strict, demand, min],
                     ["range_unbounded", kind.to_s, how.to_s, strict, demand, min,
                      encode_observed(near), encode_observed(far)])
    end
    shape += 1
  end
end

def collect_range_spread(builder)
  shape = 0
  SlotOracle.demands.product(SlotOracle::Range::INTERVALS, (0..3).to_a, SlotOracle::RANGE_MODES) do |demand, (min, max), size, mode|
    kind, how, strict = mode
    answer = SlotOracle::LANDING.range(min, max, *demand, strict: strict)
    next if answer.nil?
    next unless (min..max).cover?(1)

    array = SlotOracle.sentinels(size, "e")
    supply = answer[2] ? array : [array]
    got = SlotOracle.cruby(kind, demand, [array], how: how, supply: supply)
    if (shape % SPREAD_STRIDE).zero?
      builder.record("Range.spread", [:range_spread, kind, how, strict, demand, min, max, size],
                     ["range_spread", kind.to_s, how.to_s, strict, demand, min, max, size, supply.size,
                      encode_landing(got)])
    end
    shape += 1
  end
end

def collect_projection(builder)
  SlotOracle::Source::LISTS.each do |row|
    list = SlotOracle::Source.generated_list(*row)
    next if list.nil?

    want = SlotOracle::Source.reflected(SlotOracle.callee(:lambda, list, "nil"))
    builder.record("Source.projection", [:projection, list],
                   ["projection", list, encode_demand(want)])
  end
end

def collect_forms(builder)
  SlotOracle::Source::FORMS.each do |name, (list, body, lenient, strict, arrays)|
    arrays = arrays != false
    shapes, disagreements = SlotOracle::Source.compare(list, body, arrays: arrays)
    expected_shapes = arrays ? 16 : 12
    unless shapes == expected_shapes && disagreements.empty?
      abort "slot_landing_oracle: form #{name.inspect} #{shapes} shapes " \
            "#{disagreements.size} disagreement(s)"
    end
    source = SlotOracle::Source.block_source(:proc, list, body)
    projected = [false, true].map { |mode| SlotOracle::Source.project(source, mode) }
    unless projected == [lenient, strict || lenient]
      abort "slot_landing_oracle: form #{name.inspect} projection #{projected.inspect} != pinned"
    end

    observations = []
    [[:lambda, true], [:proc, false]].each do |kind, strict_mode|
      source = SlotOracle::Source.block_source(kind, list, body)
      demand = SlotOracle::Source.project(source, strict_mode).first(4)
      spreads = !strict_mode && SlotOracle::LANDING.auto_splat?(*demand)
      (0..5).each do |count|
        values = SlotOracle.sentinels(count)
        got = SlotOracle.decode(SlotOracle.land(SlotOracle.callee(kind, list, body), values), values)
        observations << [kind.to_s, strict_mode, "values", count, values.size, encode_landing(got)]
      end
      next unless arrays

      [2, 3].each do |size|
        array = SlotOracle.sentinels(size, "e")
        values = [array]
        supply = spreads ? array : [array]
        got = SlotOracle.decode(SlotOracle.land(SlotOracle.callee(kind, list, body), values), supply)
        observations << [kind.to_s, strict_mode, "lone", size, supply.size, encode_landing(got)]
      end
    end
    builder.record("Source::FORMS", [:form, name],
                   ["form", name, list, body, arrays, encode_demand(lenient),
                    encode_demand(strict || lenient), observations])
  end
end

def collect_rbs_projection(builder)
  spelled = { none: nil, optional: "?k: Integer", required: "k: Integer", rest: "**Integer" }
  [0, 1, 2].product([0, 1, 2], [false, true], [0, 1, 2], spelled.keys) do |required, optional, rest, post, tail|
    params = (["Integer"] * required) + (["?Integer"] * optional) + (rest ? ["*Integer"] : []) +
             (["Integer"] * post) + [spelled.fetch(tail)].compact
    list = SlotOracle.parameter_list(required, optional, rest, post, keywords: tail)
    want = SlotOracle::Source.reflected(SlotOracle.callee(:lambda, list, "nil"))
    function = RBS::Parser.parse_method_type("(#{params.join(', ')}) -> void").type
    shape = [
      function.required_positionals.size,
      function.optional_positionals.size,
      !function.rest_positionals.nil?,
      function.trailing_positionals.size,
      !function.required_keywords.empty?,
      !function.optional_keywords.empty?,
      !function.rest_keywords.nil?
    ]
    builder.record("Source.rbs_projection", [:rbs_projection, params],
                   ["rbs_projection", params, shape, encode_demand(want)])
  end
end

def collect_source_landing(builder)
  SlotOracle::Source::LISTS.each_with_index do |row, list_index|
    list = SlotOracle::Source.generated_list(*row)
    next if list.nil?
    next unless (list_index % SOURCE_LANDING_STRIDE).zero?

    body = SlotOracle.result_expression(*row.first(4))
    keywords = row[4] == :required ? { k: :v } : nil
    [[:lambda, true], [:proc, false]].each do |kind, strict|
      source = SlotOracle::Source.block_source(kind, list, body)
      demand = SlotOracle::Source.project(source, strict).first(4)
      spreads = !strict && keywords.nil? && SlotOracle::LANDING.auto_splat?(*demand)
      (0..5).each do |count|
        values = SlotOracle.sentinels(count)
        got = SlotOracle.decode(
          SlotOracle.land(SlotOracle.callee(kind, list, body), values, keywords: keywords), values
        )
        builder.record("Source.landing", [:source_landing, list, kind, strict, "values", count, row[4]],
                       ["source_landing", list, kind.to_s, strict, "values", count, values.size,
                        row[4].to_s, encode_landing(got)])
      end

      [2, 3].each do |size|
        array = SlotOracle.sentinels(size, "e")
        values = [array]
        supply = spreads ? array : [array]
        got = SlotOracle.decode(
          SlotOracle.land(SlotOracle.callee(kind, list, body), values, keywords: keywords), supply
        )
        builder.record("Source.landing", [:source_landing, list, kind, strict, "lone", size, row[4]],
                       ["source_landing", list, kind.to_s, strict, "lone", size, supply.size,
                        row[4].to_s, encode_landing(got)])
      end
    end
  end
end

# The two CRuby pins the kernel does NOT model (slot_landing_oracle_spec.rb's
# "pins CRuby's answers for an empty keyword splat beside a lone Array"): an
# empty `**{}` beside a lone Array keeps the spread only for all-leading-
# required parameters, and a spread Array's trailing Hash is a positional
# value. They are stored as CRuby observations, never compared to the kernel.
def collect_cruby_pins(builder)
  spreading = { "a, b" => "[a, b]", "a, b, c" => "[a, b]", "a," => "[a, nil]" }
  stopped = { "a, b = :d" => "[a, b]", "a, *r" => "[a, r]", "*r, b" => "[r, b]",
              "a, b, k: 0" => "[a, b]", "a, b, **kw" => "[a, b]", "a, b, **nil" => "[a, b]",
              "a, b, &blk" => "[a, b]" }
  spreading.each do |list, body|
    callee = SlotOracle.callee(:proc, list, body)
    under_empty_splat = normalize_pin(callee.call([1, 2], **{}))
    builder.record("Spec.pins", [:pin_empty_splat, list],
                   ["cruby_pin_empty_splat", list, body, "spreading", under_empty_splat, nil])
  end
  stopped.each do |list, body|
    callee = SlotOracle.callee(:proc, list, body)
    under_empty_splat = normalize_pin(callee.call([1, 2], **{}))
    plain = normalize_pin(callee.call([1, 2]))
    builder.record("Spec.pins", [:pin_empty_splat, list],
                   ["cruby_pin_empty_splat", list, body, "stopped", under_empty_splat, plain])
  end
  [
    ["a, *r", "[a, r]", [[1, 2, { k: 3 }]]],
    ["a, b", "[a, b]", [[1, { k: 3 }]]]
  ].each do |list, body, arguments|
    callee = SlotOracle.callee(:proc, list, body)
    result = normalize_pin(callee.call(*arguments))
    builder.record("Spec.pins", [:pin_trailing_hash, list],
                   ["cruby_pin_trailing_hash", list, body, normalize_pin(arguments), result])
  end
end

def build_snapshot
  check_source_files!
  results = verify_dimensions!

  builder = SnapshotBuilder.new
  collect_fixed(builder)
  collect_multiple_assignment(builder)
  collect_lone_array(builder)
  collect_rule_k(builder)
  collect_rule_k_cells(builder)
  collect_forbidden_keywords(builder)
  collect_strict_keywords(builder)
  collect_array_ending_in_hash(builder)
  collect_array_beside_keyword(builder)
  collect_range_bounded(builder)
  collect_range_unbounded(builder, 9)
  collect_range_spread(builder)
  collect_projection(builder)
  collect_forms(builder)
  collect_rbs_projection(builder)
  collect_source_landing(builder)
  collect_cruby_pins(builder)

  dimensions = PINNED_SHAPES.keys.to_h do |dimension|
    rows = builder.rows.key?(dimension) ? builder.rows[dimension].size : 0
    [dimension, { "shapes" => PINNED_SHAPES.fetch(dimension), "rows" => rows }]
  end
  pin_rows = builder.rows.key?("Spec.pins") ? builder.rows["Spec.pins"].size : 0

  ruby_line = RUBY_DESCRIPTION.sub(/ \[[^\]]+\]\z/, "")
  header = {
    "generator" => "harness/slot_landing_oracle.rb",
    "ruby" => ruby_line,
    "ruby_version" => RUBY_VERSION,
    "prism" => Prism::VERSION,
    "rbs" => RBS::VERSION,
    "source" => {
      "tag" => SOURCE_TAG,
      "commit" => SOURCE_COMMIT,
      "sha256" => SOURCE_FILES
    },
    "sampling" => {
      "Kernel.rule_k" => "every #{RULE_K_STRIDE}th shape",
      "Kernel.forbidden_keywords" => "every #{FORBIDDEN_STRIDE}nd shape",
      "Kernel.array_ending_in_hash" => "every #{ARRAY_ENDING_STRIDE}nd shape",
      "Kernel.array_beside_keyword" => "every #{ARRAY_BESIDE_STRIDE}nd shape",
      "Range.bounded" => "every #{BOUNDED_STRIDE}nd shape",
      "Range.unbounded" => "every #{UNBOUNDED_STRIDE}nd shape",
      "Range.spread" => "every #{SPREAD_STRIDE}th CRuby shape",
      "Source.landing" => "every #{SOURCE_LANDING_STRIDE}th generated list (LISTS index)"
    },
    "dimensions" => dimensions,
    "spec_pins" => { "shapes" => pin_rows, "rows" => pin_rows },
    "total_shapes" => PINNED_SHAPES.values.sum
  }

  lines = [JSON.generate({ "header" => header })]
  builder.rows.each_value do |rows|
    rows.each { |row| lines << JSON.generate(row) }
  end
  "#{lines.join("\n")}\n"
end

def check_snapshot(path, content)
  unless File.file?(path)
    warn "DIFF: #{path} is missing"
    return false
  end
  expected = File.read(path, encoding: "UTF-8")
  if expected == content
    puts "OK: #{path} matches live CRuby (#{content.lines.size - 1} rows)"
    return true
  end

  expected_lines = expected.lines(chomp: true)
  live_lines = content.lines(chomp: true)
  warn "DIFF: #{path} does not match live CRuby " \
       "(snapshot #{expected_lines.size} lines, live #{live_lines.size} lines)"
  max = [expected_lines.size, live_lines.size].max
  shown = 0
  max.times do |index|
    next if expected_lines[index] == live_lines[index]

    warn "  line #{index + 1}:"
    warn "    snapshot: #{expected_lines[index] || '<missing>'}"
    warn "    live:     #{live_lines[index] || '<missing>'}"
    shown += 1
    break if shown >= 10
  end
  false
end

# ---------------------------------------------------------------------------
# Main
# ---------------------------------------------------------------------------

args = ARGV.dup
check = false
allow_ruby = false
until args.empty?
  arg = args.shift
  case arg
  when "--check"
    check = true
  when "--allow-ruby"
    allow_ruby = true
  else
    abort "slot_landing_oracle: unknown option #{arg.inspect}"
  end
end

unless allow_ruby || RUBY_VERSION == EXPECTED_RUBY_VERSION
  abort "slot_landing_oracle: requires Ruby #{EXPECTED_RUBY_VERSION} " \
        "(got #{RUBY_VERSION}); pass --allow-ruby to regenerate on purpose"
end

content = build_snapshot
puts "generator: ruby=#{RUBY_VERSION} prism=#{Prism::VERSION} rbs=#{RBS::VERSION} " \
     "source=#{SOURCE_TAG}@#{SOURCE_COMMIT}"

if check
  exit(check_snapshot(SNAPSHOT_PATH, content) ? 0 : 1)
else
  File.write(SNAPSHOT_PATH, content, encoding: "UTF-8")
  puts "wrote #{SNAPSHOT_PATH} (#{content.lines.size - 1} rows)"
end
