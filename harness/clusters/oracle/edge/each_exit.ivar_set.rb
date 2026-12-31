# oracle-id: edge-matrix/each_exit/ivar_set
# oracle-state: sound
# oracle-dump: "a" | 2
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def each_exit_ivar_set(t = true)
    @y_each_exit_ivar_set = "a"
    [1, 2].each do
    instance_variable_set(:@y_each_exit_ivar_set, 2)
    end
    dump_type(@y_each_exit_ivar_set)
  end

end

cells = Cells.new
cells.each_exit_ivar_set
puts "MATRIX_DONE"
