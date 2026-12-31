# oracle-id: edge-matrix/begin_end_while/ivar
# oracle-state: sound
# oracle-dump: "a" | 2
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def begin_end_while_ivar(t = true)
    @x_begin_end_while_ivar = "a"
    i = 0
    begin
    dump_type(@x_begin_end_while_ivar)
    @x_begin_end_while_ivar = 2
    i += 1
    end while i < 2
  end

end

cells = Cells.new
cells.begin_end_while_ivar
puts "MATRIX_DONE"
