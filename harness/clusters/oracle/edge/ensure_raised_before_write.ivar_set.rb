# oracle-id: edge-matrix/ensure_raised_before_write/ivar_set
# oracle-state: stale(#3106)
# oracle-dump: 2
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def ensure_raised_before_write_ivar_set(t = true)
    @y_ensure_raised_before_write_ivar_set = "a"
    begin
    begin
    Integer('x')
    instance_variable_set(:@y_ensure_raised_before_write_ivar_set, 2)
    ensure
    dump_type(@y_ensure_raised_before_write_ivar_set)
    end
    rescue ArgumentError
    end
  end

end

cells = Cells.new
cells.ensure_raised_before_write_ivar_set
puts "MATRIX_DONE"
