# oracle-id: edge-matrix/retry/ivar_set
# oracle-state: sound
# oracle-dump: Integer | String
require "rigor/testing"
include Rigor::Testing

class Box
  attr_accessor :r

  def initialize(r) = @r = r
end

class Cells
  def retry_ivar_set(t = true)
    @y_retry_ivar_set = "a"
    n = 0
    begin
    dump_type(@y_retry_ivar_set)
    instance_variable_set(:@y_retry_ivar_set, 2)
    n += 1
    raise ArgumentError if n < 2
    rescue ArgumentError
    retry
    end
  end

end

cells = Cells.new
cells.retry_ivar_set
puts "MATRIX_DONE"
