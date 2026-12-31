# oracle-id: mut-soundness-matrix/residue-3646-add-key-derived-keys
# oracle-state: stale(#3646)
# oracle-fires: flow.always-truthy-condition@8
# oracle-from: 3646
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
class Adder
  def add(h) = h[:added] = true
end
def run(o)
  h = { name: "x" }
  o.add(h)
  ks = h.keys
  puts "two" if ks.size == 2
end
run(Adder.new)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
