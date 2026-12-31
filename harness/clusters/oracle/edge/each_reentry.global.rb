# oracle-id: edge-matrix/each_reentry/global
# oracle-state: stale(#3789)
# oracle-dump: "a"
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def each_reentry_global(t = true)
    $em_each_reentry_global = "a"
    [1, 2].each do
    dump_type($em_each_reentry_global)
    $em_each_reentry_global = 2
    end
  end

end

cells = Cells.new
cells.each_reentry_global
puts "MATRIX_DONE"
