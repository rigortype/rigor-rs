# oracle-id: mut-soundness-matrix/open-601-sink
# oracle-state: withheld(mutable-value-floor)
# oracle-dumps: ["Dynamic[Array]"]
# oracle-from: 601
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
def sink2(x) = x.push("a")
def run(o)
  arr = [5]
  o.sink2(arr)
  puts arr.last.upcase
  dump_type(arr.dup)
end
run(Object.new.tap { |o| def o.sink2(x) = x.push("a") })
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
