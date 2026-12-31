# oracle-id: edge-matrix/each_exit/ivar
# oracle-state: sound
# oracle-dump: "a" | 2
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def each_exit_ivar(t = true)
    @x_each_exit_ivar = "a"
    [1, 2].each do
    @x_each_exit_ivar = 2
    end
    dump_type(@x_each_exit_ivar)
  end

end

cells = Cells.new
cells.each_exit_ivar
puts "MATRIX_DONE"
