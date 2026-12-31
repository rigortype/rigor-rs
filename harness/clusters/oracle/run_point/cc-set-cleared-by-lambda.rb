# oracle-id: run-point-matrix/cc-set-cleared-by-lambda
# oracle-state: sound
# oracle-dumps: ["non-negative-int"]
# oracle-from: 3779
# oracle-class: captured-content
require "rigor/testing"
include Rigor::Testing
require "set"
def probe
  s = Set[1, 2]
  f = -> { s.clear }
  f.call
  dump_type(s.size)
end
probe
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
