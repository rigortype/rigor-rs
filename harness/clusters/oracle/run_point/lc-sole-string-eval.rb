# oracle-id: run-point-matrix/lc-sole-string-eval
# oracle-state: sound
# oracle-dumps: ["Integer"]
# oracle-from: 3779
# oracle-class: local-content
require "rigor/testing"
include Rigor::Testing
def probe
  xs = [1]
  eval("xs.clear")
  dump_type(xs.size)
end
probe
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
