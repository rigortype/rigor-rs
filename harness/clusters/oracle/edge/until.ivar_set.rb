# oracle-id: edge-matrix/until/ivar_set
# oracle-state: sound
# oracle-dump: "a" | 2
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def until_ivar_set(t = true)
    @y_until_ivar_set = "a"
    i = 0
    until i > 1
    dump_type(@y_until_ivar_set)
    instance_variable_set(:@y_until_ivar_set, 2)
    i += 1
    end
  end

end

cells = Cells.new
cells.until_ivar_set
puts "MATRIX_DONE"
