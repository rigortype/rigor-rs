# Issue: rigor-rs#684 (https://github.com/rigortype/rigor-rs/issues/684)
# Subcluster: F1b
# Row provenance: adjacent-row comment: #683’s loop/if-t scaffold with the nil seed and indexed operand stated in the comment
# Recorded reference/port tuples from the issue:
#   reference fires at the post-loop `if t`; port silent there

def f(c)
  t = 1; x = nil
  while c
    if false; t = nil; end
    x = [1, 2][x] || 0
  end
  if t; y = 3; end
end
