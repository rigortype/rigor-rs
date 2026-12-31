# oracle-id: edge-matrix/each_reentry/ivar
# oracle-state: sound
# oracle-dump: "a" | 2
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def each_reentry_ivar(t = true)
    @x_each_reentry_ivar = "a"
    [1, 2].each do
    dump_type(@x_each_reentry_ivar)
    @x_each_reentry_ivar = 2
    end
  end

end

cells = Cells.new
cells.each_reentry_ivar
puts "MATRIX_DONE"
