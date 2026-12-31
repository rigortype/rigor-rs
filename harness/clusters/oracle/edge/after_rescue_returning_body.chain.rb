# oracle-id: edge-matrix/after_rescue_returning_body/chain
# oracle-state: withheld(untyped-attribute)
# oracle-dump: Dynamic[top]
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def after_rescue_returning_body_chain(t = true)
    o = Box.new(t ? "a" : nil)
    return unless o.r.is_a?(String)
    begin
    o.r = 2
    Integer('x')
    return
    rescue ArgumentError
    end
    dump_type(o.r)
  end

end

cells = Cells.new
cells.after_rescue_returning_body_chain
puts "MATRIX_DONE"
