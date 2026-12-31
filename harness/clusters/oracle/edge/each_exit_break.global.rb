# oracle-id: edge-matrix/each_exit_break/global
# oracle-state: stale(#3794)
# oracle-dump: "a"
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def each_exit_break_global(t = true)
    $em_each_exit_break_global = "a"
    [1, 2].each do
    if t
    $em_each_exit_break_global = 2
    break
    end
    end
    dump_type($em_each_exit_break_global)
  end

end

cells = Cells.new
cells.each_exit_break_global
puts "MATRIX_DONE"
