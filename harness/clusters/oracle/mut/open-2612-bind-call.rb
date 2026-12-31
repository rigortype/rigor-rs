# oracle-id: mut-soundness-matrix/open-2612-bind-call
# oracle-state: withheld(mutable-value-floor)
# oracle-dumps: ["{ format: Dynamic[top] }"]
# oracle-from: 2612
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
options = { format: "text" }
Hash.instance_method(:store).bind_call(options, :format, "json")
puts "json" if options[:format] == "json"
dump_type(options.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
