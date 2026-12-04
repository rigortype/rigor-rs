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
