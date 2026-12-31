# oracle-id: edge-matrix/for/local
# oracle-state: stale(#3343)
# oracle-dump: "a"
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def for_local(t = true)
    x = "a"
    for _i in [1, 2]
    dump_type(x)
    x = 2
    end
  end

end

cells = Cells.new
cells.for_local
puts "MATRIX_DONE"
