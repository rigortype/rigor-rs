# rigor-rs#863 — non-union generic `Hash[K, V]` single-receiver reads use the
# receiver's RBS type arguments (reference `RbsDispatch` translate_return_type).

k = ARGV[0]
h = { k => 1 }

h[k].zzz                     # for 1
h[:a].zzz                    # for 1 — constant key control
h.fetch(k).zzz               # for 1
h.fetch(k, 2).zzz            # for 1 | 2
h.values.zzz                 # for Array[1]
h.values.first.zzz           # for 1
h.keys.zzz                   # for Array[String]
h.keys.first.zzz             # for String
h.to_a.zzz                   # for Array[[String, 1]]
h.to_a.first.zzz             # for [String, 1]
