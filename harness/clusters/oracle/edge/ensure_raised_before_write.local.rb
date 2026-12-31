# oracle-id: edge-matrix/ensure_raised_before_write/local
# oracle-state: withheld(clause-entry-floor)
# oracle-dump: Dynamic[top]
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def ensure_raised_before_write_local(t = true)
    x = "a"
    begin
    begin
    Integer('x')
    x = 2
    ensure
    dump_type(x)
    end
    rescue ArgumentError
    end
  end

end

cells = Cells.new
cells.ensure_raised_before_write_local
puts "MATRIX_DONE"
