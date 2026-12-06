# Issue: rigor-rs#1051 (https://github.com/rigortype/rigor-rs/issues/1051)
# Subcluster: Ke
# Row provenance: the adjacent constant-alias row in the issue comments (FP direction)
# Recorded reference/port tuples from the issue:
#   X = "a"; Y = X; Y.frob — reference silent; port master 5c79ff55 fires
#     call.undefined-method@3:3 frob for "a"; the direct X.frob control matches

X = "a"
Y = X
Y.frob
