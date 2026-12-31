# oracle-id: mut-soundness-matrix/open-2401-define-method-block
# oracle-state: stale(#2401)
# oracle-fires: call.undefined-method@7
# oracle-from: 2401
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
class R2
  def self.poke(acc) = (acc[0] = "x")
  def run
    acc = [7]
    [1].each { self.class.define_method(:zz) { self.class.poke(acc) } }
    zz
    puts acc[0].upcase
  end
end
R2.new.run
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
