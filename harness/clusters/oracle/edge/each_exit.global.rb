# oracle-id: edge-matrix/each_exit/global
# oracle-state: stale(#3794)
# oracle-dump: "a"
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def each_exit_global(t = true)
    $em_each_exit_global = "a"
    [1, 2].each do
    $em_each_exit_global = 2
    end
    dump_type($em_each_exit_global)
  end

end

cells = Cells.new
cells.each_exit_global
puts "MATRIX_DONE"
