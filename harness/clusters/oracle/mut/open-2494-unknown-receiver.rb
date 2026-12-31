# oracle-id: mut-soundness-matrix/open-2494-unknown-receiver
# oracle-state: sound
# oracle-dumps: ["String"]
# oracle-from: 2494
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
class Filler
  def fill(s) = s << "x"
end
def run(o)
  a = +""
  o.fill(a)
  puts "filled" if a.length > 0
  dump_type(a.dup)
end
run(Filler.new)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
