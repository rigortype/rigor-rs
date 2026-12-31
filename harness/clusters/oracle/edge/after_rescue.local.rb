# oracle-id: edge-matrix/after_rescue/local
# oracle-state: withheld(clause-entry-floor)
# oracle-dump: 2 | Dynamic[top]
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def after_rescue_local(t = true)
    x = "a"
    begin
    x = 2
    Integer('x')
    rescue ArgumentError
    end
    dump_type(x)
  end

end

cells = Cells.new
cells.after_rescue_local
puts "MATRIX_DONE"
