# oracle-id: mut-soundness-matrix/closed-3340-define-method
# oracle-state: withheld(escaping-closure-floor)
# oracle-dumps: ["Array[Dynamic[top] | String]", "non-negative-int"]
# oracle-from: 3340
# oracle-group: closed-seam
require "rigor/testing"
include Rigor::Testing
class Drainer
  def run
    xs = ARGV + ["a"]
    self.class.define_method(:drain) { xs.clear }
    return if xs.empty?
    drain
    puts "emptied" if xs.size == 0
    dump_type(xs.dup)
    dump_type(xs.size)
  end
end
Drainer.new.run
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
