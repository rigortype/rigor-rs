# oracle-id: mut-soundness-matrix/rt-k1-attr-reader
# oracle-state: stale(#2499)
# oracle-fires: flow.always-truthy-condition@4
# oracle-from: red-team
# oracle-group: red-team
require "rigor/testing"
include Rigor::Testing
class Tagged
  attr_reader :tags
  def initialize = (@tags = ["a"])
  def check = (puts "one" if @tags.size == 1)
end
t = Tagged.new
t.tags << "b"
t.check
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
