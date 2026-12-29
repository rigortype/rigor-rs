# Upstream #3384 (v0.4.9) — `Tempfile` passes where `IO` / `File` is
# declared. The analyzer process's own hierarchy has `Tempfile < Delegator`
# while RBS declares `class Tempfile < File`; a host `no` against an
# ancestor only RBS declares (`RBS_ONLY_ANCESTORS`) is withheld as `maybe`.
require "tempfile"

t = Tempfile.new("x")
Sink196.new.io(t)            # silent
Sink196.new.file(t)          # silent
Sink196.new.enum(t)          # silent
Sink196.new.del(t)           # silent — the host hierarchy's own ancestor

# Controls: both hierarchies refute these.
Sink196.new.int(t)           # expected Integer, got Tempfile
Sink196.new.str(t)           # expected String, got Tempfile
Sink196.new.io(1)            # expected IO, got 1
