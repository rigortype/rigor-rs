# oracle-id: edge-matrix/ensure_raised/ivar
# oracle-state: withheld(clause-entry-floor)
# oracle-dump: Dynamic[top]
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def ensure_raised_ivar(t = true)
    @x_ensure_raised_ivar = "a"
    begin
    begin
    @x_ensure_raised_ivar = 2
    Integer('x')
    ensure
    dump_type(@x_ensure_raised_ivar)
    end
    rescue ArgumentError
    end
  end

end

cells = Cells.new
cells.ensure_raised_ivar
puts "MATRIX_DONE"
