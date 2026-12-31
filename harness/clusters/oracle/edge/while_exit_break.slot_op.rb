# oracle-id: edge-matrix/while_exit_break/slot_op
# oracle-state: withheld(unknown-store-floor)
# oracle-dump: Dynamic[top] | String
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def while_exit_break_slot_op(t = true)
    g = {}
    g[:k] ||= "a"
    while t
    g[:k] += 'b'
    break
    end
    dump_type(g[:k])
  end

end

cells = Cells.new
cells.while_exit_break_slot_op
puts "MATRIX_DONE"
