# oracle-id: mut-soundness-matrix/open-2640-zip-result
# oracle-state: stale(#2640)
# oracle-fires: flow.always-truthy-condition@4
# oracle-from: 2640
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
def run_it(h) = [1].zip([h]).each { |_, e| e[:format] = "json" }
options = { format: "text" }
run_it(options)
puts "json" if options[:format] == "json"
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
