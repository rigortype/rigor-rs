# oracle-id: mut-soundness-matrix/rt-k4-class-constant-path
# oracle-state: withheld(unknown-store-floor)
# oracle-dumps: ["Dynamic[Array]"]
# oracle-from: red-team
# oracle-group: red-team
require "rigor/testing"
include Rigor::Testing
class Cat
  ITEMS = ["a"]
  def check = (puts "one" if self.class::ITEMS.size == 1)
end
Cat::ITEMS << "b"
Cat.new.check
dump_type(Cat::ITEMS.dup)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
