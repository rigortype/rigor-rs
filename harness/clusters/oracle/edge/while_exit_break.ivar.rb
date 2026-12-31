# oracle-id: edge-matrix/while_exit_break/ivar
# oracle-state: sound
# oracle-dump: "a" | 2
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def while_exit_break_ivar(t = true)
    @x_while_exit_break_ivar = "a"
    while t
    @x_while_exit_break_ivar = 2
    break
    end
    dump_type(@x_while_exit_break_ivar)
  end

end

cells = Cells.new
cells.while_exit_break_ivar
puts "MATRIX_DONE"
