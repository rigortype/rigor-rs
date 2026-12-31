# oracle-id: mut-soundness-matrix/closed-3340-rescue-entry
# oracle-state: withheld(clause-entry-floor)
# oracle-dumps: ["Dynamic[top]", "Dynamic[top]"]
# oracle-from: 3340
# oracle-group: closed-seam
require "rigor/testing"
include Rigor::Testing
def m
  xs = ARGV + ["a"]
  return if xs.empty?
  begin
    xs.clear
    raise "x"
  rescue StandardError
    puts "emptied" if xs.size == 0
    dump_type(xs.dup)
    dump_type(xs.size)
  end
end
m
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
