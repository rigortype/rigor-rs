# oracle-id: mut-soundness-matrix/floor-4016-nil-member-argument
# oracle-state: withheld(mutable-value-floor)
# oracle-dumps: ["Dynamic[Array]"]
# oracle-from: 4016
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
class Compactor
  def record(list) = list.compact!
end
def run(o)
  a = [nil, 2]
  o.record(a)
  puts 1.fdiv(a.first)
  dump_type(a.dup)
end
run(Compactor.new)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
