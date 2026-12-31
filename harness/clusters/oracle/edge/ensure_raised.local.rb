# oracle-id: edge-matrix/ensure_raised/local
# oracle-state: withheld(clause-entry-floor)
# oracle-dump: Dynamic[top]
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def ensure_raised_local(t = true)
    x = "a"
    begin
    begin
    x = 2
    Integer('x')
    ensure
    dump_type(x)
    end
    rescue ArgumentError
    end
  end

end

cells = Cells.new
cells.ensure_raised_local
puts "MATRIX_DONE"
