# Issue: rigor-rs#1071 (https://github.com/rigortype/rigor-rs/issues/1071)
# Subcluster: F1c
# Row provenance: curated row in issue body
# Recorded reference/port tuples from the issue:
#   reference cell: `"a"`; port-after-#1060 cell: `"a" | "e"`; master cell: silent
#   | `h && raise` with `def h = true` | `"a"` | `"a" \| "e"` | silent |

def h = true
x = "a"; begin; raise; rescue; x = "e"; h && raise; end; x.w
