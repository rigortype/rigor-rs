# oracle-id: edge-matrix/ensure_raised/slot
# oracle-state: withheld(unknown-store-floor)
# oracle-dump: Dynamic[top] | Integer | String
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def ensure_raised_slot(t = true)
    h = {}
    h[:k] ||= "a"
    begin
    begin
    h[:k] = 2
    Integer('x')
    ensure
    dump_type(h[:k])
    end
    rescue ArgumentError
    end
  end

end

cells = Cells.new
cells.ensure_raised_slot
puts "MATRIX_DONE"
