# oracle-id: mut-soundness-matrix/open-2609-method-missing-callee
# oracle-state: withheld(mutable-value-floor)
# oracle-dumps: ["{ format: Dynamic[top] }"]
# oracle-from: 2609
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
class Helper2
  def method_missing(_name, _p, o) = (o[:format] = "json")
  def respond_to_missing?(*) = true
end
def run(h)
  options = { format: "text" }
  h.c(:parser, options)
  puts "json" if options[:format] == "json"
  dump_type(options.dup)
end
run(Helper2.new)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
