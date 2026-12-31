# oracle-id: edge-matrix/ensure_raised_before_write/global
# oracle-state: stale(#3106)
# oracle-dump: 2
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def ensure_raised_before_write_global(t = true)
    $em_ensure_raised_before_write_global = "a"
    begin
    begin
    Integer('x')
    $em_ensure_raised_before_write_global = 2
    ensure
    dump_type($em_ensure_raised_before_write_global)
    end
    rescue ArgumentError
    end
  end

end

cells = Cells.new
cells.ensure_raised_before_write_global
puts "MATRIX_DONE"
