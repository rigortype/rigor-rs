# oracle-id: mut-soundness-matrix/open-2642-set-adder-alias
# oracle-state: stale(#2642)
# oracle-fires: flow.always-truthy-condition@8
# oracle-from: 2642
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
require "set"
def grow(set)
  s = set
  s.add(2)
end
t = Set[1]
grow(t)
puts "two" if t.include?(2)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
