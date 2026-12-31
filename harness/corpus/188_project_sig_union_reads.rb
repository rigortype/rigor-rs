# rigor-rs#863 — project-`sig/` union returns feeding union element reads.
# `Widget.make` declares `Array[Integer] | Array[String]`; the reference's
# RBS dispatch distributes the receiver union and each element read answers
# `Integer | String`.

x1 = Widget.make
x1[0].zzz                    # for Integer | String

x2 = Widget.make
x2.fetch(0).zzz              # for Integer | String

x3 = Widget.make
x3.first.zzz                 # for Integer | String

x4 = Widget.make
x4.at(0).zzz                 # for Integer | String

x5 = Widget.make
x5.slice(0).zzz              # for Integer | String

x6 = Widget.make
x6.sample.zzz                # for Integer | String

# The no-arg call selects the one compatible overload (`multi`) and empty
# optional positionals do not defeat it (`opt`).
x7 = Widget.multi
x7[0].zzz                    # for Integer | String

x8 = Widget.opt
x8[0].zzz                    # for Integer | String

# rigor-rs#863 residuals: keyword calls, multiple compatible no-arg overloads,
# nilable Optional union returns, and the instance-method twins.
x9 = Widget.with_kw(x: 1)
x9[0].zzz                    # for Integer | String

x10 = Widget.with_req_kw(x: 1)
x10[0].zzz                   # for Integer | String

x11 = Widget.with_kw_and_arg(1, x: 1)
x11[0].zzz                   # for Integer | String

x12 = Widget.two
x12[0].zzz                   # for Integer | String

x13 = Widget.optional
x13[0].zzz                   # for Integer | String + possible nil

m = Maker.new
x14 = m.make
x14[0].zzz                   # for Integer | String

x15 = m.with_kw(x: 1)
x15[0].zzz                   # for Integer | String

x16 = m.with_req_kw(x: 1)
x16[0].zzz                   # for Integer | String

x17 = m.two
x17[0].zzz                   # for Integer | String

x18 = m.optional
x18[0].zzz                   # for Integer | String + possible nil
