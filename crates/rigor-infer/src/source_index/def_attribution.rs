//! Passes 1c/1d: the def-attribution walk (issue #141), which files every `def`-family name under
//! the owner that binds it, its orphan post-pass, and the file's declared-constant census the walk
//! resolves eval receivers against.

use std::collections::{HashMap, HashSet};

use rigor_parse::constant_path;
use rigor_parse::{LoweredAst, NameNode, NameTrie, Node, NodeId, Span};


// ==========================================================================
// Pass 1c/1d — def-attribution walk (upstream `fb781023`, rigortype/rigor#1135,
// rigor-rs issue #141).
//
// A `def` is filed under the class that OWNS it, which is not always the
// lexical enclosure: inside a `Recv.class_eval { … }` block `Module.nesting`
// stays lexical but `self` (and therefore `def`) belongs to the receiver. The
// reference threads two prefixes through `walk_methods_and_def_nodes` —
// `qualified_prefix` (lexical, for declarations) and `def_owner_prefix` (the
// rebound self, for `def`-family leaves) — plus the `in_singleton_class`,
// `singleton_cref` and `defs_singleton` flags. [`walk_defs`] is the port of
// that walk, limited to the two tables the port carries: `toplevel_defs`
// (the reference's `discovered_def_nodes["<toplevel>"]`, what
// `call.unresolved-toplevel` resolves a bare call against) and
// `discovered_methods` (the kind-less `record_def_method` existence table).
// ==========================================================================

/// The six `*_eval` / `*_exec` spellings whose block rebinding the walk
/// honours (`RECEIVER_EVAL_CALLS` upstream). The rules layer's
/// `receiver_eval_block_spans` carve-out recognises the same set for the
/// unrelated purpose of suppressing calls INSIDE the block; this set decides
/// who owns a `def` written inside one.
const RECEIVER_EVAL_METHODS: &[&str] = &[
    "class_eval",
    "module_eval",
    "class_exec",
    "module_exec",
    "instance_eval",
    "instance_exec",
];

/// `instance_eval` / `instance_exec` (`INSTANCE_EVAL_CALLS`): their block's
/// `def`s bind on the receiver's SINGLETON — `X.instance_eval { def m }` is
/// `X.m`, not `X#m` — which matters only for the `Object` toplevel collapse
/// (an `Object` singleton method is not bare-callable; probes `oi_eval` /
/// `oi_exec` fire on the oracle).
const INSTANCE_EVAL_METHODS: &[&str] = &["instance_eval", "instance_exec"];

/// The class-creating calls a constant write can name — the reference's
/// `meta_new_constant_rvalue?` (`Class.new` / `Module.new` / `Struct.new` /
/// `Data.define`). `K = Class.new { def m }` files `m` under `K`; the same
/// call anywhere else is anonymous (`ANONYMOUS_META_OWNER`).
const META_NEW_SELECTORS: &[(&str, &str)] = &[
    ("Class", "new"),
    ("Module", "new"),
    ("Struct", "new"),
    ("Data", "define"),
];

/// Marker def-owner for a `Class.new`/`Module.new`/`Struct.new`/`Data.define`
/// block no constant write names — the reference's `AnonymousMetaClass`
/// synthetic name. It is a single segment that matches
/// `Type::AnonymousClassName`, which is the `record_anonymous_body_def_as_toplevel`
/// (upstream #319) condition: a `def` inside an anonymous factory block ALSO
/// stays in `<toplevel>`, so `Module.new { def m }; m` is silent on the
/// oracle. The marker keeps that case out of `discovered_methods` while
/// routing the def to `toplevel_defs`.
const ANONYMOUS_META_OWNER: &str = "<anonymous-meta>";

/// Which side of the owner a position binds `def`s on —
/// `eval_body_def_context`'s `defs_singleton`/`unnameable` answer.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DefsSide {
    /// Ordinary instance-side binding (`class_eval`/`module_eval`, class
    /// bodies). `Object` ownership collapses to `<toplevel>` here.
    Instance,
    /// Singleton-side binding (`instance_eval`/`instance_exec`, `class <<`
    /// bodies, `def self.x`/`def Owner.x`). Never reaches `<toplevel>`.
    Singleton,
    /// No nameable owner at all (`instance_eval` under an already-singleton
    /// self — `class << S; instance_eval { def m }`). Files nowhere.
    Unnameable,
}

/// The def-attribution walk's per-position context — the reference's
/// `qualified_prefix` + `def_owner_prefix` + flags, carried as one struct so
/// a single signature stays readable.
///
/// `lexical` is the declaration prefix (`Module.nesting`-style, advanced only
/// by `class`/`module` headers). `owner` is the `def`-owner override an eval
/// block, `class <<` body or `K = Class.new` write installs: `None` means
/// "own whatever `lexical` says", `Some([])` means "explicitly nowhere" (an
/// eval on an un-nameable receiver — its `def`s file under NO owner, not
/// `<toplevel>`). The distinction is the whole issue: before this walk every
/// def outside a class/module span landed on `<toplevel>` unconditionally.
pub(crate) struct DefCx {
    lexical: Vec<String>,
    owner: Option<Vec<String>>,
    /// `in_singleton_class` — inside a `class <<` body or a singleton-side
    /// eval context (the CALL side; a `def` here is a singleton def).
    in_singleton: bool,
    /// `singleton_cref` — the cref itself is an unnameable singleton class
    /// (`class << …`), so a BARE `class D`/`K =` inside names nothing.
    singleton_cref: bool,
    /// `defs_singleton`/`unnameable` — which side `def` leaves bind on.
    defs_side: DefsSide,
}

impl DefCx {
    /// The enclosing `self`'s prefix — the owner override when one is
    /// installed (an eval block's rebound self, a `class <<` prefix), else the
    /// lexical prefix (`eval_receiver_prefix`'s `self_prefix` argument).
    fn self_prefix(&self) -> Vec<String> {
        match &self.owner {
            Some(o) => o.clone(),
            None => self.lexical.clone(),
        }
    }
}

/// The root context — toplevel: lexical `[]`, no owner override, instance side.
pub(crate) fn def_root_cx() -> DefCx {
    DefCx {
        lexical: Vec::new(),
        owner: None,
        in_singleton: false,
        singleton_cref: false,
        defs_side: DefsSide::Instance,
    }
}

/// The per-file def-attribution accumulators [`walk_defs`] (and the
/// orphan-position post-pass [`file_orphan_defs`]) fill — the port of the
/// reference's `methods` / `def_nodes` split (`build_methods_and_def_nodes`
/// feeding `finalize_def_index`):
///
/// * `toplevel` — `def_nodes["<toplevel>"]`: real toplevel `def`s and
///   anonymous-factory defs. Merged CROSS-FILE (`top_level_def_for` is
///   project-wide: a `def helper` in `a.rb` resolves `helper` in `b.rb`).
/// * `macro_methods` — the instance-kind names CALLS introduce
///   (`define_method`, `attr_*`, `mattr_*`/`cattr_*`/`class_attribute`,
///   `alias_method`), keyed by qualified owner. These are what survives the
///   merge's `subtract_def_methods` into the cross-file `methods` table: an
///   accessor declared in `a.rb` suppresses `obj.a` in `b.rb`, while a plain
///   `def` is deliberately per-file (a cross-file `def` on a class IS the
///   ADR-17 monkey-patch case `undefined-method` surfaces).
/// * `def_names` — the instance-kind names that carry a `def` node (plain
///   instance defs, non-self `def Foo.x` receiver forms, `alias`-of-def
///   names) — the name sets `subtract_def_methods` removes from the
///   cross-file table.
/// * `file_methods` — this file's OWN instance-kind existence overlay (defs
///   AND macros): `seed_discovered_methods` deep-merges the file's raw table
///   over the def-stripped seed, so a name this file defines suppresses a
///   diagnostic in THIS file even when a def elsewhere kept it out of the
///   cross-file table.
/// * `file_toplevel` — the `Object`-owner slice of `file_methods`: the
///   per-file half of the `Object` → bare-callable collapse
///   (`source_declared_method?` reads `Object` through the same two-layer
///   table). A bare `m` in the defining file resolves
///   `Object.class_eval { def m }`; the same call in a sibling file
///   surfaces (probed: the reference fires; the pre-fix project-wide
///   collapse stayed silent).
/// * `def_sites` — ADR-17 provenance (rigor-rs#185): per instance-kind name
///   with a `def` node, every `(order offset, def line)` this file writes —
///   a `def` at its own start, a def-backed alias at the alias's start
///   carrying the line of the `def` it copies. The harvest keeps the LAST
///   writer per name (`record_def_node`'s later-wins hash slot), the
///   `"path:line"` `call.undefined-method`'s `pre_eval:` advice names.
/// * `pending_aliases` — `(owner, new, old, alias offset)` `alias`/`alias_method` pairs,
///   resolved AFTER the whole walk: `apply_alias_def_nodes` consults the
///   file's COMPLETE def-node table, so an alias may precede its target
///   `def`.
/// * `singleton_methods` — the SINGLETON-kind existence table
///   (`record_def_method`'s `:singleton` kind): `def self.x`, a `def` inside
///   a `class <<`/`instance_eval` body, `def C.x` receiver forms, and the
///   singleton-side call-introduced names (`define_method`, `attr_*`,
///   `alias_method`, `define_singleton_method` under `class <<`/
///   `instance_eval`). The instance tables deliberately file these NOWHERE,
///   but `call.undefined-method`'s singleton arm consults them
///   (`discovered_method?`'s kind-precise half, rigor-rs#666).
#[derive(Default)]
pub(crate) struct DefTables {
    /// A receiver-less `def nil?` filed under `<toplevel>`: the one a bare
    /// `nil?` inside a class binds (rigor-rs#1237).
    pub(crate) toplevel_nil_q: bool,
    pub(crate) toplevel: HashSet<String>,
    pub(crate) macro_methods: HashMap<String, HashSet<String>>,
    pub(crate) def_names: HashMap<String, HashSet<String>>,
    pub(crate) file_methods: HashMap<String, HashSet<String>>,
    pub(crate) file_toplevel: HashSet<String>,
    pub(crate) singleton_methods: HashMap<String, HashSet<String>>,
    /// Named `module_function :m` copies the reference writes only to its
    /// singleton def-node table (`record_module_function_names`), never to
    /// `discovered_methods`. Consulted by the project-sidecar suppression
    /// (`project_sidecar_owns_method?`, rigor-rs#735 / #186).
    pub(crate) module_function_singletons: HashMap<String, HashSet<String>>,
    pub(crate) def_sites: HashMap<String, HashMap<String, Vec<(usize, usize)>>>,
    /// #3807 — `(owner, method) -> (def count, every def is a parameterless
    /// one-statement instance-variable reader)`: the cross-file half of
    /// `ChainReadStability.project_reader?`'s `SelfCallIvarWrites.sole_def`.
    pub(crate) instance_reader_defs: HashMap<(String, String), (usize, bool)>,
    pub(crate) pending_aliases: Vec<(String, String, String, usize)>,
}

/// The body `DefCx` a `class`/`module` header opens — the reference's
/// `decl_body_context`:
///
/// * A `self::`-anchored header rides the REBOUND self
///   (`self_anchored_decl_prefix`): `self_base` is the singleton marker's
///   `[]` under `class <<`, else the def-owner override (eval/meta-new
///   block), else nil — so `Object.class_eval { class self::String }` names
///   `Object::String`, `class <<` makes it unnameable, and a bare `class
///   self::X` inside `module M` stays lexical (`M::X`). An EMPTY `self_decl`
///   marks the body ownerless.
/// * Otherwise `Source::ConstantPath.declaration_prefix` — a `::`-rooted
///   header RESETS the lexical prefix to the header's own name rather than
///   appending (`class ::Object` inside `module M` opens `Object`, not
///   `M::Object`).
/// * `unnameable_decl?` — an empty `self_decl` is unnameable; a non-empty one
///   re-anchors even under `class <<`; otherwise a bare/`self::` header under
///   an unnameable cref opens `#<singleton>::Name` while a constant path
///   (rooted or explicit non-self base) still re-anchors lexically
///   (`decl_nameable_under_cref?`).
fn decl_body_cx(cx: &DefCx, name: &str, rooted: bool, self_anchored: bool) -> DefCx {
    let self_decl = if self_anchored {
        let self_base: Option<Vec<String>> = if cx.in_singleton {
            Some(Vec::new())
        } else {
            cx.owner.clone()
        };
        self_base.map(|base| {
            if base.is_empty() {
                // `return [] if self_base.empty?` — a `self::` header under a
                // self nothing names (anonymous factory, `class <<`) is
                // unnameable, NOT `<base>::Name`.
                Vec::new()
            } else {
                // `self_anchored_decl_prefix` — `self_base + tail` where
                // `self_anchored_tail` returns one ELEMENT PER SEGMENT
                // (`self::A::B` ⇒ `["A", "B"]`), unlike `declaration_prefix`'s
                // single-element push below. The intermediate `base::A` rung
                // this creates is the reference's own shape.
                let mut p = base;
                p.extend(name.split("::").map(str::to_string));
                p
            }
        })
    } else {
        None
    };
    let child_prefix: Vec<String> = match &self_decl {
        Some(p) => p.clone(),
        None => {
            // `Source::ConstantPath.declaration_prefix` — the rendered name is
            // pushed as ONE element (`rooted ? [name] : outer + [name]`), so
            // `lexical_nesting_for_prefix` yields a rung only at declaration
            // boundaries: `class ::M::N` inside `module Outer` nests as
            // `M::N` alone (NEVER a bare `M` rung — #141 round 3), and
            // `class A::B` inside `module M` nests `M::A::B`, `M` — never a
            // `M::A` partial-segment rung.
            //
            // Every caller guards the empty (parse-error) header name away
            // before calling — mirroring the reference's callers, which
            // decline on `decl_body_context`'s nil — so the fallback below is
            // the unreachable totality twin, kept rather than a panic path.
            constant_path::declaration_prefix_of(
                &cx.lexical,
                constant_path::LoweredConstantPath {
                    name,
                    rooted,
                    self_anchored,
                    // A `class`/`module` header's only grammar-admitted
                    // dynamic base is `self`, so the two flags coincide.
                    dynamic_base: self_anchored,
                },
            )
            .unwrap_or_else(|| {
                let mut lexical = cx.lexical.clone();
                lexical.push(name.to_string());
                lexical
            })
        }
    };
    let decl_nameable = rooted || (name.contains("::") && !self_anchored);
    let child_cref = match &self_decl {
        Some(d) => d.is_empty(),
        None => cx.singleton_cref && !decl_nameable,
    };
    DefCx {
        lexical: if child_cref { Vec::new() } else { child_prefix },
        owner: None,
        in_singleton: false,
        singleton_cref: child_cref,
        defs_side: DefsSide::Instance,
    }
}

/// `walk_methods_and_def_nodes` / `walk_eval_methods_and_defs`: file every
/// `def`-family name under the owner that binds it, threading lexical vs
/// rebound-self prefixes the way the reference does. `declared` is the file's
/// own qualified constant-name census (`eval_file_declared_names`) — a
/// constant a receiver names resolves through lexical rungs only when the
/// FILE declares it. `visited` collects every `Definition` this
/// edge-following walk reaches, so [`file_orphan_defs`] can file the
/// arena-resident defs it cannot.
pub(crate) fn walk_defs(
    ast: &LoweredAst,
    declared: &DeclaredNames,
    tables: &mut DefTables,
    visited: &mut HashSet<NodeId>,
    node: NodeId,
    cx: &DefCx,
) {
    match ast.get(node) {
        Node::ClassDef {
            name,
            rooted,
            self_anchored,
            body,
            ..
        }
        | Node::ModuleDef {
            name,
            rooted,
            self_anchored,
            body,
            ..
        } => {
            if name.is_empty() {
                // An un-renderable header keeps the enclosing context (the
                // reference falls through to the generic child walk).
                for &child in body {
                    walk_defs(ast, declared, tables, visited, child, cx);
                }
                return;
            }
            let inner = decl_body_cx(cx, name, *rooted, *self_anchored);
            let statements =
                body_direct_statements(ast, body, ast.get(node).span().0);
            file_named_module_function_copies(ast, &inner, &statements, tables);
            for &child in body {
                walk_defs(ast, declared, tables, visited, child, &inner);
            }
        }
        Node::Definition {
            is_singleton_class: true,
            singleton_operand,
            body,
            ..
        } => {
            visited.insert(node);
            // `class << <expr>` — the SingletonClassNode arm: the operand is
            // walked for its own contents, then the body walks under the
            // operand's resolved singleton prefix (`singleton_body_prefix` /
            // `singleton_class_prefix`).
            if let Some(op) = singleton_operand {
                walk_defs(ast, declared, tables, visited, *op, cx);
            }
            let prefix = singleton_operand_prefix(ast, *singleton_operand, cx, declared);
            let inner = DefCx {
                lexical: cx.lexical.clone(),
                owner: Some(prefix),
                in_singleton: true,
                singleton_cref: true,
                // Defs in a `class <<` body bind on the singleton
                // (`singleton_def = in_singleton_class || …`) — which keeps
                // them OUT of the `Object` toplevel collapse (`class << self`
                // inside `Object.class_eval` leaves a bare call firing,
                // oracle `oss`/`ois`).
                defs_side: DefsSide::Singleton,
            };
            let statements =
                body_direct_statements(ast, body, ast.get(node).span().0);
            file_named_module_function_copies(ast, &inner, &statements, tables);
            for &child in body {
                walk_defs(ast, declared, tables, visited, child, &inner);
            }
        }
        Node::Definition {
            name,
            receiver_def_name,
            singleton_name,
            def_receiver_path,
            param_span,
            body,
            ..
        } => {
            visited.insert(node);
            // A `def` leaf records under its effective owner and does NOT
            // descend: the reference's DefNode arm returns without walking the
            // body, so a `def` nested in a method body files nowhere.
            let reader = param_span.is_none()
                && body.len() == 1
                && matches!(
                    ast.get(body[0]),
                    Node::VariableRead { name, .. }
                        if name.starts_with('@') && !name.starts_with("@@")
                );
            file_def(
                cx,
                name.as_deref(),
                receiver_def_name.as_deref(),
                singleton_name.as_deref(),
                def_receiver_path.as_deref(),
                def_site(ast, node),
                Some(reader),
                tables,
            );
        }
        Node::Call {
            receiver,
            method,
            args,
            block_body,
            block_span,
            ..
        } => {
            // A literal block only: `X.class_eval(&blk)` passes a
            // `BlockArgumentNode` the reference does NOT treat as an eval body
            // (`receiver_eval_call?` requires a `BlockNode`). `block_span`
            // distinguishes the two — it is `None` for `&expr`.
            if block_span.is_some() && RECEIVER_EVAL_METHODS.contains(&method.as_str()) {
                // `walk_eval_methods_and_defs`: the receiver and arguments
                // evaluate in the ENCLOSING context; only the block body
                // rebinds.
                if let Some(r) = receiver {
                    walk_defs(ast, declared, tables, visited, *r, cx);
                }
                for &arg in args {
                    walk_defs(ast, declared, tables, visited, arg, cx);
                }
                let self_prefix = cx.self_prefix();
                let unnameable = cx.in_singleton
                    || cx.owner.as_ref().is_some_and(|o| o.is_empty())
                    || (cx.singleton_cref && self_prefix.is_empty());
                let eval_prefix = eval_receiver_prefix(
                    ast,
                    *receiver,
                    &self_prefix,
                    &cx.lexical,
                    unnameable,
                    declared,
                )
                .unwrap_or_default();
                let named = receiver.is_some_and(|r| {
                    !matches!(ast.get(r), Node::SelfExpr { .. })
                });
                let is_instance_eval = INSTANCE_EVAL_METHODS.contains(&method.as_str());
                // `eval_body_def_context`: the block's `in_singleton_class`
                // (call side) collapses to `in_singleton && !named` on this
                // subset; `defs_singleton` is `:unnameable` for an unnamed
                // `instance_eval` under an already-singleton self.
                let in_singleton_child = cx.in_singleton && !named;
                let defs_side = if is_instance_eval && cx.in_singleton && !named {
                    DefsSide::Unnameable
                } else if is_instance_eval || in_singleton_child {
                    DefsSide::Singleton
                } else {
                    DefsSide::Instance
                };
                let inner = DefCx {
                    lexical: cx.lexical.clone(),
                    owner: Some(eval_prefix),
                    in_singleton: in_singleton_child,
                    singleton_cref: cx.singleton_cref,
                    defs_side,
                };
                // The reference's `walk_eval_singleton_defs` runs
                // `walk_singleton_body` only for a `StatementsNode` block
                // body; an implicit `begin` body (one lowered `BeginRescue`
                // statement) is walked child-by-child and sees no named
                // `module_function`. Passing `block_body` as-is keeps that.
                file_named_module_function_copies(ast, &inner, block_body, tables);
                for &child in block_body {
                    walk_defs(ast, declared, tables, visited, child, &inner);
                }
                return;
            }
            // The anonymous factory arm (`walk_anonymous_meta_block`): a
            // `Class.new`/`Module.new`/`Struct.new`/`Data.define` literal block
            // NOT under a recognised constant write. Its defs belong to the
            // anonymous class — keyed by the synthetic name — and stay in
            // `<toplevel>` via `record_anonymous_body_def_as_toplevel`.
            if block_span.is_some() && is_meta_new_call(ast, *receiver, method) {
                if let Some(r) = receiver {
                    walk_defs(ast, declared, tables, visited, *r, cx);
                }
                for &arg in args {
                    walk_defs(ast, declared, tables, visited, arg, cx);
                }
                let inner = DefCx {
                    lexical: cx.lexical.clone(),
                    owner: Some(vec![ANONYMOUS_META_OWNER.to_string()]),
                    in_singleton: false,
                    singleton_cref: cx.singleton_cref,
                    defs_side: DefsSide::Instance,
                };
                for &child in block_body {
                    walk_defs(ast, declared, tables, visited, child, &inner);
                }
                return;
            }
            // `record_call_node_methods`: method-introducing macros file their
            // generated names under the owner — `X.class_eval { attr_reader :a }`
            // registers `X#a` (and `Object.class_eval { attr_reader :a }` keeps
            // `a` bare-callable), so a later `a` call is not unresolved.
            file_call_methods(ast, cx, method, *receiver, args, ast.get(node).span().0, tables);
            if let Some(r) = receiver {
                walk_defs(ast, declared, tables, visited, *r, cx);
            }
            for &arg in args {
                walk_defs(ast, declared, tables, visited, arg, cx);
            }
            for &child in block_body {
                walk_defs(ast, declared, tables, visited, child, cx);
            }
        }
        Node::ConstantWrite { name, value, .. } => {
            // `K = Class.new { def m }` (`meta_new_block_split`): the factory
            // call's receiver and arguments keep the enclosing context; the
            // block's defs belong to the class the WRITE names — `K`, not the
            // enclosing owner — while `Module.nesting` stays lexical.
            if let Some(call_id) = meta_new_rvalue(ast, name, *value) {
                let Node::Call {
                    receiver,
                    args,
                    block_body,
                    ..
                } = ast.get(call_id)
                else {
                    unreachable!("meta_new_rvalue only returns calls");
                };
                if let Some(r) = receiver {
                    walk_defs(ast, declared, tables, visited, *r, cx);
                }
                for &arg in args {
                    walk_defs(ast, declared, tables, visited, arg, cx);
                }
                // A bare `K =` under an unnameable cref names nothing; its
                // block's defs file nowhere (`meta_ownerless`).
                let body_owner = if cx.singleton_cref {
                    Vec::new()
                } else {
                    qualify_vec(&cx.lexical, name)
                };
                let inner = DefCx {
                    lexical: cx.lexical.clone(),
                    owner: Some(body_owner),
                    in_singleton: false,
                    singleton_cref: cx.singleton_cref,
                    defs_side: DefsSide::Instance,
                };
                let owner_start = match ast.get(call_id) {
                    Node::Call { block_span: Some(span), .. } => span.0,
                    _ => ast.get(call_id).span().0,
                };
                let statements = body_direct_statements(ast, block_body, owner_start);
                file_named_module_function_copies(ast, &inner, &statements, tables);
                for &child in block_body {
                    walk_defs(ast, declared, tables, visited, child, &inner);
                }
            } else {
                walk_defs(ast, declared, tables, visited, *value, cx);
            }
        }
        Node::Alias {
            new_name, old_name, ..
        } => {
            // `record_alias_method` — the `alias` keyword registers the NEW
            // name under the effective owner exactly like `alias_method :n, :o`
            // does; `apply_alias_def_nodes` adoption rides `pending_aliases`
            // the same way (an `alias` of a `def` is per-file, an `alias` of a
            // core method stays in the cross-file seed). The reference returns
            // WITHOUT descending into the operands — a `def` buried in an
            // interpolated name files nowhere here.
            file_alias(cx, ast, *new_name, *old_name, ast.get(node).span().0, tables);
        }
        node => {
            let mut children = Vec::new();
            def_walk_children(node, &mut children);
            for child in children {
                walk_defs(ast, declared, tables, visited, child, cx);
            }
        }
    }
}

/// File one `def`'s names under the effective owner — the port's combined
/// `record_def_method` / `record_def_node`. A `def` records under the def-owner
/// override when one exists, else the lexical prefix; an EMPTY effective owner
/// is `<toplevel>` for the instance names, and an explicit-empty override or
/// `:unnameable` side is NOWHERE (never `<toplevel>`).
/// A `def` node's `(start offset, 1-based start line)` — the reference's
/// `def_node.location.start_line` (rigor-rs#185).
fn def_site(ast: &LoweredAst, id: NodeId) -> (usize, usize) {
    let start = ast.get(id).span().0;
    (start, ast.line_index().line(start))
}

#[allow(clippy::too_many_arguments)]
fn file_def(
    cx: &DefCx,
    name: Option<&str>,
    receiver_def_name: Option<&str>,
    singleton_name: Option<&str>,
    def_receiver_path: Option<&str>,
    site: (usize, usize),
    reader: Option<bool>,
    tables: &mut DefTables,
) {
    if cx.defs_side == DefsSide::Unnameable {
        return;
    }
    let owner: &[String] = match &cx.owner {
        Some(o) if o.is_empty() => return,
        Some(o) => o,
        None => &cx.lexical,
    };
    if cx.singleton_cref && owner.is_empty() {
        return;
    }

    // `<toplevel>`: a bare `def m`, and — matching `record_def_node` filing
    // `def Foo.bar` under the toplevel key whenever its receiver does not
    // name `self` or the enclosing class — a receiver-bearing `def`.
    // `def self.x` is excluded (the reference's `def_singleton?` skip).
    // `def_nodes["<toplevel>"]` merges PROJECT-WIDE: a `def helper` in one
    // file resolves `helper` in a sibling (`top_level_def_for`).
    if owner.is_empty() {
        tables.toplevel_nil_q |= name == Some("nil?");
        for nm in [name, receiver_def_name].into_iter().flatten() {
            tables.toplevel.insert(nm.to_string());
        }
        // A toplevel `def Foo.x` still binds `Foo.x` — the lexical prefix
        // owns nothing, but the receiver names its singleton
        // (`discovered_singleton_def_nodes[Foo]`, rigor-rs#666).
        if let (Some(nm), Some(path)) = (receiver_def_name, def_receiver_path) {
            let owner_key = path.strip_prefix("::").unwrap_or(path).to_string();
            tables.singleton_methods.entry(owner_key).or_default().insert(nm.to_string());
        }
        return;
    }

    // The anonymous-factory owner: its instance defs join `<toplevel>` too
    // (`record_anonymous_body_def_as_toplevel` — a `Module.new { def m }`
    // method still resolves a bare call, upstream #319).
    if owner.len() == 1 && owner[0] == ANONYMOUS_META_OWNER {
        tables.toplevel_nil_q |= name == Some("nil?");
        for nm in [name, receiver_def_name].into_iter().flatten() {
            tables.toplevel.insert(nm.to_string());
        }
        return;
    }

    // `def_singleton?`'s last clause — `def_receiver_targets_lexical_self?`:
    // a receiver-bearing def whose rendered constant path equals the def-owner
    // prefix's tail is a SINGLETON def (`Object.class_eval { def Object.x }`
    // binds `Object.x`, never `Object#x`), so it is kept out of the instance
    // table entirely.
    let targets_self = def_receiver_path.is_some_and(|p| {
        let segs: Vec<&str> = p.split("::").collect();
        owner.len() >= segs.len() && owner[owner.len() - segs.len()..] == segs[..]
    });
    let key = owner.join("::");
    // `record_def_method`'s kind stamp: `:instance` for a receiver-less def on
    // the instance side and for a receiver-bearing def that does not name the
    // enclosing class; `:singleton` for `def self.x`, for anything under a
    // singleton-side body (`class <<`, `instance_eval`), and for the
    // self-targeting receiver form. The INSTANCE-kind existence tables still
    // file singleton names nowhere — the Blocking-3 fix (`class String; def
    // self.m` / `Float.instance_eval { def m }` must not suppress `"x".m` /
    // `1.5.m`, reference + master both fire) — while the new
    // `singleton_methods` table holds them for `call.undefined-method`'s
    // singleton arm (`discovered_method?`'s `:singleton` half, rigor-rs#666).
    if cx.defs_side == DefsSide::Singleton {
        // Issue #490 — inside a `class <<` / `instance_eval` body EVERY def
        // binds on the body's owner, whatever its receiver spells
        // (`walk_singleton_fold_defs`'s `method` pick is the same triple).
        for nm in [name, receiver_def_name, singleton_name].into_iter().flatten() {
            tables
                .singleton_methods
                .entry(key.clone())
                .or_default()
                .insert(nm.to_string());
        }
        return;
    }
    if let Some(nm) = singleton_name {
        tables
            .singleton_methods
            .entry(key.clone())
            .or_default()
            .insert(nm.to_string());
    }
    if let Some(nm) = receiver_def_name {
        if targets_self {
            tables
                .singleton_methods
                .entry(key.clone())
                .or_default()
                .insert(nm.to_string());
        } else if let Some(path) = def_receiver_path {
            // `def Foo.x` binds `Foo.x` wherever it is written — the
            // reference's `discovered_singleton_def_nodes[Foo]` — keyed by
            // the rendered path, `::`-rooted spelling stripped.
            let owner_key = path.strip_prefix("::").unwrap_or(path).to_string();
            tables.singleton_methods.entry(owner_key).or_default().insert(nm.to_string());
        }
    }
    let mut file_instance = |nm: &str, reader: Option<bool>| {
        if let Some(reader) = reader {
            let entry = tables
                .instance_reader_defs
                .entry((key.clone(), nm.to_string()))
                .or_insert((0, true));
            entry.0 += 1;
            entry.1 &= reader;
        }
        // `def_names` — the name has a project `def` node, so it is per-file
        // only at the merge (`subtract_def_methods` drops it from the
        // cross-file `methods` seed; `file_methods` keeps it for THIS file).
        // `file_toplevel` — `Object`'s instance surface is the toplevel
        // surface (`source_declared_method?` consults `Object` for
        // implicit-self calls), but the same per-file rule holds: the
        // `Object` slice of `file_methods` is what a bare call in THIS file
        // resolves (oracle `oi_eval` / `oi_exec` / `osm2` / `oss` /
        // `helper_orecv` pin the singleton-side exclusions;
        // `helper_kern`/`helper_bo`/`dk_m`/`db_m` pin the missing
        // Kernel/BasicObject collapse).
        tables.def_names.entry(key.clone()).or_default().insert(nm.to_string());
        tables
            .def_sites
            .entry(key.clone())
            .or_default()
            .entry(nm.to_string())
            .or_default()
            .push(site);
        tables.file_methods.entry(key.clone()).or_default().insert(nm.to_string());
        if key == "Object" {
            tables.file_toplevel.insert(nm.to_string());
        }
    };
    if let Some(nm) = name {
        file_instance(nm, reader);
    }
    if !targets_self {
        if let Some(nm) = receiver_def_name {
            file_instance(nm, None);
        }
    }
}

/// File one `alias new old` — the `AliasMethodNode` arm of
/// `record_alias_or_undef`. The NEW name joins the instance-kind existence
/// table under the effective owner whenever `new_name` is a literal symbol,
/// with the same owner/side gates as [`file_def`] (`unnameable`, explicit-
/// empty override, `qualified_prefix.empty?`, singleton-side), and the same
/// `pending_aliases` queueing as `alias_method`: an `old` that names a `def`
/// hands `new` its def node, which `subtract_def_methods` then strips from
/// the cross-file seed — a def-backed alias is per-file like the def it wraps,
/// while `alias zz upcase` (a core-method target) stays cross-file.
fn file_alias(
    cx: &DefCx,
    ast: &LoweredAst,
    new_name: NodeId,
    old_name: NodeId,
    at: usize,
    tables: &mut DefTables,
) {
    if cx.defs_side == DefsSide::Unnameable {
        return;
    }
    let owner: &[String] = match &cx.owner {
        Some(o) if o.is_empty() => return,
        Some(o) => o,
        None => &cx.lexical,
    };
    if cx.singleton_cref && owner.is_empty() {
        return;
    }
    // `return if qualified_prefix.empty?` — a toplevel `alias` records nothing
    // in the reference's class-keyed table either.
    if owner.is_empty() {
        return;
    }
    // `in_singleton_class || defs_singleton` ⇒ `:singleton` kind — the port's
    // instance-side table files it nowhere; the singleton-kind existence
    // table holds it instead (`call.undefined-method`'s arm, rigor-rs#666).
    if cx.defs_side == DefsSide::Singleton {
        if let Some(new) = literal_method_name(ast, new_name) {
            tables
                .singleton_methods
                .entry(owner.join("::"))
                .or_default()
                .insert(new);
        }
        return;
    }
    if cx.defs_side != DefsSide::Instance {
        return;
    }
    // `record_alias_method` registers the new name only when it is a literal
    // `Prism::SymbolNode` — `literal_method_name` reads `SymbolLit`/`StringLit`.
    let Some(new) = literal_method_name(ast, new_name) else {
        return;
    };
    let key = owner.join("::");
    tables.macro_methods.entry(key.clone()).or_default().insert(new.clone());
    tables.file_methods.entry(key.clone()).or_default().insert(new.clone());
    if key == "Object" {
        tables.file_toplevel.insert(new.clone());
    }
    if let Some(old) = literal_method_name(ast, old_name) {
        tables.pending_aliases.push((key, new, old, at));
    }
}

/// The module-level accessor macros (ActiveSupport's `Module` extensions) —
/// `MODULE_ATTR_MACROS`, `[reader, writer, predicate]` per name.
fn module_attr_shape(method: &str) -> Option<(bool, bool, bool)> {
    match method {
        "mattr_reader" | "cattr_reader" => Some((true, false, false)),
        "mattr_writer" | "cattr_writer" => Some((false, true, false)),
        "mattr_accessor" | "cattr_accessor" => Some((true, true, false)),
        "class_attribute" => Some((true, true, true)),
        _ => None,
    }
}

/// A `SymbolLit`/`StringLit` argument's method name —
/// `literal_method_name`.
pub(crate) fn literal_method_name(ast: &LoweredAst, id: NodeId) -> Option<String> {
    match ast.get(id) {
        Node::SymbolLit { value, .. } | Node::StringLit { value, .. } => Some(value.clone()),
        _ => None,
    }
}

/// The direct statements of a class-ish body, flattening an IMPLICIT
/// `begin`/`rescue` body the way the reference's `statements_of(BeginNode)`
/// does. An explicit `begin` is a statement of its own and is not flattened:
/// its lowered `BeginRescue` span starts at the `begin` keyword, later than
/// the enclosing construct's start.
fn body_direct_statements(
    ast: &LoweredAst,
    body: &[NodeId],
    owner_start: usize,
) -> Vec<NodeId> {
    if body.len() == 1 {
        let only = body[0];
        if let Node::BeginRescue {
            body: flat,
            main_body,
            ensure_body,
            clauses,
            ..
        } = ast.get(only)
        {
            if ast.get(only).span().0 == owner_start {
                let mut out = main_body.clone();
                for clause in clauses {
                    out.extend_from_slice(&clause.body);
                }
                let consumed = main_body.len()
                    + clauses
                        .iter()
                        .map(|c| c.exceptions.len() + c.body.len())
                        .sum::<usize>();
                let end = flat.len().saturating_sub(ensure_body.len());
                if consumed <= end {
                    out.extend_from_slice(&flat[consumed..end]);
                }
                out.extend_from_slice(ensure_body);
                return out;
            }
        }
    }
    body.to_vec()
}

/// Calls that may define, alias or remove an instance method of the
/// receiverless module — the reference's `ModuleFunctionState::REBINDING_CALLS`.
const MODULE_FUNCTION_REBINDING_CALLS: &[&str] = &[
    "alias_method",
    "define_method",
    "attr",
    "attr_reader",
    "attr_writer",
    "attr_accessor",
    "remove_method",
    "undef_method",
];

/// Port of `ScopeIndexer#record_module_function_names` /
/// `ModuleFunctionState.each_singleton_copy`: a receiverless named
/// `module_function :m` copies the last receiverless `def m` written earlier
/// among the body's direct statements onto the owner's singleton, unless an
/// intervening statement may rebind `m`. The reference writes these only to
/// its singleton def-node table (not `discovered_methods`), so they live in
/// `module_function_singletons` for the project-sidecar suppression.
fn file_named_module_function_copies(
    ast: &LoweredAst,
    cx: &DefCx,
    statements: &[NodeId],
    tables: &mut DefTables,
) {
    if cx.defs_side == DefsSide::Unnameable {
        return;
    }
    let owner = cx.self_prefix();
    if owner.is_empty() || (owner.len() == 1 && owner[0] == ANONYMOUS_META_OWNER) {
        return;
    }
    let key = owner.join("::");
    let mut copies: Vec<String> = Vec::new();
    for &stmt in statements {
        let Node::Call {
            receiver: None,
            method,
            args,
            ..
        } = ast.get(stmt)
        else {
            continue;
        };
        if method != "module_function" || args.is_empty() {
            continue;
        }
        let call_start = ast.get(stmt).span().0;
        let mut in_effect: HashMap<String, bool> = HashMap::new();
        let mut any_name = false;
        for &prior in statements {
            if ast.get(prior).span().1 > call_start {
                continue;
            }
            match ast.get(prior) {
                Node::Definition {
                    name: Some(def_name),
                    is_singleton_class: false,
                    ..
                } => {
                    in_effect.insert(def_name.clone(), true);
                }
                // `def self.x` / `def C.x` / `class <<` do not rebind the
                // receiverless instance method name.
                Node::Definition { .. } => {}
                _ => each_module_function_rebound_name(ast, prior, &mut in_effect, &mut any_name),
            }
        }
        if any_name {
            continue;
        }
        for &arg in args {
            let Some(name) = literal_method_name(ast, arg) else {
                continue;
            };
            if in_effect.get(&name) == Some(&true) {
                copies.push(name);
            }
        }
    }
    if !copies.is_empty() {
        tables
            .module_function_singletons
            .entry(key)
            .or_default()
            .extend(copies);
    }
}

/// `ModuleFunctionState.each_rebound_name`: every instance-method name a
/// statement may rebind on the module, or `any_name` for a non-literal one.
/// Stops at nested class/module/`class <<` bodies and method bodies; a
/// receiverless `def` inside control flow or a block still rebinds.
fn each_module_function_rebound_name(
    ast: &LoweredAst,
    id: NodeId,
    in_effect: &mut HashMap<String, bool>,
    any_name: &mut bool,
) {
    match ast.get(id) {
        Node::ClassDef { .. } | Node::ModuleDef { .. } => {}
        Node::Definition {
            is_singleton_class: true,
            ..
        } => {}
        Node::Definition {
            name: Some(name), ..
        } => {
            in_effect.insert(name.clone(), false);
        }
        Node::Definition { .. } => {}
        Node::Alias { new_name, .. } => match literal_method_name(ast, *new_name) {
            Some(name) => {
                in_effect.insert(name, false);
            }
            None => *any_name = true,
        },
        Node::Call {
            receiver,
            method,
            args,
            ..
        } => {
            let self_or_none = receiver
                .is_none_or(|r| matches!(ast.get(r), Node::SelfExpr { .. }));
            if self_or_none && MODULE_FUNCTION_REBINDING_CALLS.contains(&method.as_str()) {
                let considered = if matches!(method.as_str(), "alias_method" | "define_method") {
                    &args[..args.len().min(1)]
                } else {
                    &args[..]
                };
                for &arg in considered {
                    match literal_method_name(ast, arg) {
                        Some(name) => {
                            in_effect.insert(name.clone(), false);
                            if method.starts_with("attr") {
                                in_effect.insert(format!("{name}="), false);
                            }
                        }
                        None => *any_name = true,
                    }
                }
            }
            let mut children = Vec::new();
            def_walk_children(ast.get(id), &mut children);
            for child in children {
                each_module_function_rebound_name(ast, child, in_effect, any_name);
            }
        }
        node => {
            let mut children = Vec::new();
            def_walk_children(node, &mut children);
            for child in children {
                each_module_function_rebound_name(ast, child, in_effect, any_name);
            }
        }
    }
}

/// The `record_call_node_methods` half of the def walk's CallNode arm: the
/// names `define_method` / `attr_*` / `mattr_*` / `cattr_*` / `class_attribute`
/// / `alias_method` introduce, filed under the current owner. Every recorder
/// declines an empty owner prefix, so the toplevel set is untouched by a bare
/// `attr_reader` at file scope (exactly as the reference's
/// `return if qualified_prefix.empty?`). The `Object` collapse uses the
/// `in_singleton_class` kind the reference assigns these calls — instance
/// unless the position is already singleton-side (an `instance_eval` block
/// stays instance-side for its calls: only `def`/`alias` bind on the
/// singleton there).
fn file_call_methods(
    ast: &LoweredAst,
    cx: &DefCx,
    method: &str,
    receiver: Option<NodeId>,
    args: &[NodeId],
    at: usize,
    tables: &mut DefTables,
) {
    // `X.define_singleton_method(:x)` binds `X.x` — a SINGLETON-kind name the
    // RECEIVER, not the lexical prefix, owns — so it files before the
    // owner-empty early return below (a toplevel `Foo.define_singleton_method`
    // still names `Foo`). A receiverless or `self.` spelling binds the
    // position's self: inside a class body `self` is the class object, so
    // the name lands on the owner's singleton the same way (`discovered_`
    // `singleton_def_nodes[Foo]`, rigor-rs#666). A dynamic receiver names
    // nothing the tables can hold.
    if method == "define_singleton_method" {
        let position_owner: &[String] = match &cx.owner {
            Some(o) => o,
            None => &cx.lexical,
        };
        let position_key: Option<String> = if position_owner.is_empty()
            || (position_owner.len() == 1 && position_owner[0] == ANONYMOUS_META_OWNER)
        {
            None
        } else {
            Some(position_owner.join("::"))
        };
        let owner_key: Option<String> = match receiver {
            Some(r) => match ast.get(r) {
                Node::ConstantRead { name, dynamic_base: false, .. } if !name.is_empty() => {
                    Some(name.strip_prefix("::").unwrap_or(name).to_string())
                }
                Node::SelfExpr { .. } => position_key.clone(),
                _ => None,
            },
            None => position_key,
        };
        if let Some(key) = owner_key {
            if let Some(nm) = args.first().and_then(|a| literal_method_name(ast, *a)) {
                tables.singleton_methods.entry(key).or_default().insert(nm);
            }
        }
        return;
    }
    // rigor-rs#288 — upstream #2975 `record_constant_define_method`:
    // `Other.define_method(:x)` defines `Other#x` whichever class body (or
    // the toplevel) it is written in, the constant resolved as a `class <<
    // Other` operand is. The port files the name under the constant as
    // written AND under every lexical candidate of it (`Foo::Other`, …): a
    // superset of the one owner the reference resolves, so it only ever
    // silences more. It files before the owner-empty return below, since a
    // toplevel `Digest::SHA256.define_method(:x)` still names its receiver.
    // The enclosing owner keeps its own filing further down (the pre-#2975
    // reading, also only a silencer).
    if method == "define_method" {
        if let Some(Node::ConstantRead { name, dynamic_base: false, rooted, .. }) =
            receiver.map(|r| ast.get(r))
        {
            let raw = name.strip_prefix("::").unwrap_or(name);
            if let (false, Some(nm)) =
                (raw.is_empty(), args.first().and_then(|a| literal_method_name(ast, *a)))
            {
                let mut keys = vec![raw.to_string()];
                if !*rooted {
                    for i in 1..=cx.lexical.len() {
                        keys.push(format!("{}::{raw}", cx.lexical[..i].join("::")));
                    }
                }
                for key in keys {
                    tables.macro_methods.entry(key.clone()).or_default().insert(nm.clone());
                    tables.file_methods.entry(key).or_default().insert(nm.clone());
                }
            }
        }
    }
    // Issue #3541 — upstream #3653 `record_sent_constant_define_method`:
    // `Other.send(:define_method, :x) { }` is `Other.define_method(:x) { }`
    // under a literal send, and records `Other#x` the same way. Only a
    // constant receiver records; the `self` form is handled below.
    if matches!(method, "send" | "__send__" | "public_send")
        && args.len() > 1
        && args
            .first()
            .and_then(|&a| literal_method_name(ast, a))
            .as_deref()
            == Some("define_method")
    {
        if let (
            Some(Node::ConstantRead {
                name,
                dynamic_base: false,
                rooted,
                ..
            }),
            Some(nm),
        ) = (
            receiver.map(|r| ast.get(r)),
            args.get(1).and_then(|&a| literal_method_name(ast, a)),
        ) {
            let raw = name.strip_prefix("::").unwrap_or(name);
            if !raw.is_empty() {
                let mut keys = vec![raw.to_string()];
                if !*rooted {
                    for i in 1..=cx.lexical.len() {
                        keys.push(format!("{}::{raw}", cx.lexical[..i].join("::")));
                    }
                }
                for key in keys {
                    tables.macro_methods.entry(key.clone()).or_default().insert(nm.clone());
                    tables.file_methods.entry(key).or_default().insert(nm.clone());
                }
            }
        }
    }
    let owner: &[String] = match &cx.owner {
        Some(o) if o.is_empty() => return,
        Some(o) => o,
        None => &cx.lexical,
    };
    if owner.is_empty() || (owner.len() == 1 && owner[0] == ANONYMOUS_META_OWNER) {
        return;
    }
    let key = owner.join("::");
    // `kind = in_singleton_class ? :singleton : :instance` — the module-attr
    // macros are the exception, recording BOTH kinds so they file under
    // either side (`record_module_attr_methods`). Instance-kind names join
    // BOTH the file's own overlay and the cross-file macro table — unlike a
    // `def`, an accessor survives `subtract_def_methods` unless a project
    // `def` shares its name — and under an `Object` owner they stay
    // bare-callable through `file_toplevel` (the per-file half; the merge
    // adds the cross-file half). Singleton-kind names join
    // `singleton_methods` — the instance tables file them nowhere, but
    // `call.undefined-method`'s singleton arm reads them (rigor-rs#666).
    let singleton_side = cx.in_singleton;
    let self_receiver =
        receiver.is_none_or(|r| matches!(ast.get(r), Node::SelfExpr { .. }));
    let mut file = |name: String, both_kinds: bool| {
        if singleton_side || both_kinds {
            tables
                .singleton_methods
                .entry(key.clone())
                .or_default()
                .insert(name.clone());
        }
        if singleton_side && !both_kinds {
            return;
        }
        tables.macro_methods.entry(key.clone()).or_default().insert(name.clone());
        tables.file_methods.entry(key.clone()).or_default().insert(name.clone());
        if key == "Object" {
            tables.file_toplevel.insert(name.clone());
        }
    };

    if method == "define_method" {
        // `record_define_method` — no receiver check upstream: the call is the
        // macro wherever it appears under a named owner.
        if let Some(name) = args.first().and_then(|a| literal_method_name(ast, *a)) {
            file(name, false);
        }
        return;
    }
    // rigor-rs#1325 — `send(:define_method, :x)` / `__send__(:define_method, :x)`
    // (and `public_send`) on the lexical self records `x` on the side a direct
    // `define_method(:x)` there would (`record_literal_self_definer`). A
    // constant receiver is not a lexical-self definer (the reference keeps
    // firing there).
    if self_receiver
        && matches!(method, "send" | "__send__" | "public_send")
        && args.len() > 1
        && args
            .first()
            .and_then(|&a| literal_method_name(ast, a))
            .as_deref()
            == Some("define_method")
    {
        if let Some(name) = args.get(1).and_then(|&a| literal_method_name(ast, a)) {
            file(name, false);
        }
        return;
    }
    // Forwardable's delegator macros inside a SINGLETON-side body define the
    // delegated names on the class object — `class << self;
    // extend Forwardable; def_delegators :x, :q` makes `Integer.q` — so a
    // literal name there joins the singleton-kind table (the reference reads
    // the extend's module as a naming macro the class << body runs; the
    // `extend Forwardable` itself is not required, the call position is).
    // The INSTANCE side stays untouched: `extend Forwardable;
    // def_delegator :@x, :q` in the class body defines an instance delegate
    // and the reference keeps firing `Integer.q` for it.
    if cx.in_singleton {
        // `def_delegator(accessor, method, ali = method)`: the defined name
        // is the ALIAS when one is given, else the method.
        if matches!(method, "def_delegator" | "def_instance_delegator") {
            let name = args
                .get(2)
                .and_then(|&a| literal_method_name(ast, a))
                .or_else(|| args.get(1).and_then(|&a| literal_method_name(ast, a)));
            if let Some(name) = name {
                file(name, false);
            }
            return;
        }
        if matches!(method, "def_delegators" | "def_instance_delegators") {
            for &arg in args.iter().skip(1) {
                if let Some(name) = literal_method_name(ast, arg) {
                    file(name, false);
                }
            }
            return;
        }
        // Forwardable's `delegate m => a` / `delegate [:m1, :m2] => a` (and
        // the `instance_delegate` twin): the assoc KEYS are the defined
        // names — the argument is the keyword-hash the bare-assoc call
        // argument lowers to (`Node::HashLit`'s paired elements).
        if matches!(method, "delegate" | "instance_delegate") {
            for &arg in args {
                if let Node::HashLit { elements, .. } = ast.get(arg) {
                    for (i, &el) in elements.iter().enumerate() {
                        if i % 2 != 0 {
                            continue; // values, not keys
                        }
                        match ast.get(el) {
                            Node::SymbolLit { value, .. } => file(value.clone(), false),
                            Node::ArrayLit { elements, .. } => {
                                for &m in elements {
                                    if let Node::SymbolLit { value, .. } = ast.get(m) {
                                        file(value.clone(), false);
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            return;
        }
    }
    // Upstream v0.4.5 (#2120, `attr_macro`): an `attr_*` call on the body's
    // self — implicit or `self.` — naming the macro directly or as the literal
    // first argument of `send` / `public_send` / `__send__` declares its
    // members exactly as the receiverless macro does.
    let attr = match method {
        "attr_reader" | "attr_writer" | "attr_accessor" if self_receiver => {
            Some((method.to_string(), args))
        }
        "send" | "public_send" | "__send__" if self_receiver => args
            .first()
            .and_then(|&a| literal_method_name(ast, a))
            .filter(|m| matches!(m.as_str(), "attr_reader" | "attr_writer" | "attr_accessor"))
            .map(|m| (m, &args[1..])),
        _ => None,
    };
    if let Some((macro_name, attr_args)) = attr {
        let reader = macro_name != "attr_writer";
        let writer = macro_name != "attr_reader";
        for &arg in attr_args {
            let Some(base) = literal_method_name(ast, arg) else {
                continue;
            };
            if reader {
                file(base.clone(), false);
            }
            if writer {
                file(format!("{base}="), false);
            }
        }
        return;
    }
    if receiver.is_some() {
        return; // module-attr / `alias_method` are implicit-self macros.
    }
    if let Some((reader, writer, predicate)) = module_attr_shape(method) {
        for &arg in args {
            let Some(base) = literal_method_name(ast, arg) else {
                continue;
            };
            if reader {
                file(base.clone(), true);
            }
            if writer {
                file(format!("{base}="), true);
            }
            if predicate {
                file(format!("{base}?"), true);
            }
        }
        return;
    }
    // `record_alias_method_call` — `alias_method :new, :old` registers the NEW
    // name as a call-introduced method (the `alias` keyword is a different
    // node kind the lowered tree does not preserve as a call). When `old` is
    // a `def`, `apply_alias_def_nodes` gives the new name `old`'s def node —
    // which `subtract_def_methods` strips cross-file — so the pair is queued
    // for resolution against the COMPLETE per-file def table.
    if method == "alias_method" {
        let mut names = args.iter().filter_map(|a| literal_method_name(ast, *a));
        if let (Some(new), Some(old)) = (names.next(), names.next()) {
            if singleton_side {
                tables.singleton_methods.entry(key.clone()).or_default().insert(new);
            } else {
                tables.macro_methods.entry(key.clone()).or_default().insert(new.clone());
                tables.file_methods.entry(key.clone()).or_default().insert(new.clone());
                if key == "Object" {
                    tables.file_toplevel.insert(new.clone());
                }
                tables.pending_aliases.push((key.clone(), new, old, at));
            }
        }
    }
}

/// The `class << <expr>` body's def-owner prefix — `singleton_body_prefix` /
/// `singleton_class_prefix`. `class << self` names the enclosing self's
/// prefix; `class << Const` resolves like an eval receiver; `self::X` keeps
/// the enclosing-self + tail resolution (declining under an unnameable self);
/// anything else (`class << obj`, `class << expr()`) names nothing.
fn singleton_operand_prefix(
    ast: &LoweredAst,
    operand: Option<NodeId>,
    cx: &DefCx,
    declared: &DeclaredNames,
) -> Vec<String> {
    let Some(op) = operand else {
        return Vec::new();
    };
    match ast.get(op) {
        Node::SelfExpr { .. } => cx.self_prefix(),
        Node::ConstantRead {
            name,
            self_anchored: true,
            ..
        } => {
            let self_prefix = cx.self_prefix();
            if cx.singleton_cref && self_prefix.is_empty() {
                Vec::new()
            } else {
                let mut prefix = self_prefix;
                prefix.extend(name.split("::").map(str::to_string));
                collapse_object_owner(prefix)
            }
        }
        Node::ConstantRead {
            name,
            dynamic_base: false,
            rooted,
            ..
        } => eval_const_prefix(name, *rooted, &cx.lexical, declared),
        _ => Vec::new(),
    }
}

/// `eval_receiver_prefix`: the owner a `*eval`/`*exec` block rebinds `self`
/// to. `None` when the receiver names nothing the file can see (a local, a
/// call result, a dynamic constant) — the block's defs then file NOWHERE, not
/// toplevel.
fn eval_receiver_prefix(
    ast: &LoweredAst,
    receiver: Option<NodeId>,
    self_prefix: &[String],
    lexical: &[String],
    unnameable: bool,
    declared: &DeclaredNames,
) -> Option<Vec<String>> {
    // `return self_prefix if receiver.nil? || receiver.is_a?(SelfNode)` — a
    // BARE `class_eval` keeps the enclosing self exactly like `self.class_eval`
    // (`Object.class_eval { class_eval { def m } }` still lands on `Object`,
    // while the same bare eval at toplevel names nothing and files nowhere).
    let Some(receiver) = receiver else {
        return Some(self_prefix.to_vec());
    };
    match ast.get(receiver) {
        Node::SelfExpr { .. } => Some(self_prefix.to_vec()),
        Node::ConstantRead {
            name,
            self_anchored: true,
            ..
        } => {
            // `self::Foo` names the enclosing self's path; when that self is
            // unnameable the read raises at runtime, so the receiver declines.
            if unnameable {
                None
            } else {
                let mut prefix = self_prefix.to_vec();
                prefix.extend(name.split("::").map(str::to_string));
                Some(collapse_object_owner(prefix))
            }
        }
        Node::ConstantRead {
            name,
            dynamic_base: false,
            rooted,
            ..
        } => Some(eval_const_prefix(name, *rooted, lexical, declared)),
        _ => None,
    }
}

/// The constant-receiver tail of `eval_receiver_prefix` —
/// `eval_constant_receiver_prefix`. `rendered` is already the lenient name.
/// `rooted` is `Source::ConstantPath.rooted?`: a `::`-rooted spelling names
/// the TOP LEVEL — `::B` inside `class A::B` is still `B` — so the root check
/// precedes BOTH the self-reopen shortcut and the lexical walk (the reference
/// checks `rooted?(path_node)` first; [`Node::ConstantRead`] carries the flag
/// the `::` spelling lowered with). A receiver spelling the lexically
/// enclosing class keeps the enclosing prefix; otherwise the first
/// `<nesting>::<first segment>` the file's own declared constants answer,
/// innermost first, wins — falling back to the name as written (never a
/// lexical guess).
fn eval_const_prefix(
    rendered: &str,
    rooted: bool,
    lexical: &[String],
    declared: &DeclaredNames,
) -> Vec<String> {
    let segments: Vec<&str> = rendered.split("::").collect();
    if rooted || lexical.is_empty() {
        return segments.iter().map(|s| (*s).to_string()).collect();
    }
    if lexical.last().map(String::as_str) == Some(rendered) {
        return lexical.to_vec();
    }
    // `lexical_nesting_for_prefix`: innermost rung first — for ["M", "A::B"]
    // the rungs are "M::A::B" then "M".
    for n in (1..=lexical.len()).rev() {
        let entry = lexical[..n].join("::");
        let candidate = format!("{entry}::{}", segments[0]);
        if declared.contains(candidate.as_str()) {
            let mut prefix: Vec<String> = candidate.split("::").map(str::to_string).collect();
            prefix.extend(segments[1..].iter().map(|s| (*s).to_string()));
            return prefix;
        }
    }
    segments.iter().map(|s| (*s).to_string()).collect()
}

/// `collapse_object_owner` — a `self::`-anchored receiver under `Object`
/// drops the `Object` segment (`Object`'s constants ARE the toplevel
/// constants).
fn collapse_object_owner(prefix: Vec<String>) -> Vec<String> {
    if prefix.first().map(String::as_str) == Some("Object") {
        prefix[1..].to_vec()
    } else {
        prefix
    }
}

/// `meta_new_call?`: `Class.new`/`Module.new`/`Struct.new`/`Data.define` on
/// the bare constant receiver — a dynamic (`expr::Class`) or `self::`-rooted
/// base does not name the factory, matching the reference's constant-receiver
/// requirement.
pub(crate) fn is_meta_new_call(ast: &LoweredAst, receiver: Option<NodeId>, method: &str) -> bool {
    let Some(recv) = receiver else {
        return false;
    };
    let Node::ConstantRead {
        name,
        dynamic_base: false,
        self_anchored: false,
        ..
    } = ast.get(recv)
    else {
        return false;
    };
    META_NEW_SELECTORS
        .iter()
        .any(|&(k, m)| k == name.as_str() && m == method)
}

/// `meta_new_rvalue`: the write-target recognition for `K = Class.new do …
/// end`. The reference accepts a direct factory call, a `K = K || Factory`
/// fallback (`Left or SameConst` — Prism `||`), and a repeated receiverful
/// `.freeze` tail (`K = Class.new { }.freeze.freeze`). Returns the factory
/// CALL's id so the arm can split receiver/args (enclosing context) from the
/// block (the written owner).
fn meta_new_rvalue(ast: &LoweredAst, write_name: &str, value: NodeId) -> Option<NodeId> {
    let value = meta_new_unwrap(ast, write_name, value);
    let Node::Call {
        receiver,
        method,
        block_span,
        ..
    } = ast.get(value)
    else {
        return None;
    };
    if block_span.is_some() && is_meta_new_call(ast, *receiver, method) {
        Some(value)
    } else {
        None
    }
}

/// `meta_new_constant_rvalue?` — whether `K = <rvalue>` binds a class at all
/// (rigor-rs#672): the four factory forms behind the same `K = K || …` and
/// `.freeze` unwraps [`meta_new_rvalue`] applies, WITHOUT its block
/// requirement — the reference registers the constant in `discovered_classes`
/// for a block-less `K = Struct.new(:x)` too
/// (`record_class_new_constant_decl`, `scope_indexer.rb:13196`), and
/// `class_known_to_scope?` consults that table for `is_a?(::K)` operands.
pub(crate) fn meta_new_class_rvalue(ast: &LoweredAst, write_name: &str, value: NodeId) -> bool {
    match ast.get(meta_new_unwrap(ast, write_name, value)) {
        Node::Call {
            receiver, method, ..
        } => is_meta_new_call(ast, *receiver, method),
        _ => false,
    }
}

/// The `K = K || <factory>` and repeated receiverful `.freeze` tail unwraps
/// both meta-new recognisers share.
fn meta_new_unwrap(ast: &LoweredAst, write_name: &str, mut value: NodeId) -> NodeId {
    if let Node::Logical {
        left,
        right,
        is_and: false,
        ..
    } = ast.get(value)
    {
        if let Node::ConstantRead {
            name,
            dynamic_base: false,
            self_anchored: false,
            ..
        } = ast.get(*left)
        {
            if name == write_name {
                value = *right;
            }
        }
    }
    loop {
        match ast.get(value) {
            Node::Call {
                receiver: Some(recv),
                method,
                args,
                block_body,
                ..
            } if method == "freeze" && args.is_empty() && block_body.is_empty() => {
                value = *recv;
            }
            _ => break,
        }
    }
    value
}

/// `qualify` for an already-segmented write target: `K =` inside `Outer`
/// names `Outer::K`.
fn qualify_vec(lexical: &[String], name: &str) -> Vec<String> {
    let mut out = lexical.to_vec();
    out.extend(name.split("::").map(str::to_string));
    out
}

/// A span-indexed context transformer for the orphan post-pass: each variant
/// is the arena-side residue of one [`walk_defs`] arm, recovered by span
/// containment instead of child edges.
enum DefFrame {
    /// `class`/`module` header — `decl_body_cx`: pushes the path onto
    /// `lexical`, RESETS it when `::`-rooted, or rides the rebound self when
    /// `self::`-anchored.
    Cref {
        name: String,
        rooted: bool,
        self_anchored: bool,
    },
    /// `class << <operand>` — singleton context for the body; a `def` inside
    /// the OPERAND's span keeps the enclosing context instead.
    SingletonBody {
        operand: Option<NodeId>,
        operand_span: Option<Span>,
    },
    /// A `*eval`/`*exec` literal-block body — rebinds `self` to the receiver.
    EvalBody {
        receiver: Option<NodeId>,
        method: String,
        block: Span,
    },
    /// An anonymous `Class.new`/`Module.new`/`Struct.new`/`Data.define`
    /// literal-block body — defs stay toplevel (`ANONYMOUS_META_OWNER`).
    MetaBlock { call: NodeId, block: Span },
    /// `K = Class.new { … }` — the block's defs belong to `K`, not the
    /// anonymous owner; shadows the [`DefFrame::MetaBlock`] for the same call.
    MetaWrite { name: String, block: Span, call: NodeId },
    /// Any `def` subtree — the reference's DefNode arm never descends, so a
    /// def ANYWHERE inside another def's span files nowhere.
    DefBody,
}

/// Blocking-1 post-pass — file every `Definition` node lowered into the arena
/// but never reached by [`walk_defs`]'s edge following. The reference's
/// `compact_child_nodes` traversal reaches EVERY Prism child; the lowered
/// tree's recoverable-child list omits positions the lowering keeps outside
/// its child slots — range endpoints, `def` receiver expressions, parameter
/// defaults, dynamic constant-path parents — so a `def` in one of those
/// positions silently vanished from every def table (issue #141 blocker 1).
/// The context that `walk_defs` would have built is recovered SPAN-WISE: the
/// context-shaping ancestors of a `def` are exactly the nodes whose spans
/// strictly contain it, applied outermost-first.
pub(crate) fn file_orphan_defs(
    ast: &LoweredAst,
    declared: &DeclaredNames,
    visited: &HashSet<NodeId>,
    tables: &mut DefTables,
) {
    // Frame collection — one arena pass. `(outer span for containment and
    // outermost-first ordering, transform)`.
    let mut frames: Vec<(Span, DefFrame)> = Vec::new();
    let mut orphans: Vec<NodeId> = Vec::new();
    for (id, node) in ast.iter() {
        match node {
            Node::ClassDef {
                name,
                rooted,
                self_anchored,
                ..
            }
            | Node::ModuleDef {
                name,
                rooted,
                self_anchored,
                ..
            } if !name.is_empty() =>
            {
                frames.push((
                    node.span(),
                    DefFrame::Cref {
                        name: name.clone(),
                        rooted: *rooted,
                        self_anchored: *self_anchored,
                    },
                ));
            }
            Node::Definition {
                is_singleton_class: true,
                singleton_operand,
                ..
            } => {
                let operand_span = singleton_operand.map(|op| ast.get(op).span());
                frames.push((
                    node.span(),
                    DefFrame::SingletonBody {
                        operand: *singleton_operand,
                        operand_span,
                    },
                ));
            }
            Node::Definition { .. } => {
                frames.push((node.span(), DefFrame::DefBody));
                if !visited.contains(&id) {
                    orphans.push(id);
                }
            }
            Node::Call {
                receiver,
                method,
                block_span: Some(block),
                ..
            } => {
                if RECEIVER_EVAL_METHODS.contains(&method.as_str()) {
                    frames.push((
                        node.span(),
                        DefFrame::EvalBody {
                            receiver: *receiver,
                            method: method.clone(),
                            block: *block,
                        },
                    ));
                } else if is_meta_new_call(ast, *receiver, method) {
                    frames.push((
                        node.span(),
                        DefFrame::MetaBlock {
                            call: id,
                            block: *block,
                        },
                    ));
                }
            }
            Node::ConstantWrite { name, value, .. } => {
                if let Some(call_id) = meta_new_rvalue(ast, name, *value) {
                    if let Node::Call {
                        block_span: Some(block),
                        ..
                    } = ast.get(call_id)
                    {
                        frames.push((
                            node.span(),
                            DefFrame::MetaWrite {
                                name: name.clone(),
                                block: *block,
                                call: call_id,
                            },
                        ));
                    }
                }
            }
            _ => {}
        }
    }
    if orphans.is_empty() {
        return;
    }
    let contains = |outer: Span, inner: Span| outer.0 <= inner.0 && inner.1 <= outer.1;
    for id in orphans {
        let Node::Definition {
            name,
            receiver_def_name,
            singleton_name,
            def_receiver_path,
            param_span,
            body,
            ..
        } = ast.get(id)
        else {
            unreachable!("orphans only collects Definition nodes");
        };
        let reader = param_span.is_none()
            && body.len() == 1
            && matches!(
                ast.get(body[0]),
                Node::VariableRead { name, .. }
                    if name.starts_with('@') && !name.starts_with("@@")
            );
        let dspan = ast.get(id).span();
        let mut enclosing: Vec<&(Span, DefFrame)> = frames
            .iter()
            .filter(|(outer, _)| *outer != dspan && contains(*outer, dspan))
            .collect();
        // Outermost-first: earlier start wins; equal starts take the LARGER
        // end (a strictly containing span always starts no later and ends no
        // sooner than its interior).
        enclosing.sort_by_key(|(outer, _)| (outer.0, std::cmp::Reverse(outer.1)));
        // A def anywhere inside another def's subtree files nowhere — the
        // reference's DefNode arm returns without walking children.
        if enclosing
            .iter()
            .any(|(_, k)| matches!(k, DefFrame::DefBody))
        {
            continue;
        }
        let mut cx = def_root_cx();
        // Constant writes whose meta-call frame is shadowed — applying the
        // `K =` owner instead of the anonymous factory's.
        let mut meta_writes: HashSet<NodeId> = HashSet::new();
        for (_, kind) in enclosing {
            match kind {
                DefFrame::DefBody => unreachable!("def-in-def filtered above"),
                DefFrame::Cref {
                    name,
                    rooted,
                    self_anchored,
                } => {
                    cx = decl_body_cx(&cx, name, *rooted, *self_anchored);
                }
                DefFrame::SingletonBody {
                    operand,
                    operand_span,
                } => {
                    if operand_span.is_some_and(|s| contains(s, dspan)) {
                        continue; // a def in the operand keeps the enclosing cx.
                    }
                    let prefix = singleton_operand_prefix(ast, *operand, &cx, declared);
                    cx = DefCx {
                        lexical: cx.lexical.clone(),
                        owner: Some(prefix),
                        in_singleton: true,
                        singleton_cref: true,
                        defs_side: DefsSide::Singleton,
                    };
                }
                DefFrame::EvalBody {
                    receiver,
                    method,
                    block,
                } => {
                    if !contains(*block, dspan) {
                        continue; // receiver/args keep the enclosing cx.
                    }
                    let self_prefix = cx.self_prefix();
                    let unnameable = cx.in_singleton
                        || cx.owner.as_ref().is_some_and(|o| o.is_empty())
                        || (cx.singleton_cref && self_prefix.is_empty());
                    let eval_prefix = eval_receiver_prefix(
                        ast,
                        *receiver,
                        &self_prefix,
                        &cx.lexical,
                        unnameable,
                        declared,
                    )
                    .unwrap_or_default();
                    let named = receiver
                        .is_some_and(|r| !matches!(ast.get(r), Node::SelfExpr { .. }));
                    let is_instance_eval = INSTANCE_EVAL_METHODS.contains(&method.as_str());
                    let in_singleton_child = cx.in_singleton && !named;
                    let defs_side = if is_instance_eval && cx.in_singleton && !named {
                        DefsSide::Unnameable
                    } else if is_instance_eval || in_singleton_child {
                        DefsSide::Singleton
                    } else {
                        DefsSide::Instance
                    };
                    cx = DefCx {
                        lexical: cx.lexical.clone(),
                        owner: Some(eval_prefix),
                        in_singleton: in_singleton_child,
                        singleton_cref: cx.singleton_cref,
                        defs_side,
                    };
                }
                DefFrame::MetaWrite { name, block, call } => {
                    if !contains(*block, dspan) {
                        continue;
                    }
                    let body_owner = if cx.singleton_cref {
                        Vec::new()
                    } else {
                        qualify_vec(&cx.lexical, name)
                    };
                    meta_writes.insert(*call);
                    cx = DefCx {
                        lexical: cx.lexical.clone(),
                        owner: Some(body_owner),
                        in_singleton: false,
                        singleton_cref: cx.singleton_cref,
                        defs_side: DefsSide::Instance,
                    };
                }
                DefFrame::MetaBlock { call, block } => {
                    if meta_writes.contains(call) || !contains(*block, dspan) {
                        continue;
                    }
                    cx = DefCx {
                        lexical: cx.lexical.clone(),
                        owner: Some(vec![ANONYMOUS_META_OWNER.to_string()]),
                        in_singleton: false,
                        singleton_cref: cx.singleton_cref,
                        defs_side: DefsSide::Instance,
                    };
                }
            }
        }
        file_def(
            &cx,
            name.as_deref(),
            receiver_def_name.as_deref(),
            singleton_name.as_deref(),
            def_receiver_path.as_deref(),
            def_site(ast, id),
            Some(reader),
            tables,
        );
    }
}

/// Every child id the generic walk descends — the lowered tree's recoverable
/// children for the variants that do not get a dedicated arm. Mirrors the
/// reference's `node.compact_child_nodes.each` fallback: anything it does not
/// explicitly context-shift keeps the enclosing context.
pub(super) fn def_walk_children(node: &Node, out: &mut Vec<NodeId>) {
    match node {
        Node::Program { body, .. } | Node::Statements { body, .. } => {
            out.extend_from_slice(body);
        }
        Node::LocalVariableWrite { value, .. }
        | Node::LocalVariableOpWrite { value, .. }
        | Node::VariableWrite { value, .. }
        | Node::InstanceVariableWrite { value, .. } => out.push(*value),
        Node::MultiWrite {
            value, target_exprs, ..
        } => {
            out.push(*value);
            out.extend_from_slice(target_exprs);
        }
        Node::IndexWrite {
            receiver,
            indices,
            value,
            ..
        } => {
            out.extend(receiver.iter().copied());
            out.extend_from_slice(indices);
            out.push(*value);
        }
        Node::AttrWrite {
            receiver, value, ..
        } => {
            out.extend(receiver.iter().copied());
            out.push(*value);
        }
        Node::InterpolatedString { parts, .. } | Node::InterpolatedSymbol { parts, .. } => {
            out.extend_from_slice(parts);
        }
        Node::Call {
            receiver,
            args,
            block_body,
            ..
        } => {
            if let Some(r) = receiver {
                out.push(*r);
            }
            out.extend_from_slice(args);
            out.extend_from_slice(block_body);
        }
        Node::Definition { body, .. }
        | Node::ClassDef { body, .. }
        | Node::ModuleDef { body, .. } => out.extend_from_slice(body),
        Node::If {
            predicate,
            then_body,
            else_body,
            ..
        } => {
            out.push(*predicate);
            out.extend_from_slice(then_body);
            out.extend_from_slice(else_body);
        }
        Node::Case {
            predicate,
            branches,
            else_body,
            ..
        } => {
            if let Some(p) = predicate {
                out.push(*p);
            }
            out.extend_from_slice(branches);
            out.extend_from_slice(else_body);
        }
        Node::When {
            conditions, body, ..
        } => {
            out.extend_from_slice(conditions);
            out.extend_from_slice(body);
        }
        Node::Loop {
            predicate, body, ..
        } => {
            if let Some(p) = predicate {
                out.push(*p);
            }
            out.extend_from_slice(body);
        }
        // `body` is the flat superset: the protected statements
        // (`main_body`), every rescue clause's exceptions and statements,
        // the `else` and the `ensure` all ride it. Descending the views as
        // well visited each section twice — ×2 per nesting level
        // (rigor-rs#963).
        Node::BeginRescue { body, .. } => out.extend_from_slice(body),
        Node::Lambda { body, .. } | Node::Return { values: body, .. } => {
            out.extend_from_slice(body);
        }
        Node::Logical { left, right, .. } => {
            out.push(*left);
            out.push(*right);
        }
        Node::ArrayLit { elements, .. } | Node::HashLit { elements, .. } => {
            out.extend_from_slice(elements);
        }
        _ => {}
    }
}

/// The file's own qualified constant-name census —
/// `eval_file_declared_names` (`collect_declared_constant_names`): every
/// `class`/`module` header and `CONST =` write's qualified name, keyed so
/// `eval_const_prefix` can tell `<nesting>::X` resolvable rungs from
/// as-written guesses. `def` bodies are skipped (a constant declaration
/// inside one is a SyntaxError); bare declarations under an unnameable cref
/// (`class <<`, anonymous factory blocks) name nothing, while explicit-base
/// paths still re-anchor lexically.
///
/// Membership is queried by `&str` only. `add_declared_name` inserts every
/// enclosing prefix of a decl path, which as a string set hashed O(n²)
/// bytes for a depth-n header (rigor-rs#657, then still ~a quarter of a
/// 20k-deep `sig-gen` run — rigor-rs#914); the census is a [`NameTrie`]
/// instead, and the walk carries the trie node of its lexical prefix, so
/// each decl hashes only its own segments.
pub(crate) fn collect_declared_names(ast: &LoweredAst) -> DeclaredNames {
    let mut out = DeclaredNames::default();
    collect_declared_names_at(ast, ast.root(), NameTrie::ROOT, false, &mut out);
    out
}

/// The declared-name census — prefix-closed, `contains(&str)`-exact.
pub(crate) type DeclaredNames = NameTrie;

/// The walk's lexical prefix is the trie node `prefix` (the segment path
/// `qualified_prefix` spells), so `add_declared_name(prefix + name)` and the
/// child's own prefix are one [`NameTrie::insert_under`] of `name`'s
/// segments — never a re-join of the whole nesting.
fn collect_declared_names_at(
    ast: &LoweredAst,
    node: NodeId,
    prefix: NameNode,
    unnameable_cref: bool,
    out: &mut DeclaredNames,
) {
    match ast.get(node) {
        Node::ClassDef {
            name,
            rooted,
            self_anchored,
            body,
            ..
        }
        | Node::ModuleDef {
            name,
            rooted,
            self_anchored,
            body,
            ..
        } => {
            if name.is_empty() {
                for &child in body {
                    collect_declared_names_at(ast, child, prefix, unnameable_cref, out);
                }
                return;
            }
            // `declared_constant_path_prefix`: a `::`-rooted header re-anchors
            // at the top level (always named, even below an unnameable cref);
            // a bare or `self::` header under an unnameable cref names NOTHING
            // (nil — the body keeps the enclosing prefix); every other path
            // qualifies lexically.
            let declines =
                !*rooted && unnameable_cref && (*self_anchored || !name.contains("::"));
            let child_prefix = if declines {
                prefix
            } else {
                let base = if *rooted { NameTrie::ROOT } else { prefix };
                out.insert_under(base, name.split("::"))
            };
            for &child in body {
                collect_declared_names_at(ast, child, child_prefix, unnameable_cref, out);
            }
        }
        Node::Definition {
            is_singleton_class: true,
            singleton_operand,
            body,
            ..
        } => {
            // `class <<` — the operand is inspected; the body's cref is the
            // unnameable singleton.
            if let Some(op) = singleton_operand {
                collect_declared_names_at(ast, *op, prefix, unnameable_cref, out);
            }
            for &child in body {
                collect_declared_names_at(ast, child, prefix, true, out);
            }
        }
        Node::Definition { .. } => {} // a `def` body cannot declare constants.
        Node::ConstantWrite { name, value, .. } => {
            if !unnameable_cref && !name.is_empty() {
                out.insert_under(prefix, name.split("::"));
            }
            if let Some(call_id) = meta_new_rvalue(ast, name, *value) {
                // `collect_rvalue_declared_names`: the factory's non-block
                // children keep the enclosing context; the block's cref is the
                // written class.
                if let Node::Call {
                    receiver,
                    args,
                    block_body,
                    ..
                } = ast.get(call_id)
                {
                    if let Some(r) = receiver {
                        collect_declared_names_at(ast, *r, prefix, unnameable_cref, out);
                    }
                    for &arg in args {
                        collect_declared_names_at(ast, arg, prefix, unnameable_cref, out);
                    }
                    // The block's prefix node, created WITHOUT declaring it:
                    // an empty `name` was not inserted above, and only a decl
                    // inside the block makes it (and its prefixes) members.
                    let block_prefix = if unnameable_cref {
                        prefix
                    } else {
                        out.node_under(prefix, name.split("::"))
                    };
                    for &child in block_body {
                        collect_declared_names_at(ast, child, block_prefix, unnameable_cref, out);
                    }
                }
            } else {
                collect_declared_names_at(ast, *value, prefix, unnameable_cref, out);
            }
        }
        Node::Call {
            receiver,
            method,
            args,
            block_body,
            block_span,
            ..
        } if block_span.is_some() && is_meta_new_call(ast, *receiver, method) => {
            // `collect_declared_anonymous_factory?`: an anonymous factory's
            // non-block children keep context; the block's cref is the
            // unnameable anonymous class.
            if let Some(r) = receiver {
                collect_declared_names_at(ast, *r, prefix, unnameable_cref, out);
            }
            for &arg in args {
                collect_declared_names_at(ast, arg, prefix, unnameable_cref, out);
            }
            for &child in block_body {
                collect_declared_names_at(ast, child, prefix, true, out);
            }
        }
        node => {
            let mut children = Vec::new();
            def_walk_children(node, &mut children);
            for child in children {
                collect_declared_names_at(ast, child, prefix, unnameable_cref, out);
            }
        }
    }
}

/// `collect_class_decls`'s constant-write arm (`record_class_new_constant_decl`,
/// scope_indexer.rb:13196) as a whole-AST census — the `discovered_classes`
/// table `class_known_to_scope?` consults for `is_a?(::Foo)`-family operands
/// (rigor-rs#672). Records the qualified name of every constant write whose
/// rvalue is a meta-new factory — `Foo = Struct.new`, `Foo ||= …`,
/// `::Foo = …`, `M::Foo = …`, `self::Foo = …` — at ANY position (the
/// reference descends `def`s, blocks, modifiers and `case` arms alike).
///
/// The walk carries `collect_class_decls`'s dual context on the [`DefCx`]
/// chassis: `lexical` is `qualified_prefix`, `owner` is `self_prefix` —
/// the rebound self a `C.class_eval { … }` or `K = Class.new { … }` block
/// sets, `Some([])` under `class <<` — and `singleton_cref` marks `class <<`
/// bodies and unnameable-cref decls.
pub(crate) fn collect_meta_new_writes(
    ast: &LoweredAst,
    declared: &DeclaredNames,
    decls: &mut Vec<String>,
    out: &mut Vec<String>,
) {
    // `UnmodeledWrite` markers are arena siblings — the tree they describe is
    // the `Statements{Recovered}` carrier at the SAME span — so the walk
    // resolves each against the context it finds that span under.
    let mut markers: HashMap<rigor_parse::Span, Vec<String>> = HashMap::new();
    for (_, n) in ast.iter() {
        if let Node::UnmodeledWrite {
            meta_new_const: Some(written),
            span,
            ..
        } = n
        {
            markers.entry(*span).or_default().push(written.clone());
        }
    }
    let mut resolved = HashSet::new();
    let mut walked = HashSet::new();
    meta_new_walk(
        ast,
        declared,
        ast.root(),
        &def_root_cx(),
        &markers,
        &mut resolved,
        &mut walked,
        decls,
        out,
    );
}

#[allow(clippy::too_many_arguments)]
fn meta_new_walk(
    ast: &LoweredAst,
    declared: &DeclaredNames,
    node: NodeId,
    cx: &DefCx,
    markers: &HashMap<rigor_parse::Span, Vec<String>>,
    resolved: &mut HashSet<rigor_parse::Span>,
    walked: &mut HashSet<NodeId>,
    decls: &mut Vec<String>,
    out: &mut Vec<String>,
) {
    // A node reaches the walk once — the marker arm's `meta_self` descent
    // files its factory child here so the generic arm does not also walk
    // the block under the LEXICAL context.
    if !walked.insert(node) {
        return;
    }
    let n = ast.get(node);
    if let Some(writes) = markers.get(&n.span()) {
        // First visited wins — a node sharing the marker's span is inside the
        // same context region as the write itself.
        if resolved.insert(n.span()) {
            for written in writes {
                if let Some(q) = meta_new_write_qname(cx, written) {
                    out.push(q);
                }
                // `collect_meta_new_constant_decls?` for the OR/PATH write
                // forms `meta_new_block_call` also covers: `Foo ||= X`,
                // `M::Foo = X`, `::Foo = X`, `self::Foo = X` blocks rebind
                // self to the write's own qualified name (`[]` under an
                // unnameable cref). The factory call lives inside this
                // node's `Statements{Recovered}` children.
                let mut children = Vec::new();
                def_walk_children(n, &mut children);
                for child in children {
                    if let Some(call_id) =
                        meta_new_rvalue(ast, written.trim_start_matches("::"), child)
                    {
                        // The carrier's generic descent reaches this call
                        // next — skip it there or the block body would ALSO
                        // walk under the lexical context.
                        walked.insert(call_id);
                        meta_new_block_walk(
                            ast, declared, call_id, cx,
                            meta_new_write_qname(cx, written).unwrap_or_default(),
                            markers, resolved, walked, decls, out,
                        );
                    }
                }
            }
        }
    }
    match n {
        Node::ClassDef {
            name,
            rooted,
            self_anchored,
            body,
            ..
        }
        | Node::ModuleDef {
            name,
            rooted,
            self_anchored,
            body,
            ..
        } => {
            if name.is_empty() {
                for &child in body {
                    meta_new_walk(ast, declared, child, cx, markers, resolved, walked, decls, out);
                }
                return;
            }
            // `collect_decl_body?` — the body walks under the header's
            // `declaration_prefix` (`[]` under an unnameable cref), the
            // `self_prefix` resets to nil, `singleton_cref` becomes
            // `child_cref` — exactly `decl_body_cx`'s answer.
            let inner = decl_body_cx(cx, name, *rooted, *self_anchored);
            // `collect_decl_body?` — the header registers ITS qualified name
            // in `discovered_classes` when nameable (`singleton_cref` IS
            // `child_cref`, and `lexical` is `[]` under it).
            if !inner.singleton_cref && !inner.lexical.is_empty() {
                decls.push(inner.lexical.join("::"));
            }
            for &child in body {
                meta_new_walk(ast, declared, child, &inner, markers, resolved, walked, decls, out);
            }
        }
        Node::Definition {
            is_singleton_class: true,
            singleton_operand,
            body,
            ..
        } => {
            // `class << <expr>` — the operand evaluates in the ENCLOSING cref;
            // the body's `self_prefix` is EMPTY_PREFIX and `singleton_cref`
            // becomes true.
            if let Some(op) = singleton_operand {
                meta_new_walk(ast, declared, *op, cx, markers, resolved, walked, decls, out);
            }
            let inner = DefCx {
                lexical: cx.lexical.clone(),
                owner: Some(Vec::new()),
                in_singleton: true,
                singleton_cref: true,
                defs_side: cx.defs_side,
            };
            for &child in body {
                meta_new_walk(ast, declared, child, &inner, markers, resolved, walked, decls, out);
            }
        }
        Node::Call {
            receiver,
            method,
            args,
            block_body,
            block_span,
            ..
        } => {
            // `collect_eval_class_decls?` — a `RECEIVER_EVAL_CALLS` literal
            // block: receiver and args evaluate in the enclosing context;
            // the body's self rebinds to `eval_receiver_prefix`.
            if block_span.is_some() && RECEIVER_EVAL_METHODS.contains(&method.as_str()) {
                if let Some(r) = receiver {
                    meta_new_walk(ast, declared, *r, cx, markers, resolved, walked, decls, out);
                }
                for &arg in args {
                    meta_new_walk(ast, declared, arg, cx, markers, resolved, walked, decls, out);
                }
                let self_prefix = cx.self_prefix();
                let unnameable = cx.in_singleton
                    || cx.owner.as_ref().is_some_and(|o| o.is_empty())
                    || (cx.singleton_cref && self_prefix.is_empty());
                let eval_prefix = eval_receiver_prefix(
                    ast,
                    *receiver,
                    &self_prefix,
                    &cx.lexical,
                    unnameable,
                    declared,
                )
                .unwrap_or_default();
                let named =
                    receiver.is_some_and(|r| !matches!(ast.get(r), Node::SelfExpr { .. }));
                let inner = DefCx {
                    lexical: cx.lexical.clone(),
                    owner: Some(eval_prefix),
                    in_singleton: cx.in_singleton && !named,
                    singleton_cref: cx.singleton_cref,
                    defs_side: cx.defs_side,
                };
                for &child in block_body {
                    meta_new_walk(ast, declared, child, &inner, markers, resolved, walked, decls, out);
                }
                return;
            }
            let mut children = Vec::new();
            def_walk_children(n, &mut children);
            for child in children {
                meta_new_walk(ast, declared, child, cx, markers, resolved, walked, decls, out);
            }
        }
        Node::ConstantWrite { name, value, .. } => {
            // `record_class_new_constant_decl` — a plain `K =` write is
            // never a PATH target, so under an unnameable cref
            // `meta_new_path_target_nameable?` declines it outright.
            if !cx.singleton_cref && meta_new_class_rvalue(ast, name, *value) {
                out.push(qualify_vec(&cx.lexical, name).join("::"));
            }
            // `collect_meta_new_constant_decls?` — a `K = <factory> do …`
            // block's self is the class the write names (`[]` under an
            // unnameable cref); the cref stays lexical.
            if let Some(call_id) = meta_new_rvalue(ast, name, *value) {
                let Node::Call {
                    receiver,
                    args,
                    block_body,
                    ..
                } = ast.get(call_id)
                else {
                    unreachable!("meta_new_rvalue only returns calls");
                };
                if let Some(r) = receiver {
                    meta_new_walk(ast, declared, *r, cx, markers, resolved, walked, decls, out);
                }
                for &arg in args {
                    meta_new_walk(ast, declared, arg, cx, markers, resolved, walked, decls, out);
                }
                let meta_self = if cx.singleton_cref {
                    Vec::new()
                } else {
                    qualify_vec(&cx.lexical, name)
                };
                let inner = DefCx {
                    lexical: cx.lexical.clone(),
                    owner: Some(meta_self),
                    in_singleton: false,
                    singleton_cref: cx.singleton_cref,
                    defs_side: cx.defs_side,
                };
                for &child in block_body {
                    meta_new_walk(ast, declared, child, &inner, markers, resolved, walked, decls, out);
                }
            } else {
                meta_new_walk(ast, declared, *value, cx, markers, resolved, walked, decls, out);
            }
        }
        node => {
            let mut children = Vec::new();
            def_walk_children(node, &mut children);
            for child in children {
                meta_new_walk(ast, declared, child, cx, markers, resolved, walked, decls, out);
            }
        }
    }
}

/// The block-body descent of [`meta_new_walk`] for a meta-new write whose
/// qualified name is `meta_self` — the `K = Class.new do …` rebind. `call_id`
/// is the factory call `meta_new_rvalue` returned; its receiver/args walk in
/// the enclosing context, the block body under `self_prefix = meta_self`.
#[allow(clippy::too_many_arguments)]
fn meta_new_block_walk(
    ast: &LoweredAst,
    declared: &DeclaredNames,
    call_id: NodeId,
    cx: &DefCx,
    meta_self: String,
    markers: &HashMap<rigor_parse::Span, Vec<String>>,
    resolved: &mut HashSet<rigor_parse::Span>,
    walked: &mut HashSet<NodeId>,
    decls: &mut Vec<String>,
    out: &mut Vec<String>,
) {
    let Node::Call {
        receiver,
        args,
        block_body,
        ..
    } = ast.get(call_id)
    else {
        unreachable!("meta_new_rvalue only returns calls");
    };
    if let Some(r) = receiver {
        meta_new_walk(ast, declared, *r, cx, markers, resolved, walked, decls, out);
    }
    for &arg in args {
        meta_new_walk(ast, declared, arg, cx, markers, resolved, walked, decls, out);
    }
    let inner = DefCx {
        lexical: cx.lexical.clone(),
        owner: Some(if meta_self.is_empty() {
            Vec::new()
        } else {
            meta_self.split("::").map(str::to_string).collect()
        }),
        in_singleton: false,
        singleton_cref: cx.singleton_cref,
        defs_side: cx.defs_side,
    };
    for &child in block_body {
        meta_new_walk(ast, declared, child, &inner, markers, resolved, walked, decls, out);
    }
}

/// `meta_new_child_prefix` for a write the lowering cannot model — `written`
/// is the AS-WRITTEN path the builder marked: `"Foo"` (or-write), `"M::Foo"`,
/// `"::Foo"` (rooted) or `"self::Foo"` (self-anchored). Applies
/// `record_class_new_constant_decl`'s `singleton_cref`/`nameable` gate, so a
/// bare `K ||=` inside `class <<` declines while `A::K`/`::K` still name.
fn meta_new_write_qname(cx: &DefCx, written: &str) -> Option<String> {
    if let Some(tail) = written.strip_prefix("self::") {
        // `meta_new_path_target_nameable?` — `self_base.any?` decides under an
        // unnameable cref; a `self::` target renders nothing lexically.
        if cx.singleton_cref && cx.owner.as_ref().is_none_or(|b| b.is_empty()) {
            return None;
        }
        return match &cx.owner {
            // `self_anchored_decl_prefix` — `self_base + tail`.
            Some(base) => {
                if base.is_empty() {
                    None // `child_prefix.empty?` — unnameable.
                } else {
                    Some(format!("{}::{tail}", base.join("::")))
                }
            }
            // `self_base.nil? && declaration_prefix(qualified_prefix, target)`
            // — `self` IS the lexical enclosure.
            None => {
                if cx.singleton_cref {
                    None
                } else {
                    let mut q = cx.lexical.clone();
                    q.extend(tail.split("::").map(str::to_string));
                    Some(q.join("::"))
                }
            }
        };
    }
    // `singleton_cref && !meta_new_path_target_nameable?`: a bare `K ||=`
    // (no `::`) never names anything under an unnameable cref; a
    // strict-renderable `::K`/`A::K` path still does.
    if cx.singleton_cref && !written.contains("::") {
        return None;
    }
    if let Some(bare) = written.strip_prefix("::") {
        return Some(bare.to_string());
    }
    let mut q = cx.lexical.clone();
    q.extend(written.split("::").map(str::to_string));
    Some(q.join("::"))
}
