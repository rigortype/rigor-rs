# oracle-id: mut-soundness-matrix/open-2401-foreign-class-eval
# oracle-state: withheld(mutable-value-floor)
# oracle-dumps: ["Dynamic[Array]"]
# oracle-from: 2401
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
class R
  def self.poke(acc) = (acc[0] = "x")
end
acc = [7]
[1].each { R.class_eval { poke(acc) } }
puts acc[0].upcase
dump_type(acc.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
