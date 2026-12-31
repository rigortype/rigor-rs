# oracle-id: edge-matrix/ensure_raised_before_write/cvar
# oracle-state: stale(#3106)
# oracle-dump: 2
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def ensure_raised_before_write_cvar(t = true)
    @@x_ensure_raised_before_write_cvar = "a"
    begin
    begin
    Integer('x')
    @@x_ensure_raised_before_write_cvar = 2
    ensure
    dump_type(@@x_ensure_raised_before_write_cvar)
    end
    rescue ArgumentError
    end
  end

end

cells = Cells.new
cells.ensure_raised_before_write_cvar
puts "MATRIX_DONE"
