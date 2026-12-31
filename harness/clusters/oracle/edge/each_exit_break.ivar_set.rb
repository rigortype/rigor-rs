# oracle-id: edge-matrix/each_exit_break/ivar_set
# oracle-state: sound
# oracle-dump: "a" | 2
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def each_exit_break_ivar_set(t = true)
    @y_each_exit_break_ivar_set = "a"
    [1, 2].each do
    if t
    instance_variable_set(:@y_each_exit_break_ivar_set, 2)
    break
    end
    end
    dump_type(@y_each_exit_break_ivar_set)
  end

end

cells = Cells.new
cells.each_exit_break_ivar_set
puts "MATRIX_DONE"
