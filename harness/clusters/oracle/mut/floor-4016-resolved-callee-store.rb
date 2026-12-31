# oracle-id: mut-soundness-matrix/floor-4016-resolved-callee-store
# oracle-state: withheld(callee-write-census)
# oracle-dumps: ["Array"]
# oracle-from: 4016
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
class Poke
  def poke(acc) = 2.times { |i| acc[i] = "x" }
end
def run
  a = [1, 2]
  Poke.new.poke(a)
  puts a.first.succ.upcase
  dump_type(a.dup)
end
run
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
