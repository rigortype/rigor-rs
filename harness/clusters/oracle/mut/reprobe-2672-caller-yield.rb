# oracle-id: mut-soundness-matrix/reprobe-2672-caller-yield
# oracle-state: withheld(opaque-floor)
# oracle-dumps: ["Hash"]
# oracle-from: 2672
# oracle-group: reprobe
require "rigor/testing"
include Rigor::Testing
def build
  options = { format: "text" }
  yield options
  puts "json" if options[:format] == "json"
  dump_type(options.dup)
end
build { |o| o[:format] = "json" }
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
