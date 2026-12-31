# oracle-id: mut-soundness-matrix/residue-3646-remove-key-keys
# oracle-state: stale(#3646)
# oracle-fires: flow.always-truthy-condition@8
# oracle-from: 3646
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
class Remover
  def strip(h) = h.delete(:name)
end
def run(o)
  h = { name: "x" }
  o.strip(h)
  ks = h.keys
  puts "none" if ks.size == 0
end
run(Remover.new)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
