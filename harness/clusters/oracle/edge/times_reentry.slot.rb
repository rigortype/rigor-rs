# oracle-id: edge-matrix/times_reentry/slot
# oracle-state: withheld(unknown-store-floor)
# oracle-dump: Dynamic[top] | String
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def times_reentry_slot(t = true)
    h = {}
    h[:k] ||= "a"
    2.times do
    dump_type(h[:k])
    h[:k] = 2
    end
  end

end

cells = Cells.new
cells.times_reentry_slot
puts "MATRIX_DONE"
