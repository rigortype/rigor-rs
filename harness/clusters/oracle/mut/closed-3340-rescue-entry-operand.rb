# oracle-id: mut-soundness-matrix/closed-3340-rescue-entry-operand
# oracle-state: withheld(unknown-store-floor)
# oracle-dumps: ["Array", "non-negative-int"]
# oracle-from: 3340, 1257
# oracle-group: closed-seam
require "rigor/testing"
include Rigor::Testing
def wipe(a) = a.clear
def work(_a) = raise("x")
def m
  xs = ARGV + ["a"]
  return if xs.empty?
  begin
    work(wipe(xs))
  rescue StandardError
    puts "emptied" if xs.size == 0
    dump_type(xs.dup)
    dump_type(xs.size)
  end
end
m
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
