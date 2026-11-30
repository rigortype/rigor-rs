# Issue: rigor-rs#595 (https://github.com/rigortype/rigor-rs/issues/595)
# Subcluster: F1d
# Row provenance: fence row in issue body
# Recorded reference/port tuples from the issue:
#   Found during review of PR #591 (#405). Decline-side coverage loss introduced by the record-drop overlay; port is silent where the reference fires.
#   case_when_scopes` evaluates the condition in the outer scope, so the reference keeps the record and fires; the port treats it as inside the dropped arm. Start `case`/`when` coverage at each clause body rather than the condition.
#   The body runs before the first guard evaluation, so the reference fires; the port treats the body as covered. Treat a do-while body as pre-guard.

h = {a: 1}; h[:a] ||= "s"
begin
  h[:a].frobnicate
end while h.is_a?(Hash)
