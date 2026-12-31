# oracle-id: run-point-matrix/lc-sole-later-closure-empties
# oracle-state: sound
# oracle-dumps: ["non-negative-int"]
# oracle-from: 3779
# oracle-class: local-content
require "rigor/testing"
include Rigor::Testing
def probe(n)
  xs = Array.new(n, 0)
  f = -> { xs.clear }
  return :was_empty if xs.empty?
  f.call
  dump_type(xs.size)
end
probe(2)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
