# oracle-id: edge-matrix/while_exit_break/chain
# oracle-state: withheld(untyped-attribute)
# oracle-dump: Dynamic[top]
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def while_exit_break_chain(t = true)
    o = Box.new(t ? "a" : nil)
    return unless o.r.is_a?(String)
    while t
    o.r = 2
    break
    end
    dump_type(o.r)
  end

end

cells = Cells.new
cells.while_exit_break_chain
puts "MATRIX_DONE"
