# oracle-id: edge-matrix/while/ivar
# oracle-state: sound
# oracle-dump: "a" | 2
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def while_ivar(t = true)
    @x_while_ivar = "a"
    i = 0
    while i < 2
    dump_type(@x_while_ivar)
    @x_while_ivar = 2
    i += 1
    end
  end

end

cells = Cells.new
cells.while_ivar
puts "MATRIX_DONE"
