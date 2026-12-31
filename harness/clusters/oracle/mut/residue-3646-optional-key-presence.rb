# oracle-id: mut-soundness-matrix/residue-3646-optional-key-presence
# oracle-state: sound
# oracle-from: 3646
# oracle-group: open-issue
# oracle-project: projects/residue-3646-optional-key-presence
require "rigor/testing"
include Rigor::Testing
class Src
  def self.rec = { name: "x", age: 3 }
end
class Keeper
  def keep(h) = h
end
def run(o)
  h = Src.rec
  o.keep(h)
  puts "age" if h.key?(:age)
  puts "two" if h.size == 2
end
run(Keeper.new)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
