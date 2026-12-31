# oracle-id: mut-soundness-matrix/closed-2621-lambda
# oracle-state: withheld(escaping-closure-floor)
# oracle-dumps: ["Array"]
# oracle-from: 2608, 2621
# oracle-group: closed-seam
require "rigor/testing"
include Rigor::Testing
def m
  a = [1, nil]
  f = -> { a << nil }
  a.compact!
  f.call
  puts "nil" if a.last.nil?
  dump_type(a.dup)
end
m
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
