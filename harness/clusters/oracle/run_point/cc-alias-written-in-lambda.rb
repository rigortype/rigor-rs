# oracle-id: run-point-matrix/cc-alias-written-in-lambda
# oracle-state: withheld(escaping-closure-floor)
# oracle-dumps: ["Array[Dynamic[top] | String]"]
# oracle-from: 3779
# oracle-class: captured-content
require "rigor/testing"
include Rigor::Testing
def probe
  a = ["x"]
  f = -> { b = a; b << :s }
  f.()
  dump_type(a.dup)
end
probe
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
