# oracle-id: edge-matrix/while/slot_op
# oracle-state: withheld(unknown-store-floor)
# oracle-dump: Dynamic[top] | String
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def while_slot_op(t = true)
    g = {}
    g[:k] ||= "a"
    i = 0
    while i < 2
    dump_type(g[:k])
    g[:k] += 'b'
    i += 1
    end
  end

end

cells = Cells.new
cells.while_slot_op
puts "MATRIX_DONE"
