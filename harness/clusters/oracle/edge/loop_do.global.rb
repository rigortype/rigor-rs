# oracle-id: edge-matrix/loop_do/global
# oracle-state: stale(#3789)
# oracle-dump: "a"
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def loop_do_global(t = true)
    $em_loop_do_global = "a"
    i = 0
    loop do
    dump_type($em_loop_do_global)
    $em_loop_do_global = 2
    i += 1
    break if i > 1
    end
  end

end

cells = Cells.new
cells.loop_do_global
puts "MATRIX_DONE"
