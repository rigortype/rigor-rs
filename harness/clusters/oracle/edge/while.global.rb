# oracle-id: edge-matrix/while/global
# oracle-state: stale(#1464)
# oracle-dump: "a"
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def while_global(t = true)
    $em_while_global = "a"
    i = 0
    while i < 2
    dump_type($em_while_global)
    $em_while_global = 2
    i += 1
    end
  end

end

cells = Cells.new
cells.while_global
puts "MATRIX_DONE"
