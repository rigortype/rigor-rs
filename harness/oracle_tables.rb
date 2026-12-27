#!/usr/bin/env ruby
# frozen_string_literal: true

# Oracle tables for the dispatch redesign (rigor-rs#1417, RFC §4.2).
#
# Loads the PINNED reference (reference/rigor, UPSTREAM.md) and writes a
# deterministic, line-oriented snapshot under harness/oracle_tables/snapshots/.
# `--check` compares the live reference against the checked-in snapshot and
# exits non-zero on any diff.
#
# Usage:
#   ruby -I reference/rigor/lib -I reference/rigor/plugins/rigor-rbs-inline/lib \
#     harness/oracle_tables.rb <table> [--check] [--snapshot PATH] [--detail CLASS]
#
# Tables:
#   types        unique `to_s` of every method type the reference builds
#   definitions  per input/class/side: built or error class, ancestors, own
#                method names, and a digest of the full per-method defs;
#                `--detail CLASS` prints the full per-method defs on demand
#   translate    the reference RbsTypeTranslator's rendering of each method type
#   acceptance   the reference Acceptance predicates over the fixed carrier set
#                in harness/oracle_tables/acceptance/types.json
#   ladder       the reference CallLadder tables (when defined at this pin) and
#                the MethodDispatcher tier arrays
#
# Model-table inputs (types, definitions, translate): the port's embedded RBS
# file set (crates/rigor-index/vendor/rbs, parsed directly) and every
# harness/clusters/dispatch/<row>/sig/ added on top of that base. For a row
# input only the classes/interfaces declared in the row's own sig files are
# recorded, so the base universe is not repeated once per row.
#
# Env: REFERENCE_RIGOR_DIR (default reference/rigor, the pinned submodule).
# Never point it at another checkout — UPSTREAM.md hazard 3.

require "json"
require "digest"
require "fileutils"
require "set"

REPO = File.expand_path("..", __dir__)
REFERENCE_RIGOR_DIR = File.expand_path(ENV.fetch("REFERENCE_RIGOR_DIR", "reference/rigor"), REPO)

$LOAD_PATH.unshift(File.join(REFERENCE_RIGOR_DIR, "lib")) unless $LOAD_PATH.include?(File.join(REFERENCE_RIGOR_DIR, "lib"))
plugin_lib = File.join(REFERENCE_RIGOR_DIR, "plugins", "rigor-rbs-inline", "lib")
$LOAD_PATH.unshift(plugin_lib) unless $LOAD_PATH.include?(plugin_lib)

require "rigor"
require "rigor/inference/acceptance"
require "rigor/inference/rbs_type_translator"
require "rbs"

VENDOR_RBS_DIR = File.join(REPO, "crates/rigor-index/vendor/rbs")
DISPATCH_CLUSTER_DIR = File.join(REPO, "harness/clusters/dispatch")
SNAPSHOT_DIR = File.join(REPO, "harness/oracle_tables/snapshots")
ACCEPTANCE_FIXTURE = File.join(REPO, "harness/oracle_tables/acceptance/types.json")
TABLES = %w[types definitions translate acceptance ladder].freeze
TIER_ARRAY_NAMES = %i[PRECISE_TIERS_HEAD STDLIB_SINGLETON_FOLDERS PRECISE_TIERS_TAIL].freeze

# ---------------------------------------------------------------------------
# Reference environment inputs
# ---------------------------------------------------------------------------

def parse_signature_source(path)
  absolute = File.expand_path(path)
  buffer = RBS::Buffer.new(name: absolute, content: File.read(absolute, encoding: "UTF-8"))
  _, directives, decls = RBS::Parser.parse_signature(buffer)
  RBS::Source::RBS.new(buffer, directives, decls)
end

def build_unresolved_base_env
  env = RBS::Environment.new
  Dir.glob(File.join(VENDOR_RBS_DIR, "**/*.rbs")).sort.each do |path|
    env.add_source(parse_signature_source(path))
  end
  env
end

# Add one row's signature files to a copy of the base env. A duplicate
# declaration quarantines the file, matching the reference loader's per-file
# `add_project_parsed_decls` rescue.
def resolve_row_env(base_unresolved, sig_files)
  env = base_unresolved.dup
  sig_files.sort.each do |path|
    absolute = File.expand_path(path)
    begin
      env.add_source(parse_signature_source(path))
    rescue RBS::DuplicatedDeclarationError
      env.sources.reject! { |source| source.buffer.name == absolute }
    end
  end
  env.resolve_type_names
end

def declared_classes(env, files)
  paths = files.map { |path| File.expand_path(path) }.to_set
  env.class_decls.filter_map do |name, entry|
    hit = false
    entry.each_decl do |decl|
      buffer_name = decl.location&.buffer&.name&.to_s
      hit = true if buffer_name && paths.include?(File.expand_path(buffer_name))
    end
    name if hit
  end.sort_by(&:to_s)
end

def declared_interfaces(env, files)
  paths = files.map { |path| File.expand_path(path) }.to_set
  env.interface_decls.filter_map do |name, entry|
    buffer_name = entry.decl.location&.buffer&.name&.to_s
    name if buffer_name && paths.include?(File.expand_path(buffer_name))
  end.sort_by(&:to_s)
end

def load_model_inputs
  base_unresolved = build_unresolved_base_env
  base_env = base_unresolved.resolve_type_names
  inputs = [
    {
      name: "embedded",
      env: base_env,
      classes: base_env.class_decls.keys.sort_by(&:to_s),
      interfaces: base_env.interface_decls.keys.sort_by(&:to_s)
    }
  ]

  Dir.glob(File.join(DISPATCH_CLUSTER_DIR, "*", "sig")).sort.each do |sig_dir|
    next unless File.directory?(sig_dir)

    row = File.basename(File.dirname(sig_dir))
    sig_files = Dir.glob(File.join(sig_dir, "**/*.rbs")).sort
    env = resolve_row_env(base_unresolved, sig_files)
    inputs << {
      name: "row:#{row}",
      env: env,
      classes: declared_classes(env, sig_files),
      interfaces: declared_interfaces(env, sig_files)
    }
  end
  inputs
end

# ---------------------------------------------------------------------------
# Definitions helpers
# ---------------------------------------------------------------------------

def render_ancestors(definition)
  definition.ancestors.ancestors.map do |ancestor|
    name = ancestor.name.to_s
    if ancestor.respond_to?(:args) && !ancestor.args.empty?
      "#{name}[#{ancestor.args.map(&:to_s).join(', ')}]"
    else
      name
    end
  end
end

def full_method_defs(definition)
  definition.methods.keys.sort_by(&:to_s).map do |method_name|
    method = definition.methods[method_name]
    {
      "name" => method_name.to_s,
      "accessibility" => method.accessibility.to_s,
      "alias_of" => method.alias_of&.to_s,
      "defs" => method.defs.map do |method_def|
        {
          "defined_in" => method_def.defined_in.to_s,
          "implemented_in" => method_def.implemented_in.to_s,
          "type" => method_def.type.to_s
        }
      end
    }
  end
end

def build_definition(builder, type_name, side)
  side == :instance ? builder.build_instance(type_name) : builder.build_singleton(type_name)
end

def definition_row(builder, type_name, side, input_name)
  class_name = type_name.to_s.delete_prefix("::")
  definition = build_definition(builder, type_name, side)
  digest = Digest::SHA256.hexdigest(JSON.generate(full_method_defs(definition)))
  own_methods = definition.methods.select { |_, method| method.defined_in == type_name }
                              .keys.map(&:to_s).sort
  {
    "input" => input_name,
    "class" => class_name,
    "side" => side.to_s,
    "status" => "built",
    "ancestors" => render_ancestors(definition),
    "methods" => own_methods,
    "digest" => digest
  }
rescue StandardError => e
  {
    "input" => input_name,
    "class" => class_name,
    "side" => side.to_s,
    "status" => e.class.name,
    "ancestors" => nil,
    "methods" => nil,
    "digest" => nil
  }
end

def each_definition_row(inputs)
  inputs.each do |input|
    builder = RBS::DefinitionBuilder.new(env: input[:env])
    input[:classes].each do |type_name|
      %i[instance singleton].each do |side|
        yield definition_row(builder, type_name, side, input[:name])
      end
    end
  end
end

def table_definitions(inputs)
  rows = []
  each_definition_row(inputs) { |row| rows << row }
  rows.sort_by { |row| [row["input"], row["class"], row["side"]] }
end

def detail_definitions(inputs, wanted)
  wanted = wanted.to_s.delete_prefix("::")
  matched = false
  inputs.each do |input|
    builder = RBS::DefinitionBuilder.new(env: input[:env])
    type_name = input[:classes].find { |name| name.to_s.delete_prefix("::") == wanted }
    next unless type_name

    matched = true
    %i[instance singleton].each do |side|
      puts "input: #{input[:name]}"
      puts "class: #{wanted}"
      puts "side: #{side}"
      begin
        definition = build_definition(builder, type_name, side)
      rescue StandardError => e
        puts "status: #{e.class.name}"
        puts "message: #{e.message.lines.first.to_s.strip}"
        next
      end
      puts "status: built"
      puts "ancestors: #{render_ancestors(definition).join(', ')}"
      full_method_defs(definition).each do |method|
        alias_part = method["alias_of"] ? " alias_of=#{method["alias_of"]}" : ""
        puts "  method: #{method["name"]} (#{method["accessibility"]})#{alias_part}"
        method["defs"].each do |method_def|
          puts "    defined_in=#{method_def["defined_in"]} implemented_in=#{method_def["implemented_in"]}"
          puts "    type: #{method_def["type"]}"
        end
      end
    end
  end
  abort "oracle_tables: class #{wanted.inspect} not found in any input" unless matched
end

# ---------------------------------------------------------------------------
# Method-type collection and translation
# ---------------------------------------------------------------------------

def collect_method_types(inputs)
  types = {}
  inputs.each do |input|
    env = input[:env]
    builder = RBS::DefinitionBuilder.new(env: env)
    input[:classes].each do |type_name|
      %i[instance singleton].each do |side|
        begin
          definition = build_definition(builder, type_name, side)
        rescue StandardError
          next
        end
        definition.methods.keys.sort_by(&:to_s).each do |method_name|
          definition.methods[method_name].method_types.each do |method_type|
            types[method_type.to_s] ||= method_type
          end
        end
      end
    end
    input[:interfaces].each do |interface_name|
      begin
        definition = builder.build_interface(interface_name)
      rescue StandardError
        next
      end
      definition.methods.keys.sort_by(&:to_s).each do |method_name|
        definition.methods[method_name].method_types.each do |method_type|
          types[method_type.to_s] ||= method_type
        end
      end
    end
  end
  types
end

def translate_type(rbs_type)
  Rigor::Inference::RbsTypeTranslator.translate(rbs_type).describe(:short)
end

def render_param(param)
  translated = translate_type(param.type)
  return translated unless param.name

  name = param.name.to_s
  if name.match?(/\A[a-zA-Z0-9_]+\z/)
    "#{translated} #{name}"
  else
    "#{translated} `#{name}`"
  end
end

def render_function(function)
  return "(...) -> #{translate_type(function.return_type)}" unless function.respond_to?(:required_positionals)

  params = []
  params.concat(function.required_positionals.map { |param| render_param(param) })
  params << "..." if function.respond_to?(:forwarding?) && function.forwarding?
  params.concat(function.optional_positionals.map { |param| "?#{render_param(param)}" })
  params << "*#{render_param(function.rest_positionals)}" if function.rest_positionals
  params.concat(function.trailing_positionals.map { |param| render_param(param) })
  params.concat(function.required_keywords.map { |name, param| "#{name}: #{render_param(param)}" })
  params.concat(function.optional_keywords.map { |name, param| "?#{name}: #{render_param(param)}" })
  params << "**#{render_param(function.rest_keywords)}" if function.rest_keywords
  "(#{params.join(', ')}) -> #{translate_type(function.return_type)}"
end

def render_method_type(method_type)
  rendered = render_function(method_type.type)
  if (block = method_type.block)
    self_binding = block.self_type ? "[self: #{translate_type(block.self_type)}] " : ""
    rendered = "#{rendered} #{block.required ? '' : '?'}{ #{self_binding}#{render_function(block.type)} }"
  end
  prefix = method_type.type_params.empty? ? "" : "[#{method_type.type_params.join(', ')}] "
  "#{prefix}#{rendered}"
end

def table_types(inputs)
  collect_method_types(inputs).keys.sort.map { |method_type| { "method_type" => method_type } }
end

def table_translate(inputs)
  collect_method_types(inputs).sort_by { |method_type, _| method_type }.map do |method_type, rbs_method_type|
    {
      "method_type" => method_type,
      "translated" => render_method_type(rbs_method_type)
    }
  end
end

# ---------------------------------------------------------------------------
# Acceptance table
# ---------------------------------------------------------------------------

def verdict(result)
  return "yes" if result.yes?
  return "no" if result.no?

  "maybe"
end

def table_acceptance
  fixture = JSON.parse(File.read(ACCEPTANCE_FIXTURE, encoding: "UTF-8"))
  variables = Array(fixture["variables"]).map(&:to_sym)
  types = fixture.fetch("types").map do |entry|
    rbs_type = RBS::Parser.parse_type(entry.fetch("rbs"), variables: variables)
    [entry.fetch("label"), Rigor::Inference::RbsTypeTranslator.translate(rbs_type)]
  end
  types.sort_by!(&:first)

  acceptance = Rigor::Inference::Acceptance
  rows = []

  if acceptance.respond_to?(:accepts)
    results = types.flat_map do |self_label, self_type|
      types.map do |other_label, other_type|
        {
          "self" => self_label, "other" => other_label,
          "result" => verdict(acceptance.accepts(self_type, other_type, mode: :gradual))
        }
      end
    end
    rows << { "predicate" => "accepts", "mode" => "gradual", "results" => results }
  end

  if types.first && types.first[1].respond_to?(:accepts)
    results = types.flat_map do |self_label, self_type|
      types.map do |other_label, other_type|
        {
          "self" => self_label, "other" => other_label,
          "result" => verdict(self_type.accepts(other_type, mode: :gradual))
        }
      end
    end
    rows << { "predicate" => "Type#accepts", "mode" => "gradual", "results" => results }
  end

  if acceptance.respond_to?(:class_or_module_nominal?)
    results = types.map do |label, type|
      { "type" => label, "result" => acceptance.class_or_module_nominal?(type) }
    end
    rows << { "predicate" => "class_or_module_nominal?", "results" => results }
  end

  if acceptance.respond_to?(:maybe_rests_on_unread_shape?)
    results = types.flat_map do |param_label, param_type|
      types.map do |arg_label, arg_type|
        {
          "param" => param_label, "arg" => arg_label,
          "result" => acceptance.maybe_rests_on_unread_shape?(param_type, arg_type)
        }
      end
    end
    rows << { "predicate" => "maybe_rests_on_unread_shape?", "results" => results }
  end

  if acceptance.respond_to?(:unread_array_in?)
    results = types.map do |label, type|
      { "types" => [label], "result" => acceptance.unread_array_in?([type]) }
    end
    rows << { "predicate" => "unread_array_in?", "results" => results }
  end

  if acceptance.respond_to?(:refusing_unread_arrays)
    results = types.flat_map do |self_label, self_type|
      types.map do |other_label, other_type|
        result = acceptance.refusing_unread_arrays do
          acceptance.accepts(self_type, other_type, mode: :gradual)
        end
        { "self" => self_label, "other" => other_label, "result" => verdict(result) }
      end
    end
    rows << { "predicate" => "refusing_unread_arrays", "case" => "accepts", "results" => results }
  end

  rows
end

# ---------------------------------------------------------------------------
# Ladder table
# ---------------------------------------------------------------------------

def jsonify_ladder_value(value)
  case value
  when Array
    value.map { |item| jsonify_ladder_value(item) }
  when Hash
    value.each_with_object({}) { |(key, item), acc| acc[key.to_s] = jsonify_ladder_value(item) }
  when Symbol
    value.to_s
  when String, Integer, Float, true, false, nil
    value
  else
    if value.respond_to?(:to_h)
      value.to_h.each_with_object({}) { |(key, item), acc| acc[key.to_s] = jsonify_ladder_value(item) }
    else
      value.to_s
    end
  end
end

def ladder_entry_name(value)
  value.respond_to?(:name) ? value.name.to_s : value.to_s
end

def table_ladder
  rows = []
  if Rigor::Inference.const_defined?(:CallLadder, false)
    call_ladder = Rigor::Inference.const_get(:CallLadder, false)
    rows << { "kind" => "call_ladder", "defined" => true }
    %w[ENTRIES RUNGS EXCEPTIONS].each do |constant_name|
      defined = call_ladder.const_defined?(constant_name, false)
      rows << { "kind" => "call_ladder_const", "name" => constant_name, "defined" => defined }
      next unless defined

      call_ladder.const_get(constant_name, false).each_with_index do |item, index|
        rows << {
          "kind" => "call_ladder_row", "const" => constant_name, "index" => index,
          "value" => jsonify_ladder_value(item)
        }
      end
    end
  else
    rows << { "kind" => "call_ladder", "defined" => false }
  end

  dispatcher = Rigor::Inference::MethodDispatcher
  TIER_ARRAY_NAMES.each do |name|
    unless dispatcher.const_defined?(name, false)
      rows << { "kind" => "tier_array", "name" => name.to_s, "defined" => false }
      next
    end

    value = dispatcher.const_get(name, false)
    entries =
      case value
      when Hash
        value.to_a.each_with_index.map do |(key, item), index|
          { "index" => index, "key" => key.to_s, "entry" => ladder_entry_name(item) }
        end
      else
        value.each_with_index.map { |item, index| { "index" => index, "entry" => ladder_entry_name(item) } }
      end
    rows << { "kind" => "tier_array", "name" => name.to_s, "defined" => true, "length" => entries.size }
    entries.each { |entry| rows << entry.merge("kind" => "tier_array_entry", "array" => name.to_s) }
  end
  rows
end

# ---------------------------------------------------------------------------
# Snapshot IO / check
# ---------------------------------------------------------------------------

def serialize_rows(rows)
  rows.map { |row| JSON.generate(row) }.join("\n") + "\n"
end

def write_snapshot(path, rows)
  content = serialize_rows(rows)
  FileUtils.mkdir_p(File.dirname(path))
  File.write(path, content, encoding: "UTF-8")
  puts "wrote #{path} (#{rows.size} rows, #{content.bytesize} bytes)"
end

def check_snapshot(path, rows)
  live_lines = serialize_rows(rows).lines(chomp: true)
  unless File.file?(path)
    warn "DIFF: #{path} is missing"
    return false
  end
  expected_lines = File.read(path, encoding: "UTF-8").lines(chomp: true)
  if expected_lines == live_lines
    puts "OK: #{path} matches the live reference (#{live_lines.size} rows)"
    return true
  end

  warn "DIFF: #{path} does not match the live reference " \
       "(snapshot #{expected_lines.size} rows, live #{live_lines.size} rows)"
  max = [expected_lines.size, live_lines.size].max
  shown = 0
  max.times do |index|
    expected = expected_lines[index]
    actual = live_lines[index]
    next if expected == actual

    warn "  line #{index + 1}:"
    warn "    snapshot: #{expected.nil? ? '<missing>' : expected}"
    warn "    live:     #{actual.nil? ? '<missing>' : actual}"
    shown += 1
    break if shown >= 10
  end
  false
end

# ---------------------------------------------------------------------------
# Main
# ---------------------------------------------------------------------------

options = { check: false, snapshot: nil, detail: nil }
args = ARGV.dup
table = args.shift
abort "usage: harness/oracle_tables.rb <#{TABLES.join('|')}> [--check] [--snapshot PATH] [--detail CLASS]" if table.nil?
abort "oracle_tables: unknown table #{table.inspect} (expected #{TABLES.join(', ')})" unless TABLES.include?(table)

until args.empty?
  arg = args.shift
  case arg
  when "--check"
    options[:check] = true
  when "--snapshot"
    options[:snapshot] = args.shift or abort "oracle_tables: --snapshot needs a path"
  when "--detail"
    options[:detail] = args.shift or abort "oracle_tables: --detail needs a class name"
  else
    if arg.start_with?("--snapshot=")
      options[:snapshot] = arg.split("=", 2).last
    elsif arg.start_with?("--detail=")
      options[:detail] = arg.split("=", 2).last
    else
      abort "oracle_tables: unknown option #{arg.inspect}"
    end
  end
end
abort "oracle_tables: --detail is only valid for the definitions table" if options[:detail] && table != "definitions"

if options[:detail]
  detail_definitions(load_model_inputs, options[:detail])
  exit 0
end

rows =
  case table
  when "types" then table_types(load_model_inputs)
  when "definitions" then table_definitions(load_model_inputs)
  when "translate" then table_translate(load_model_inputs)
  when "acceptance" then table_acceptance
  when "ladder" then table_ladder
  end

snapshot_path = options[:snapshot] || File.join(SNAPSHOT_DIR, "#{table}.jsonl")
if options[:check]
  exit(check_snapshot(snapshot_path, rows) ? 0 : 1)
else
  write_snapshot(snapshot_path, rows)
end
