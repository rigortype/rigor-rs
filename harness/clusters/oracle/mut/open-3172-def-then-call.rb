# oracle-id: mut-soundness-matrix/open-3172-def-then-call
# oracle-state: stale(#3172)
# oracle-fires: flow.always-truthy-condition@8
# oracle-from: 3172
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
class C4
  @@a = [0]
  def self.setup
    def self.h = (@@a << 1)
    h
  end
  setup
  puts "a" if @@a.last == 1
end
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
