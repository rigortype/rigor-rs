# oracle-id: edge-matrix/for/global
# oracle-state: stale(#3343)
# oracle-dump: "a"
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def for_global(t = true)
    $em_for_global = "a"
    for _i in [1, 2]
    dump_type($em_for_global)
    $em_for_global = 2
    end
  end

end

cells = Cells.new
cells.for_global
puts "MATRIX_DONE"
