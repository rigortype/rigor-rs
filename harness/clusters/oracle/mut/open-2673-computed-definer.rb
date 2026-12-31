# oracle-id: mut-soundness-matrix/open-2673-computed-definer
# oracle-state: withheld(mutable-value-floor)
# oracle-dumps: ["{ k: Dynamic[top] }"]
# oracle-from: 2673
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
class B
  [:zop].each { |n| define_method(n) { |h| h[:k] = 1 } }
end
acc = { k: nil }
B.new.zop(acc)
puts "set" if acc[:k]
dump_type(acc.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
