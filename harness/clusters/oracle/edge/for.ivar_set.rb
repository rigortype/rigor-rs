# oracle-id: edge-matrix/for/ivar_set
# oracle-state: stale(#3343)
# oracle-dump: "a"
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def for_ivar_set(t = true)
    @y_for_ivar_set = "a"
    for _i in [1, 2]
    dump_type(@y_for_ivar_set)
    instance_variable_set(:@y_for_ivar_set, 2)
    end
  end

end

cells = Cells.new
cells.for_ivar_set
puts "MATRIX_DONE"
