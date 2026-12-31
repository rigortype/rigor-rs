# oracle-id: edge-matrix/begin_end_while/ivar_set
# oracle-state: sound
# oracle-dump: "a" | 2
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def begin_end_while_ivar_set(t = true)
    @y_begin_end_while_ivar_set = "a"
    i = 0
    begin
    dump_type(@y_begin_end_while_ivar_set)
    instance_variable_set(:@y_begin_end_while_ivar_set, 2)
    i += 1
    end while i < 2
  end

end

cells = Cells.new
cells.begin_end_while_ivar_set
puts "MATRIX_DONE"
