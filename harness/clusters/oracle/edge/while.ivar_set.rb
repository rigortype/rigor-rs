# oracle-id: edge-matrix/while/ivar_set
# oracle-state: sound
# oracle-dump: "a" | 2
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def while_ivar_set(t = true)
    @y_while_ivar_set = "a"
    i = 0
    while i < 2
    dump_type(@y_while_ivar_set)
    instance_variable_set(:@y_while_ivar_set, 2)
    i += 1
    end
  end

end

cells = Cells.new
cells.while_ivar_set
puts "MATRIX_DONE"
