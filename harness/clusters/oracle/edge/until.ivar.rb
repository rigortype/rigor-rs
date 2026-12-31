# oracle-id: edge-matrix/until/ivar
# oracle-state: sound
# oracle-dump: "a" | 2
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def until_ivar(t = true)
    @x_until_ivar = "a"
    i = 0
    until i > 1
    dump_type(@x_until_ivar)
    @x_until_ivar = 2
    i += 1
    end
  end

end

cells = Cells.new
cells.until_ivar
puts "MATRIX_DONE"
