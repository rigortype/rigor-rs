# oracle-id: mut-soundness-matrix/open-2675-callee-lambda-self-call
# oracle-state: stale(#2675)
# oracle-fires: flow.always-truthy-condition@5
# oracle-from: 2675
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
def poke(h) = (h[:format] = "json")
def run(h) = (l = -> { poke(h) }; l.call)
options = { format: "text" }
run(options)
puts "json" if options[:format] == "json"
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
