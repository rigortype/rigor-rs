# oracle-id: edge-matrix/begin_end_while/global
# oracle-state: stale(#1464)
# oracle-dump: "a"
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def begin_end_while_global(t = true)
    $em_begin_end_while_global = "a"
    i = 0
    begin
    dump_type($em_begin_end_while_global)
    $em_begin_end_while_global = 2
    i += 1
    end while i < 2
  end

end

cells = Cells.new
cells.begin_end_while_global
puts "MATRIX_DONE"
