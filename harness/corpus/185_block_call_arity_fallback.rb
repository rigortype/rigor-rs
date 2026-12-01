# rigor-rs#293: a block call whose positional count no overload admits types
# `Dynamic[top]` on the reference (`block_call_fallback`), so a chained call on
# it must stay silent. The `call.wrong-arity` rows themselves are #176's gap.
[1, 2].map(2) { |x| x }.frob
[1, 2].select(1) { |x| x }.frob
[1, 2].each(1) { |x| x }.frob
"ab".each_char(1) { |c| c }.frob
blk = proc {}
[1, 2].map(2, &blk).frob
[1, 2].map(2, &:to_s).frob
[1, 2].each_with_index(3) { |x, i| x }.frob
[1].tap(1) { 2 }.frob
tapped = [1, 2].tap(1) { break "s" }
tapped.frob
5.times(1) { 2 }.frob
[1, 2].each_slice { |x| x }.frob
[1].each_with_object { |x, a| a }.frob
[3, 1].max_by(2, 3) { |x| x }.frob
# Must still fire: an admitted count keeps the block-overload return.
[1, 2].each { |x| x }.frob
[1, 2].map(*[]) { |x| x }.frob
[1, 2].each_slice(2) { |x| x }.size.frob
