# oracle-id: run-point-matrix/cc-proc-size
# oracle-state: sound
# oracle-dumps: ["non-negative-int"]
# oracle-from: 3751
# oracle-class: captured-content
require "rigor/testing"
include Rigor::Testing
def probe
  xs = [:a]
  f = proc { next :empty if xs.size == 0; xs.pop }
  _r = [f.call, f.call]
  dump_type(xs.size)
end
probe
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
