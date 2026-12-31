# oracle-id: mut-soundness-matrix/open-2612-post-parameter
# oracle-state: stale(#2612)
# oracle-fires: flow.always-truthy-condition@4
# oracle-from: 2612
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
def add(_p, *_r, o) = (o[:format] = "json")
options = { format: "text" }
add(:parser, options)
puts "json" if options[:format] == "json"
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
