# oracle-id: mut-soundness-matrix/open-2499-memoised-reader
# oracle-state: withheld(slot-census)
# oracle-dumps: ["Array | Array[String] | NilClass"]
# oracle-from: 2499
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
class Names
  def initialize = (@names = ["a"])
  def names = (@names ||= [])
  def check = (puts "one" if @names.size == 1)
def probe = dump_type(@names.dup)
end
n = Names.new
n.names << "b"
n.check
n.probe
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
