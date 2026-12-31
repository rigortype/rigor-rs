# oracle-id: mut-soundness-matrix/closed-2621-instance-eval
# oracle-state: sound
# oracle-dumps: ["Array[Integer?]"]
# oracle-from: 2608, 2621
# oracle-group: closed-seam
require "rigor/testing"
include Rigor::Testing
def m
  a = [1, nil]
  a.compact!
  a.instance_eval { push(nil) }
  puts "nil" if a.last.nil?
  dump_type(a.dup)
end
m
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
