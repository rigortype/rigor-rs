# oracle-id: mut-soundness-matrix/open-2639-reduce-symbol
# oracle-state: stale(#2639)
# oracle-fires: flow.always-truthy-condition@4
# oracle-from: 2639
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
def run_it(list) = list.reduce(:merge!)
opts = { a: 1 }
run_it([opts, { b: 2 }])
puts "merged" if opts[:b]
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
