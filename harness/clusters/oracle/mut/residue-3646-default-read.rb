# oracle-id: mut-soundness-matrix/residue-3646-default-read
# oracle-state: stale(#3646)
# oracle-fires: call.undefined-method@7
# oracle-from: 3646
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
class Defaulter
  def reconfigure(h) = h.default = ""
end
def run(o)
  h = { "name" => "x" }
  o.reconfigure(h)
  puts h["other"].upcase
end
run(Defaulter.new)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
