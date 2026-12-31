# oracle-id: run-point-matrix/cb-rebound-by-called-lambda
# oracle-state: stale(#1282)
# oracle-dumps: ["\"\""]
# oracle-from: 1282
# oracle-class: captured-binding
require "rigor/testing"
include Rigor::Testing
def probe
  cur = nil
  close = -> { cur = nil }
  cur = +""
  close.call
  dump_type(cur)
end
probe
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
