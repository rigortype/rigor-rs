# The dead-position scan reads an EMPTY dead set until its first publish (the
# first folded arm or rescue clause it records): no carrier span of the
# lowering is in view yet, so a write inside a terminated arm still reaches a
# later read.
#
# rigor-rs#1157 (PR #1248) moved the carrier spans out of `DeadPositions` and
# read them from the lowering. A first version read them on the pre-publish
# accumulator too. The `q = nil` below then stopped reaching `if q`, the scan
# pinned `q` to `1`, folded the `else` arm, and both calls in it fired
# `call.undefined-method` on `1` — two port-only errors, with every corpus,
# `run.rb` and the shadow diff unchanged.
#
# Oracle-measured at the `v0.4.8` pin (`bbea1bac4`): the reference reports
# only `flow.always-truthy-condition` on `if q`.
#
# Keep this file free of any earlier `rescue` clause or folded `if`: either
# one publishes the dead set before `m` is scanned and changes what this
# fixture measures.

def m(c)
  q = 1
  if c
    q = nil
    return
  end
  if q
    1
  else
    q.nosuch_d
    q.upcase
  end
end
