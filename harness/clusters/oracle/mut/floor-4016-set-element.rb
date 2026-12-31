# oracle-id: mut-soundness-matrix/floor-4016-set-element
# oracle-state: sound
# oracle-dumps: ["Integer"]
# oracle-from: 4016
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
require "set"
class Rewriter
  def record(set) = set.map!(&:to_s)
end
def run(o)
  s = Set[1, 2]
  o.record(s)
  s.each { |v| puts v.succ.upcase }
  dump_type(s.size)
end
run(Rewriter.new)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
