# Issue: rigor-rs#1388 (https://github.com/rigortype/rigor-rs/issues/1388)
# Subcluster: ladder
# probe-project: 1388-nil-nosuch
# Row provenance: finding 4, failed build, nil? on singleton(Pj). The failed-build row belongs with #1378; the ATC is this finding.
# Recorded reference/port tuples from the issue:
#   reference silent (build-failed warning only); head ATC falsey; base silent

x = W.i.nil?; puts 1 if x
