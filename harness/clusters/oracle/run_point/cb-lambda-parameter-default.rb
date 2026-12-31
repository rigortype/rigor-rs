# oracle-id: run-point-matrix/cb-lambda-parameter-default
# oracle-state: stale(#1240)
# oracle-dumps: ["nil"]
# oracle-from: 1240
# oracle-class: captured-binding
require "rigor/testing"
include Rigor::Testing
def probe(s)
  x = nil
  begin
    lambda { |v = (x = "s")| v }.call
    Integer(s)
  rescue ArgumentError
    dump_type(x)
  end
end
probe("q")
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
