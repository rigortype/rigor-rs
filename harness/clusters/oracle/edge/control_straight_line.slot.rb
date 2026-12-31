# oracle-id: edge-matrix/control_straight_line/slot
# oracle-state: withheld(unknown-store-floor)
# oracle-dump: Dynamic[top] | Integer | String
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def control_straight_line_slot(t = true)
    h = {}
    h[:k] ||= "a"
    h[:k] = 2
    dump_type(h[:k])
  end

end

cells = Cells.new
cells.control_straight_line_slot
puts "MATRIX_DONE"
