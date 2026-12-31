# oracle-id: mut-soundness-matrix/closed-3340-dynamic-send
# oracle-state: withheld(opaque-floor)
# oracle-dumps: ["Array", "non-negative-int"]
# oracle-from: 3340
# oracle-group: closed-seam
require "rigor/testing"
include Rigor::Testing
def m(name)
  xs = ARGV + ["a"]
  return if xs.empty?
  xs.send(name)
  puts "emptied" if xs.size == 0
  dump_type(xs.dup)
  dump_type(xs.size)
end
m(:clear)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
