# oracle-id: mut-soundness-matrix/rt-f1-guard-lambda
# oracle-state: withheld(escaping-closure-floor)
# oracle-dumps: ["Array[Dynamic[top] | String]", "non-negative-int"]
# oracle-from: red-team, 3340
# oracle-group: red-team
require "rigor/testing"
include Rigor::Testing
def m
  xs = ARGV + ["a"]
  f = -> { xs.clear }
  return if xs.empty?
  f.call
  puts "emptied" if xs.size == 0
  dump_type(xs.dup)
  dump_type(xs.size)
end
m
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
