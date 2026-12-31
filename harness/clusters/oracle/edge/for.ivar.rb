# oracle-id: edge-matrix/for/ivar
# oracle-state: stale(#3343)
# oracle-dump: "a"
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def for_ivar(t = true)
    @x_for_ivar = "a"
    for _i in [1, 2]
    dump_type(@x_for_ivar)
    @x_for_ivar = 2
    end
  end

end

cells = Cells.new
cells.for_ivar
puts "MATRIX_DONE"
