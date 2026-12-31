# oracle-id: edge-matrix/after_rescue_returning_body/slot
# oracle-state: withheld(clause-entry-floor)
# oracle-dump: Dynamic[top]
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def after_rescue_returning_body_slot(t = true)
    h = {}
    h[:k] ||= "a"
    begin
    h[:k] = 2
    Integer('x')
    return
    rescue ArgumentError
    end
    dump_type(h[:k])
  end

end

cells = Cells.new
cells.after_rescue_returning_body_slot
puts "MATRIX_DONE"
