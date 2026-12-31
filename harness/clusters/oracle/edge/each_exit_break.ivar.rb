# oracle-id: edge-matrix/each_exit_break/ivar
# oracle-state: sound
# oracle-dump: "a" | 2
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def each_exit_break_ivar(t = true)
    @x_each_exit_break_ivar = "a"
    [1, 2].each do
    if t
    @x_each_exit_break_ivar = 2
    break
    end
    end
    dump_type(@x_each_exit_break_ivar)
  end

end

cells = Cells.new
cells.each_exit_break_ivar
puts "MATRIX_DONE"
