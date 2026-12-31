# oracle-id: edge-matrix/until/global
# oracle-state: stale(#1464)
# oracle-dump: "a"
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def until_global(t = true)
    $em_until_global = "a"
    i = 0
    until i > 1
    dump_type($em_until_global)
    $em_until_global = 2
    i += 1
    end
  end

end

cells = Cells.new
cells.until_global
puts "MATRIX_DONE"
