# oracle-id: mut-soundness-matrix/open-1311-chunk-deferred
# oracle-state: withheld(escaping-closure-floor)
# oracle-dumps: ["Dynamic[top]"]
# oracle-from: 1311
# oracle-group: open-issue
require "rigor/testing"
include Rigor::Testing
def array_chunk_hit?
  armed = false
  hit = false
  chunks = %w[a b c].chunk { |_l| hit = armed }
  armed = true
  chunks.to_a
  answer = hit ? :yes : :no
  dump_type(hit)
  answer
end
p array_chunk_hit?
puts "MATRIX_DONE"
def __matrix_sentinel = 1.succ(1)
