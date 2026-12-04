# frozen_string_literal: true

# ADR-0047 shadow-diff probe: answer `rigor type-of` positions from the
# CHECK-path scope index. Since upstream issue #1231, that index is built
# with `widen_clauses: true`; the CLI's one-shot probe deliberately uses the
# plain entries instead (they are what parameter inference and sig-gen see).
# The shadow evaluator models the check path, so comparing it with the plain
# probe would manufacture a difference inside every widened rescue/ensure
# clause. This wrapper is the stock CLI with only that keyword forced on.
#
# Harness-only: never use this entry point for diagnostic parity. `check`
# already builds its own widened index without the monkeypatch.

require "rigor/cli"
require "rigor/inference/scope_indexer"

module Rigor
  module Inference
    module ScopeIndexer
      class << self
        alias_method :index_without_check_widened_clauses, :index

        def index(root, **kwargs)
          index_without_check_widened_clauses(root, **kwargs.merge(widen_clauses: true))
        end
      end
    end
  end
end

exit Rigor::CLI.start(ARGV)
