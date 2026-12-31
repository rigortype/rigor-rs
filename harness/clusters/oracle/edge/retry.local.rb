# oracle-id: edge-matrix/retry/local
# oracle-state: sound
# oracle-dump: Integer | String
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def retry_local(t = true)
    x = "a"
    n = 0
    begin
    dump_type(x)
    x = 2
    n += 1
    raise ArgumentError if n < 2
    rescue ArgumentError
    retry
    end
  end

end

cells = Cells.new
cells.retry_local
puts "MATRIX_DONE"
