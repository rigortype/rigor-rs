# oracle-id: edge-matrix/control_straight_line/chain
# oracle-state: withheld(untyped-attribute)
# oracle-dump: Dynamic[top]
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def control_straight_line_chain(t = true)
    o = Box.new(t ? "a" : nil)
    return unless o.r.is_a?(String)
    o.r = 2
    dump_type(o.r)
  end

end

cells = Cells.new
cells.control_straight_line_chain
puts "MATRIX_DONE"
