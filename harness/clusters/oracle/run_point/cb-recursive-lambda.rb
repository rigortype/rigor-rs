# oracle-id: run-point-matrix/cb-recursive-lambda
# oracle-state: sound
# oracle-from: 3779
# oracle-class: captured-binding
require "rigor/testing"
include Rigor::Testing
def probe(n)
  fib = lambda do |k|
    k < 2 ? k : fib.(k - 1) + fib.(k - 2)
  end
  fib.(n)
end
p probe(5)
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
