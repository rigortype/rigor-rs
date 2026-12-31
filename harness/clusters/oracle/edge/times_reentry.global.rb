# oracle-id: edge-matrix/times_reentry/global
# oracle-state: stale(#3789)
# oracle-dump: "a"
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def times_reentry_global(t = true)
    $em_times_reentry_global = "a"
    2.times do
    dump_type($em_times_reentry_global)
    $em_times_reentry_global = 2
    end
  end

end

cells = Cells.new
cells.times_reentry_global
puts "MATRIX_DONE"
