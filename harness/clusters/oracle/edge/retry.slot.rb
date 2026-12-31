# oracle-id: edge-matrix/retry/slot
# oracle-state: withheld(unknown-store-floor)
# oracle-dump: Dynamic[top] | Integer | String
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def retry_slot(t = true)
    h = {}
    h[:k] ||= "a"
    n = 0
    begin
    dump_type(h[:k])
    h[:k] = 2
    n += 1
    raise ArgumentError if n < 2
    rescue ArgumentError
    retry
    end
  end

end

cells = Cells.new
cells.retry_slot
puts "MATRIX_DONE"
