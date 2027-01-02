//! Upstream v0.5.1 (rigortype/rigor#3732, #3769, #3771, #3895, #3567) —
//! the class-mixed / object-extension marks and the facts the three
//! discharges read. A faithful port of the reference's `ClassMixinMarks`,
//! `ObjectExtensionMarks`, `HookEscapes`, `HookParameters`, `InertModules`,
//! `ValueUses` and the `ScopeIndexer` surface evidence that feeds them.
//!
//! Everything here is decline-only: the marks let `ResolutionChain` refuse a
//! read the reference refuses, and the discharges (`same_definer?`, the
//! concern narrowing) only restore a read the reference still makes.

use std::collections::HashSet;

use crate::ruby_prism::{self, Node as PrismNode, Visit};

use super::constant_path;
use super::constant_string;
use super::ancestry_facts::{node_copy, span_key, UNNAMED};

/// One envelope mark the reference files in `DiscoveryIndex`'s per-owner
/// bucket. The reserved owners `<hook-reach>` and `<value-used>` hold the
/// global marks (`HookEscapes` / `ValueUses`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum EnvelopeMark {
    /// `<module>` — a module declaration (or `Module.new` write).
    Module,
    /// `<class-mixed>` — an `include`/`prepend` on a receiver no table names.
    ClassMixed,
    /// `[class_mixed_via, K]` — a mixin on the constant receiver `K`.
    ClassMixedVia(String),
    /// `<class-mixed-on:C>` — a mixin on `C` objects' singleton class.
    ClassMixedOn(String),
    /// `<constant-alias>` — a constant write whose value may be a class.
    ConstantAlias,
    /// `<object-extended>` — a module mixed off a non-constant receiver.
    ObjectExtended,
    /// `<not-inert>` — a module body that is not closed/inert.
    NotInert,
    /// `<hook-targets>` — a module carrying a mixin hook mark.
    HookTargets,
    /// `<hook-mixes:M>` — a hook's `include`/`prepend` on its parameter.
    HookMixes(String),
    /// `<hook-extends:M>` — a hook's `extend` on its parameter.
    HookExtends(String),
    /// `<class-reached>` — a module reached by an `extend` / hook call.
    ClassReached,
    /// `<class-reached-via:K>` — reached through a possibly-aliased constant.
    ClassReachedVia(String),
    /// `<class-reached-any>` — a non-constant mixin argument (hook reach).
    ClassReachedAny,
    /// `<escaped:M>` — a module constant that escapes as a value.
    Escaped(String),
    /// `<inert:M@R>` / `<inert:class:M@R>` — a constant-arg inert mixin.
    Inert {
        module: String,
        receiver: String,
        class_receiver: bool,
    },
    /// `<written:K>` — a non-literal constant write.
    Written(String),
    /// `<written-any>` — a computed-name `const_set`.
    WrittenAny,
    /// `<value-used>` — a constant used as a value.
    ValueUse(String),
    /// `<mixin-redefined>` — a mixin method redefined outside a class.
    MixinRedefined,
    /// `[computed_definer, side, name]` — a computed self definer in a def.
    ComputedDefiner { singleton: bool, name: String },
    /// `[body_call, name]` — a receiverless class-body call.
    BodyCall(String),
    /// `[hook_body_call, hook, name]` — a call in an `included`/`prepended` block.
    HookBodyCall { hook: String, name: String },
    /// `<open-names>` — a sideless computed definer / open delegation.
    OpenNames,
    /// `<open-instance-names>` — a computed instance definer.
    OpenInstanceNames,
    /// `<open-singleton-names>` — a computed singleton definer.
    OpenSingletonNames,
    /// `<dynamic>` — a dynamic class-body surface rewrite.
    Dynamic,
    /// `[hook_extend, "ClassMethods", :const_get]` — an ActiveSupport::Concern.
    ConcernClassMethods,
    /// `[:singleton, hook]` / `[object_singleton, hook]` — a hook definer.
    SingletonHook(String),
}

const MIXIN_KINDS: [&str; 3] = ["include", "prepend", "extend"];
const SEND_NAMES: [&str; 3] = ["send", "public_send", "__send__"];
const MIXIN_HOOK_NAMES: [&str; 7] = [
    "included",
    "extended",
    "prepended",
    "inherited",
    "append_features",
    "prepend_features",
    "extend_object",
];
const BODY_CALL_EXCLUDED: [&str; 22] = [
    "define_method",
    "define_singleton_method",
    "alias_method",
    "attr_reader",
    "attr_writer",
    "attr_accessor",
    "include",
    "extend",
    "prepend",
    "private",
    "public",
    "protected",
    "module_function",
    "private_class_method",
    "public_class_method",
    "private_constant",
    "public_constant",
    "require",
    "require_relative",
    "autoload",
    "autoload_relative",
    "attr",
];
const SURFACE_EVAL_CALLS: [&str; 6] = [
    "class_eval",
    "module_eval",
    "class_exec",
    "module_exec",
    "instance_eval",
    "instance_exec",
];
const SURFACE_NAMING_CALLS: [&str; 5] = [
    "define_method",
    "define_singleton_method",
    "alias_method",
    "remove_method",
    "undef_method",
];
const SURFACE_SEND_CALLS: [&str; 3] = ["send", "__send__", "public_send"];
const SURFACE_MIXIN_CALLS: [&str; 3] = ["include", "prepend", "extend"];
const ATTR_MACROS: [&str; 3] = ["attr_reader", "attr_writer", "attr_accessor"];
const VISIBILITY_TOGGLES: [&str; 4] = ["private", "public", "protected", "module_function"];
const LOADERS: [&str; 4] = ["require", "require_relative", "autoload", "autoload_relative"];
const DEFINER_NAME_CALLS: [&str; 3] = ["define_method", "define_singleton_method", "alias_method"];
const MIXIN_INTERNALS: [&str; 3] = ["append_features", "prepend_features", "extend_object"];
const CONCERN_DSL_CALLS: [&str; 3] = ["class_methods", "included", "prepended"];

fn call_name(call: &ruby_prism::CallNode<'_>) -> String {
    constant_string(call.name().as_slice())
}

fn call_args<'pr>(call: &ruby_prism::CallNode<'pr>) -> Vec<PrismNode<'pr>> {
    call.arguments()
        .map(|a| a.arguments().iter().collect())
        .unwrap_or_default()
}

fn is_constant(node: &PrismNode<'_>) -> bool {
    node.as_constant_read_node().is_some() || node.as_constant_path_node().is_some()
}

fn lexical_self_receiver(receiver: Option<&PrismNode<'_>>) -> bool {
    receiver.is_none_or(|r| r.as_self_node().is_some())
}

fn singleton_class_of_receiver(receiver: &PrismNode<'_>) -> bool {
    receiver
        .as_call_node()
        .is_some_and(|c| call_name(&c) == "singleton_class" && c.arguments().is_none())
}

fn object_extension_receiver(receiver: Option<&PrismNode<'_>>) -> bool {
    let Some(receiver) = receiver else { return false };
    if lexical_self_receiver(Some(receiver)) || is_constant(receiver) {
        return false;
    }
    if !singleton_class_of_receiver(receiver) {
        return true;
    }
    let object = receiver.as_call_node().and_then(|c| c.receiver());
    let Some(object) = object else { return true };
    !(lexical_self_receiver(Some(&object)) || is_constant(&object))
}

/// `[kind, arguments, via_send]` of a mixin call.
fn mixin_call_view<'pr>(
    node: &ruby_prism::CallNode<'pr>,
) -> Option<(String, Vec<PrismNode<'pr>>, bool)> {
    let name = call_name(node);
    let mut args = call_args(node);
    if MIXIN_KINDS.contains(&name.as_str()) {
        return Some((name, args, false));
    }
    if !SEND_NAMES.contains(&name.as_str()) {
        return None;
    }
    let first = args.first()?;
    let lit = literal_name(first)?;
    if !MIXIN_KINDS.contains(&lit.as_str()) {
        return None;
    }
    args.remove(0);
    Some((lit, args, true))
}

fn literal_name(node: &PrismNode<'_>) -> Option<String> {
    if let Some(s) = node.as_symbol_node() {
        return std::str::from_utf8(s.unescaped()).ok().map(str::to_string);
    }
    if let Some(s) = node.as_string_node() {
        return std::str::from_utf8(s.unescaped()).ok().map(str::to_string);
    }
    None
}

fn constant_receiver_candidates(node: &PrismNode<'_>, prefix: &[String]) -> Vec<String> {
    let Some(written) = constant_path::qualified_name(node) else {
        return Vec::new();
    };
    if written.is_empty() {
        return Vec::new();
    }
    if let Some(rooted) = written.strip_prefix("::") {
        return vec![rooted.to_string()];
    }
    let mut out = Vec::new();
    for i in (1..=prefix.len()).rev() {
        let mut parts: Vec<String> = prefix[..i].to_vec();
        parts.push(written.clone());
        out.push(parts.join("::"));
    }
    out.push(written);
    out
}

// ---------------------------------------------------------------------------
// ReflectiveCall (ADR-132) — the send/handle spellings the marks read.
// ---------------------------------------------------------------------------

struct Invocation<'pr> {
    method_name: Option<String>,
    name_node: Option<PrismNode<'pr>>,
    argument_offset: Option<usize>,
    node: PrismNode<'pr>,
}

fn reflective_invocation<'pr>(
    node: &ruby_prism::CallNode<'pr>,
) -> Option<Invocation<'pr>> {
    let name = call_name(node);
    if SEND_NAMES.contains(&name.as_str()) {
        let args = call_args(node);
        if args.is_empty() {
            return None;
        }
        return unwrap_invocation(
            node.as_node(),
            &args,
            0,
            &name,
        );
    }
    if !matches!(name.as_str(), "call" | "[]" | "===" | "bind_call") {
        return None;
    }
    let receiver = node.receiver()?.as_call_node()?;
    let reader_name = call_name(&receiver);
    let reader_args = call_args(&receiver);
    let reader_name_node = if reader_args.len() == 1 && receiver.block().is_none() {
        Some(node_copy(&reader_args[0]))
    } else {
        None
    };
    let bound_reader = matches!(
        reader_name.as_str(),
        "method" | "public_method" | "singleton_method"
    ) && reader_name_node.is_some();
    let unbound_reader = matches!(
        reader_name.as_str(),
        "instance_method" | "public_instance_method"
    ) && reader_name_node.is_some();
    if !bound_reader && !unbound_reader && reader_name != "bind" {
        return None;
    }
    if name == "bind_call" {
        if !unbound_reader {
            return None;
        }
        let args = call_args(node);
        let first = args.first()?;
        let self_node = if is_splat(first) { None } else { Some(node_copy(first)) };
        let offset = if self_node.is_some() { 1 } else { 0 };
        return reader_unwrap(
            node.as_node(),
            &reader_name,
            reader_name_node,
            &args,
            offset,
        );
    }
    if reader_name == "bind" {
        let bound = reader_args;
        if !unbound_reader || bound.len() != 1 {
            return None;
        }
        let args = call_args(node);
        let reader = receiver.receiver()?.as_call_node()?;
        let rn = call_name(&reader);
        let rargs = call_args(&reader);
        let rname = if rargs.len() == 1 && reader.block().is_none() {
            Some(node_copy(&rargs[0]))
        } else {
            None
        };
        return reader_unwrap(
            node.as_node(),
            &rn,
            rname,
            &args,
            0,
        );
    }
    if !bound_reader {
        return None;
    }
    let args = call_args(node);
    let method_name = reader_name_node.as_ref().and_then(literal_name);
    let mut inv = Invocation {
        method_name: method_name.clone(),
        name_node: reader_name_node,
        argument_offset: Some(0),
        node: node.as_node(),
    };
    if method_name.as_deref().is_some_and(|m| SEND_NAMES.contains(&m)) && !args.is_empty() {
        if let Some(inner) = unwrap_invocation(
            node.as_node(),
            &args,
            0,
            method_name.as_deref().unwrap(),
        ) {
            inv = inner;
        }
    }
    Some(inv)
}

fn reader_unwrap<'pr>(
    node: PrismNode<'pr>,
    _reader_name: &str,
    reader_name_node: Option<PrismNode<'pr>>,
    args: &[PrismNode<'pr>],
    offset: usize,
) -> Option<Invocation<'pr>> {
    let method_name = reader_name_node.as_ref().and_then(literal_name);
    if method_name
        .as_deref()
        .is_some_and(|m| SEND_NAMES.contains(&m))
        && args.len() > offset
    {
        if let Some(inner) = unwrap_invocation(
            node_copy(&node),
            args,
            offset,
            method_name.as_deref().unwrap(),
        ) {
            return Some(inner);
        }
    }
    Some(Invocation {
        method_name,
        name_node: reader_name_node,
        argument_offset: Some(offset),
        node,
    })
}

fn unwrap_invocation<'pr>(
    node: PrismNode<'pr>,
    args: &[PrismNode<'pr>],
    index: usize,
    _via: &str,
) -> Option<Invocation<'pr>> {
    let name_node = args.get(index)?;
    if is_splat(name_node) {
        return Some(Invocation {
            method_name: None,
            name_node: None,
            argument_offset: None,
            node,
        });
    }
    let name = literal_name(name_node);
    if let Some(n) = &name {
        if SEND_NAMES.contains(&n.as_str()) && args.len() > index + 1 {
            return unwrap_invocation(node, args, index + 1, n);
        }
    }
    Some(Invocation {
        method_name: name,
        name_node: Some(node_copy(name_node)),
        argument_offset: Some(index + 1),
        node,
    })
}

fn is_splat(node: &PrismNode<'_>) -> bool {
    node.as_splat_node().is_some() || node.as_forwarding_arguments_node().is_some()
}

fn invocation_argument_nodes<'pr>(inv: &Invocation<'pr>) -> Option<Vec<PrismNode<'pr>>> {
    let offset = inv.argument_offset?;
    let call = inv.node.as_call_node()?;
    let args = call_args(&call);
    if offset > args.len() {
        return Some(Vec::new());
    }
    Some(args[offset..].iter().map(node_copy).collect())
}

/// The reflective spelling's method name and the arguments the target receives
/// (`Source::ReflectiveCall.invocation` + `.argument_nodes`, with the
/// reference's `NO_ARGUMENTS` fallback when a splat hides the offset), for the
/// constant-edit census of `MixinConstantArguments`. `None` when `call` is no
/// reflective invocation.
pub(super) fn reflective_method_and_arguments<'pr>(
    call: &ruby_prism::CallNode<'pr>,
) -> Option<(Option<String>, Vec<PrismNode<'pr>>)> {
    let inv = reflective_invocation(call)?;
    let args = invocation_argument_nodes(&inv).unwrap_or_default();
    Some((inv.method_name, args))
}

fn block_pass_invocation<'pr>(call: &ruby_prism::CallNode<'pr>) -> Option<Invocation<'pr>> {
    let block = call.block()?;
    let ba = block.as_block_argument_node()?;
    let expr = ba.expression()?;
    if let Some(s) = expr.as_symbol_node() {
        return Some(Invocation {
            method_name: std::str::from_utf8(s.unescaped()).ok().map(str::to_string),
            name_node: Some(expr),
            argument_offset: Some(0),
            node: block,
            
        });
    }
    let reader = expr.as_call_node()?;
    let rn = call_name(&reader);
    if !matches!(
        rn.as_str(),
        "method" | "public_method" | "singleton_method"
    ) {
        return None;
    }
    let args = call_args(&reader);
    if args.len() != 1 || reader.block().is_some() {
        return None;
    }
    Some(Invocation {
        method_name: literal_name(&args[0]),
        name_node: Some(node_copy(&args[0])),
        argument_offset: Some(0),
        node: block,
        
    })
}

// ---------------------------------------------------------------------------
// HookParameters (#3761)
// ---------------------------------------------------------------------------

fn is_hook_def_name(name: &str) -> bool {
    MIXIN_HOOK_NAMES.contains(&name)
}

fn write_name(node: &PrismNode<'_>) -> Option<String> {
    if let Some(n) = node.as_local_variable_write_node() {
        return Some(constant_string(n.name().as_slice()));
    }
    if let Some(n) = node.as_local_variable_target_node() {
        return Some(constant_string(n.name().as_slice()));
    }
    if let Some(n) = node.as_local_variable_operator_write_node() {
        return Some(constant_string(n.name().as_slice()));
    }
    if let Some(n) = node.as_local_variable_or_write_node() {
        return Some(constant_string(n.name().as_slice()));
    }
    if let Some(n) = node.as_local_variable_and_write_node() {
        return Some(constant_string(n.name().as_slice()));
    }
    if let Some(n) = node.as_required_parameter_node() {
        return Some(constant_string(n.name().as_slice()));
    }
    if let Some(n) = node.as_optional_parameter_node() {
        return Some(constant_string(n.name().as_slice()));
    }
    if let Some(n) = node.as_rest_parameter_node() {
        return n.name().map(|c| constant_string(c.as_slice()));
    }
    if let Some(n) = node.as_required_keyword_parameter_node() {
        return Some(constant_string(n.name().as_slice()));
    }
    if let Some(n) = node.as_optional_keyword_parameter_node() {
        return Some(constant_string(n.name().as_slice()));
    }
    if let Some(n) = node.as_keyword_rest_parameter_node() {
        return n.name().map(|c| constant_string(c.as_slice()));
    }
    if let Some(n) = node.as_block_parameter_node() {
        return n.name().map(|c| constant_string(c.as_slice()));
    }
    if let Some(n) = node.as_block_local_variable_node() {
        return Some(constant_string(n.name().as_slice()));
    }
    None
}

fn is_opaque_write(node: &PrismNode<'_>) -> bool {
    node.as_local_variable_target_node().is_some()
        || node.as_local_variable_operator_write_node().is_some()
        || node.as_local_variable_or_write_node().is_some()
        || node.as_local_variable_and_write_node().is_some()
        || node.as_required_parameter_node().is_some()
        || node.as_optional_parameter_node().is_some()
        || node.as_rest_parameter_node().is_some()
        || node.as_required_keyword_parameter_node().is_some()
        || node.as_optional_keyword_parameter_node().is_some()
        || node.as_keyword_rest_parameter_node().is_some()
        || node.as_block_parameter_node().is_some()
        || node.as_block_local_variable_node().is_some()
}

fn is_scope_gate(node: &PrismNode<'_>) -> bool {
    node.as_def_node().is_some()
        || node.as_class_node().is_some()
        || node.as_module_node().is_some()
        || node.as_singleton_class_node().is_some()
}

fn each_write<'pr>(
    node: &PrismNode<'pr>,
    name: &str,
    top: bool,
    out: &mut Vec<PrismNode<'pr>>,
) {
    struct Finder<'a, 'pr> {
        name: &'a str,
        top: bool,
        started: bool,
        out: &'a mut Vec<PrismNode<'pr>>,
    }
    impl<'pr> Visit<'pr> for Finder<'_, 'pr> {
        fn visit_branch_node_enter(&mut self, node: PrismNode<'pr>) {
            if self.started {
                self.top = false;
            } else {
                self.started = true;
            }
            self.check(&node);
        }
        fn visit_leaf_node_enter(&mut self, node: PrismNode<'pr>) {
            if self.started {
                self.top = false;
            } else {
                self.started = true;
            }
            self.check(&node);
        }
        fn visit_def_node(&mut self, node: &ruby_prism::DefNode<'pr>) {
            if self.top {
                ruby_prism::visit_def_node(self, node);
            }
        }
        fn visit_class_node(&mut self, node: &ruby_prism::ClassNode<'pr>) {
            if self.top {
                ruby_prism::visit_class_node(self, node);
            }
        }
        fn visit_module_node(&mut self, node: &ruby_prism::ModuleNode<'pr>) {
            if self.top {
                ruby_prism::visit_module_node(self, node);
            }
        }
        fn visit_singleton_class_node(&mut self, node: &ruby_prism::SingletonClassNode<'pr>) {
            if self.top {
                ruby_prism::visit_singleton_class_node(self, node);
            }
        }
    }
    impl<'pr> Finder<'_, 'pr> {
        fn check(&mut self, node: &PrismNode<'pr>) {
            if (node.as_local_variable_write_node().is_some() || is_opaque_write(node))
                && write_name(node).as_deref() == Some(self.name)
            {
                self.out.push(node_copy(node));
            }
        }
    }
    let mut f = Finder {
        name,
        top,
        started: false,
        out,
    };
    f.visit(node);
}

fn hook_def_params(def_node: &ruby_prism::DefNode<'_>) -> bool {
    let name = call_name_from_id(def_node.name());
    is_hook_def_name(&name)
}

fn call_name_from_id(id: ruby_prism::ConstantId<'_>) -> String {
    constant_string(id.as_slice())
}

fn hook_parameter(def_node: &ruby_prism::DefNode<'_>) -> Option<String> {
    let params = def_node.parameters()?;
    let first = params.requireds().iter().next()?;
    let rp = first.as_required_parameter_node()?;
    let name = constant_string(rp.name().as_slice());
    let mut writes = Vec::new();
    each_write(&def_node.as_node(), &name, true, &mut writes);
    if writes.len() != 1 || rebinding_call(&def_node.as_node()) {
        return None;
    }
    Some(name)
}

fn rebinding_call(node: &PrismNode<'_>) -> bool {
    struct Finder {
        found: bool,
    }
    impl<'pr> Visit<'pr> for Finder {
        fn visit_branch_node_enter(&mut self, node: PrismNode<'pr>) {
            if let Some(call) = node.as_call_node() {
                if rebinding_call_node(&call) {
                    self.found = true;
                }
            }
        }
        fn visit_leaf_node_enter(&mut self, node: PrismNode<'pr>) {
            if let Some(call) = node.as_call_node() {
                if rebinding_call_node(&call) {
                    self.found = true;
                }
            }
        }
    }
    let mut f = Finder { found: false };
    f.visit(node);
    f.found
}

fn rebinding_call_node(call: &ruby_prism::CallNode<'_>) -> bool {
    let name = call_name(call);
    if name == "binding"
        || (matches!(
            name.as_str(),
            "eval" | "instance_eval" | "class_eval" | "module_eval" | "local_variable_set" | "binding"
        ) && call.arguments().is_some())
    {
        return true;
    }
    let inv = reflective_invocation(call).or_else(|| block_pass_invocation(call));
    let Some(inv) = inv else { return false };
    match inv.method_name {
        None => true,
        Some(n) => matches!(
            n.as_str(),
            "eval" | "instance_eval" | "class_eval" | "module_eval" | "local_variable_set" | "binding"
        ),
    }
}

fn hook_parameter_host(
    def_node: &ruby_prism::DefNode<'_>,
    side_singleton: bool,
    receiver: Option<&PrismNode<'_>>,
    prefix: &[String],
) -> Option<String> {
    if !side_singleton || prefix.is_empty() {
        return None;
    }
    let receiver = receiver?;
    let lv = receiver.as_local_variable_read_node()?;
    if !(def_node.receiver().is_none()
        || def_node
            .receiver()
            .is_some_and(|r| r.as_self_node().is_some()))
    {
        return None;
    }
    if !hook_def_params(def_node) {
        return None;
    }
    let p = hook_parameter(def_node)?;
    if p != constant_string(lv.name().as_slice()) {
        return None;
    }
    Some(prefix.join("::"))
}

fn hook_call(node: &ruby_prism::CallNode<'_>) -> bool {
    let name = call_name(node);
    if MIXIN_HOOK_NAMES.contains(&name.as_str()) {
        return node.arguments().is_some();
    }
    let Some(inv) = reflective_invocation(node) else {
        return false;
    };
    let Some(m) = inv.method_name.as_deref() else {
        return false;
    };
    if !MIXIN_HOOK_NAMES.contains(&m) {
        return false;
    }
    match invocation_argument_nodes(&inv) {
        None => true,
        Some(args) => !args.is_empty(),
    }
}

// ---------------------------------------------------------------------------
// ObjectExtensionMarks (#3567)
// ---------------------------------------------------------------------------

fn not_module_argument(node: &PrismNode<'_>) -> bool {
    node.as_symbol_node().is_some()
        || node.as_interpolated_symbol_node().is_some()
        || node.as_string_node().is_some()
        || node.as_interpolated_string_node().is_some()
        || node.as_integer_node().is_some()
        || node.as_float_node().is_some()
        || node.as_rational_node().is_some()
        || node.as_imaginary_node().is_some()
        || node.as_array_node().is_some()
        || node.as_hash_node().is_some()
        || node.as_keyword_hash_node().is_some()
        || node.as_nil_node().is_some()
        || node.as_true_node().is_some()
        || node.as_false_node().is_some()
        || node.as_regular_expression_node().is_some()
        || node.as_range_node().is_some()
        || node.as_lambda_node().is_some()
        || node.as_block_argument_node().is_some()
}

// ---------------------------------------------------------------------------
// InertModules (#3769)
// ---------------------------------------------------------------------------

fn inert_module_body(body: Option<&PrismNode<'_>>) -> bool {
    let Some(body) = body else { return true };
    let Some(stmts) = body.as_statements_node() else {
        return false;
    };
    let mut singleton = false;
    for statement in stmts.body().iter() {
        if let Some(call) = statement.as_call_node() {
            if call_name(&call) == "module_function" {
                singleton = true;
            }
        }
        if !inert_statement(&statement, singleton) {
            return false;
        }
    }
    true
}

fn inert_statement(statement: &PrismNode<'_>, singleton: bool) -> bool {
    if let Some(def) = statement.as_def_node() {
        return inert_def(&def, singleton || def.receiver().is_some());
    }
    if let Some(call) = statement.as_call_node() {
        return admitted_call(&call);
    }
    if statement.as_constant_write_node().is_some() {
        let value = statement.as_constant_write_node().unwrap().value();
        return quiet(&value) && selfless(&value, false);
    }
    if statement.as_constant_path_write_node().is_some() {
        let value = statement.as_constant_path_write_node().unwrap().value();
        return quiet(&value) && selfless(&value, false);
    }
    if statement.as_module_node().is_some() || statement.as_class_node().is_some() {
        return true;
    }
    false
}

fn inert_def(node: &ruby_prism::DefNode<'_>, singleton: bool) -> bool {
    let params = node.parameters().map(|p| p.as_node());
    let body = node.body();
    if !quiet_opt(params.as_ref()) || !quiet_opt(body.as_ref()) {
        return false;
    }
    if !singleton {
        return true;
    }
    selfless_opt(params.as_ref(), true) && selfless_opt(body.as_ref(), true)
}

fn selfless_opt(node: Option<&PrismNode<'_>>, calls: bool) -> bool {
    node.is_none_or(|n| selfless(n, calls))
}

fn selfless(node: &PrismNode<'_>, calls: bool) -> bool {
    struct Finder {
        calls: bool,
        ok: bool,
    }
    impl<'pr> Visit<'pr> for Finder {
        fn visit_branch_node_enter(&mut self, node: PrismNode<'pr>) {
            self.check(&node);
        }
        fn visit_leaf_node_enter(&mut self, node: PrismNode<'pr>) {
            self.check(&node);
        }
    }
    impl Finder {
        fn check(&mut self, node: &PrismNode<'_>) {
            if node.as_self_node().is_some() {
                self.ok = false;
            }
            if self.calls {
                if let Some(call) = node.as_call_node() {
                    if call.receiver().is_none() {
                        self.ok = false;
                    }
                }
            }
        }
    }
    let mut f = Finder { calls, ok: true };
    f.visit(node);
    f.ok
}

fn constant_mixin_call(call: &ruby_prism::CallNode<'_>) -> bool {
    let name = call_name(call);
    let args = call_args(call);
    MIXIN_KINDS.contains(&name.as_str())
        && call.receiver().is_none()
        && call.block().is_none()
        && !args.is_empty()
        && args.iter().all(is_constant)
}

fn visibility_toggle(call: &ruby_prism::CallNode<'_>) -> bool {
    let name = call_name(call);
    VISIBILITY_TOGGLES.contains(&name.as_str())
        && call.receiver().is_none()
        && call.arguments().is_none()
        && call.block().is_none()
}

fn literal_attr(call: &ruby_prism::CallNode<'_>) -> bool {
    let name = call_name(call);
    let args = call_args(call);
    ATTR_MACROS.contains(&name.as_str())
        && call.receiver().is_none()
        && call.block().is_none()
        && !args.is_empty()
        && args
            .iter()
            .all(|a| a.as_symbol_node().is_some() || a.as_string_node().is_some())
}

fn admitted_call(call: &ruby_prism::CallNode<'_>) -> bool {
    constant_mixin_call(call) || visibility_toggle(call) || literal_attr(call)
}

fn quiet_opt(node: Option<&PrismNode<'_>>) -> bool {
    node.is_none_or(quiet)
}

fn quiet(node: &PrismNode<'_>) -> bool {
    struct Finder {
        ok: bool,
    }
    impl<'pr> Visit<'pr> for Finder {
        fn visit_branch_node_enter(&mut self, node: PrismNode<'pr>) {
            self.check(&node);
        }
        fn visit_leaf_node_enter(&mut self, node: PrismNode<'pr>) {
            self.check(&node);
        }
    }
    impl Finder {
        fn check(&mut self, node: &PrismNode<'_>) {
            if loud(node) {
                self.ok = false;
            }
        }
    }
    let mut f = Finder { ok: true };
    f.visit(node);
    f.ok
}

fn loud(node: &PrismNode<'_>) -> bool {
    if node.as_def_node().is_some()
        || node.as_undef_node().is_some()
        || node.as_alias_method_node().is_some()
        || node.as_singleton_class_node().is_some()
    {
        return true;
    }
    let Some(call) = node.as_call_node() else {
        return false;
    };
    let name = call_name(&call);
    (BODY_CALL_EXCLUDED.contains(&name.as_str()) && !LOADERS.contains(&name.as_str()))
        || SURFACE_NAMING_CALLS.contains(&name.as_str())
        || SURFACE_EVAL_CALLS.contains(&name.as_str())
        || name == "eval"
        || reflective_invocation(&call).is_some()
}

// ---------------------------------------------------------------------------
// ClassMixinMarks (#3732, #3771) helpers
// ---------------------------------------------------------------------------

fn is_literal_argument(node: &PrismNode<'_>) -> bool {
    node.as_string_node().is_some()
        || node.as_interpolated_string_node().is_some()
        || node.as_x_string_node().is_some()
        || node.as_symbol_node().is_some()
        || node.as_interpolated_symbol_node().is_some()
        || node.as_integer_node().is_some()
        || node.as_float_node().is_some()
        || node.as_rational_node().is_some()
        || node.as_imaginary_node().is_some()
        || node.as_nil_node().is_some()
        || node.as_true_node().is_some()
        || node.as_false_node().is_some()
        || node.as_hash_node().is_some()
        || node.as_keyword_hash_node().is_some()
        || node.as_regular_expression_node().is_some()
        || node.as_interpolated_regular_expression_node().is_some()
        || node.as_array_node().is_some()
        || node.as_range_node().is_some()
}

fn literal_value(node: &PrismNode<'_>) -> bool {
    if is_literal_argument(node) {
        return true;
    }
    node.as_call_node().is_some_and(|c| {
        call_name(&c) == "freeze"
            && c.receiver().is_some_and(|r| is_literal_argument(&r))
    })
}

fn alias_value(node: &PrismNode<'_>) -> bool {
    struct Finder {
        found: bool,
    }
    impl<'pr> Visit<'pr> for Finder {
        fn visit_branch_node_enter(&mut self, node: PrismNode<'pr>) {
            self.check(&node);
        }
        fn visit_leaf_node_enter(&mut self, node: PrismNode<'pr>) {
            self.check(&node);
        }
    }
    impl Finder {
        fn check(&mut self, node: &PrismNode<'_>) {
            if is_constant(node) {
                self.found = true;
            }
            if let Some(call) = node.as_call_node() {
                if matches!(
                    call_name(&call).as_str(),
                    "const_get" | "constantize" | "safe_constantize"
                ) {
                    self.found = true;
                }
            }
        }
    }
    let mut f = Finder { found: false };
    f.visit(node);
    f.found
}

fn enclosing_scope<'pr>(root: &PrismNode<'pr>, node: &PrismNode<'pr>) -> PrismNode<'pr> {
    struct Finder<'pr> {
        offset: usize,
        node_key: (usize, usize),
        best: Option<PrismNode<'pr>>,
    }
    impl<'pr> Visit<'pr> for Finder<'pr> {
        fn visit_branch_node_enter(&mut self, node: PrismNode<'pr>) {
            if is_scope_gate(&node) {
                let loc = node.location();
                if loc.start_offset() <= self.offset
                    && self.offset < loc.end_offset()
                    && span_key(&node) != self.node_key
                {
                    self.best = Some(node_copy(&node));
                }
            }
        }
    }
    let mut f = Finder {
        offset: node.location().start_offset(),
        node_key: span_key(node),
        best: None,
    };
    f.visit(root);
    f.best.unwrap_or_else(|| node_copy(root))
}

fn factory_call(node: &PrismNode<'_>) -> bool {
    let Some(call) = node.as_call_node() else {
        return false;
    };
    if call_name(&call) != "new" || call.arguments().is_some() {
        return false;
    }
    let Some(recv) = call.receiver() else {
        return false;
    };
    if !is_constant(&recv) {
        return false;
    }
    constant_path::qualified_name(&recv)
        .map(|n| n.trim_start_matches("::").to_string())
        .is_some_and(|n| n == "Module" || n == "Class")
}

fn fresh_value(node: &PrismNode<'_>) -> bool {
    if node.as_array_node().is_some() || node.as_hash_node().is_some() {
        return true;
    }
    let Some(call) = node.as_call_node() else {
        return false;
    };
    let name = call_name(&call);
    if name == "new" {
        return factory_call(node);
    }
    if name == "const_set" {
        let args = call_args(&call);
        return args.get(1).is_some_and(factory_call);
    }
    false
}

fn fresh_local(receiver: Option<&PrismNode<'_>>, scope: &PrismNode<'_>) -> bool {
    let Some(receiver) = receiver else { return false };
    let Some(lv) = receiver.as_local_variable_read_node() else {
        return false;
    };
    let name = constant_string(lv.name().as_slice());
    let mut writes = Vec::new();
    each_write(scope, &name, true, &mut writes);
    !writes.is_empty()
        && writes.iter().all(|w| {
            w.as_local_variable_write_node()
                .is_some_and(|n| fresh_value(&n.value()))
        })
}

fn constructed_write(write: &PrismNode<'_>) -> bool {
    let Some(lw) = write.as_local_variable_write_node() else {
        return false;
    };
    let value = lw.value();
    let Some(call) = value.as_call_node() else {
        return false;
    };
    call_name(&call) == "new" && call.receiver().is_some_and(|r| is_constant(&r))
}

fn constructed_classes(
    receiver: Option<&PrismNode<'_>>,
    scope: &PrismNode<'_>,
    prefix: &[String],
) -> Option<Vec<String>> {
    let receiver = receiver?;
    if !singleton_class_of_receiver(receiver) {
        return None;
    }
    let object = receiver.as_call_node()?.receiver()?;
    let lv = object.as_local_variable_read_node()?;
    let name = constant_string(lv.name().as_slice());
    let mut writes = Vec::new();
    each_write(scope, &name, true, &mut writes);
    if writes.is_empty() || !writes.iter().all(constructed_write) {
        return None;
    }
    let mut classes: Vec<String> = Vec::new();
    for write in &writes {
        let lw = write.as_local_variable_write_node()?;
        let call = lw.value().as_call_node()?;
        let recv = call.receiver()?;
        for c in constant_receiver_candidates(&recv, prefix) {
            if !classes.contains(&c) {
                classes.push(c);
            }
        }
    }
    if classes.is_empty() { None } else { Some(classes) }
}

fn each_module_name(arguments: &[PrismNode<'_>], prefix: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for arg in arguments {
        let mut names = constant_receiver_candidates(arg, prefix);
        if names.is_empty() && arg.as_self_node().is_some() && !prefix.is_empty() {
            names.push(prefix.join("::"));
        }
        for n in names {
            if !out.contains(&n) {
                out.push(n);
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// The collector walker: declaration-walk marks + HookEscapes + ValueUses.
// ---------------------------------------------------------------------------

struct DefFrame<'pr> {
    node: PrismNode<'pr>,
    singleton: bool,
    prefix: Vec<String>,
}

struct Collector<'pr> {
    root: PrismNode<'pr>,
    out: Vec<(String, EnvelopeMark)>,
    prefix: Vec<String>,
    in_def: usize,
    singleton_ctx: bool,
    defs: Vec<DefFrame<'pr>>,
}

impl<'pr> Visit<'pr> for Collector<'pr> {
    fn visit_class_node(&mut self, node: &ruby_prism::ClassNode<'pr>) {
        if let Some(sup) = node.superclass() {
            self.visit(&sup);
        }
        let Some(inner) =
            constant_path::declaration_prefix(&self.prefix, &node.constant_path())
        else {
            if let Some(body) = node.body() {
                self.visit(&body);
            }
            return;
        };
        let saved = std::mem::replace(&mut self.prefix, inner);
        if let Some(body) = node.body() {
            self.visit(&body);
        }
        self.prefix = saved;
    }

    fn visit_module_node(&mut self, node: &ruby_prism::ModuleNode<'pr>) {
        let Some(inner) =
            constant_path::declaration_prefix(&self.prefix, &node.constant_path())
        else {
            if let Some(body) = node.body() {
                self.visit(&body);
            }
            return;
        };
        let qualified = inner.join("::");
        self.mark(&qualified, EnvelopeMark::Module);
        if !inert_module_body(node.body().as_ref()) {
            self.mark(&qualified, EnvelopeMark::NotInert);
        }
        if let Some(body) = node.body() {
            self.collect_concern_facts(&qualified, &body);
        }
        let saved = std::mem::replace(&mut self.prefix, inner);
        if let Some(body) = node.body() {
            self.visit(&body);
        }
        self.prefix = saved;
    }

    fn visit_singleton_class_node(&mut self, node: &ruby_prism::SingletonClassNode<'pr>) {
        let expr = node.expression();
        self.visit(&expr);
        let saved_ctx = self.singleton_ctx;
        self.singleton_ctx = true;
        if let Some(body) = node.body() {
            self.visit(&body);
        }
        self.singleton_ctx = saved_ctx;
    }

    fn visit_def_node(&mut self, node: &ruby_prism::DefNode<'pr>) {
        let name = call_name_from_id(node.name());
        let recv_self = node.receiver().is_some_and(|r| r.as_self_node().is_some());
        let side_singleton = recv_self || (node.receiver().is_none() && self.singleton_ctx);
        if let Some(owner) = self.owner() {
            if node
                .receiver()
                .is_none_or(|r| r.as_self_node().is_some())
                && runs_computed_self_definer(node.body().as_ref())
            {
                self.mark(
                    &owner,
                    EnvelopeMark::ComputedDefiner {
                        singleton: side_singleton,
                        name,
                    },
                );
            }
        }
        self.defs.push(DefFrame {
            node: node.as_node(),
            singleton: side_singleton,
            prefix: self.prefix.clone(),
        });
        self.in_def += 1;
        if let Some(body) = node.body() {
            self.visit(&body);
        }
        self.in_def -= 1;
        self.defs.pop();
    }

    fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
        let name = call_name(node);
        let args = call_args(node);
        let recv = node.receiver();

        if self.in_def == 0 {
            if object_extension_receiver(recv.as_ref()) {
                if let Some((_kind, margs, _)) = mixin_call_view(node) {
                    for arg in &margs {
                        if not_module_argument(arg) {
                            continue;
                        }
                        let mut names = constant_receiver_candidates(arg, &self.prefix);
                        if names.is_empty() {
                            if arg.as_self_node().is_some() && !self.prefix.is_empty() {
                                names.push(self.prefix.join("::"));
                            } else {
                                names.push(UNNAMED.to_string());
                            }
                        }
                        for name in names {
                            self.mark(&name, EnvelopeMark::ObjectExtended);
                        }
                    }
                }
            }
            self.class_mixin_record(node, &name, &args, recv.as_ref());
            if let Some(owner) = self.owner() {
                if lexical_self_receiver(recv.as_ref())
                    && !self.singleton_ctx
                    && !BODY_CALL_EXCLUDED.contains(&name.as_str())
                    && !matches!(name.as_str(), "define_singleton_method")
                    && !SURFACE_SEND_CALLS.contains(&name.as_str())
                    && !matches!(name.as_str(), "include" | "prepend")
                {
                    self.mark(&owner, EnvelopeMark::BodyCall(name.clone()));
                }
                if lexical_self_receiver(recv.as_ref()) && dynamic_surface_call(node) {
                    self.mark(&owner, EnvelopeMark::Dynamic);
                }
            }
        } else if let Some(frame) = self.defs.last() {
            let frame_node = node_copy(&frame.node);
            let singleton = frame.singleton;
            let prefix = frame.prefix.clone();
            self.class_mixin_record_def(
                &frame_node,
                singleton,
                node,
                &name,
                &args,
                recv.as_ref(),
                &prefix,
            );
        }
        ruby_prism::visit_call_node(self, node);
    }

    fn visit_constant_write_node(&mut self, node: &ruby_prism::ConstantWriteNode<'pr>) {
        self.constant_write_marks(
            &node.as_node(),
            &node.value(),
            Some(constant_string(node.name().as_slice())),
            true,
        );
        ruby_prism::visit_constant_write_node(self, node);
    }

    fn visit_constant_path_write_node(&mut self, node: &ruby_prism::ConstantPathWriteNode<'pr>) {
        let name = constant_path::qualified_name(&node.target().as_node());
        self.constant_write_marks(&node.as_node(), &node.value(), name, true);
        ruby_prism::visit_constant_path_write_node(self, node);
    }

    fn visit_constant_or_write_node(&mut self, node: &ruby_prism::ConstantOrWriteNode<'pr>) {
        self.constant_write_marks(
            &node.as_node(),
            &node.value(),
            Some(constant_string(node.name().as_slice())),
            true,
        );
        ruby_prism::visit_constant_or_write_node(self, node);
    }

    fn visit_constant_path_or_write_node(
        &mut self,
        node: &ruby_prism::ConstantPathOrWriteNode<'pr>,
    ) {
        let name = constant_path::qualified_name(&node.target().as_node());
        self.constant_write_marks(&node.as_node(), &node.value(), name, true);
        ruby_prism::visit_constant_path_or_write_node(self, node);
    }

    fn visit_constant_and_write_node(&mut self, node: &ruby_prism::ConstantAndWriteNode<'pr>) {
        self.constant_write_marks(
            &node.as_node(),
            &node.value(),
            Some(constant_string(node.name().as_slice())),
            false,
        );
        ruby_prism::visit_constant_and_write_node(self, node);
    }

    fn visit_constant_path_and_write_node(
        &mut self,
        node: &ruby_prism::ConstantPathAndWriteNode<'pr>,
    ) {
        let name = constant_path::qualified_name(&node.target().as_node());
        self.constant_write_marks(&node.as_node(), &node.value(), name, false);
        ruby_prism::visit_constant_path_and_write_node(self, node);
    }

    fn visit_constant_operator_write_node(
        &mut self,
        node: &ruby_prism::ConstantOperatorWriteNode<'pr>,
    ) {
        self.constant_write_marks(
            &node.as_node(),
            &node.value(),
            Some(constant_string(node.name().as_slice())),
            false,
        );
        ruby_prism::visit_constant_operator_write_node(self, node);
    }

    fn visit_constant_path_operator_write_node(
        &mut self,
        node: &ruby_prism::ConstantPathOperatorWriteNode<'pr>,
    ) {
        let name = constant_path::qualified_name(&node.target().as_node());
        self.constant_write_marks(&node.as_node(), &node.value(), name, false);
        ruby_prism::visit_constant_path_operator_write_node(self, node);
    }
}

impl<'pr> Collector<'pr> {
    fn mark(&mut self, owner: &str, mark: EnvelopeMark) {
        if owner.is_empty() {
            return;
        }
        let pair = (owner.to_string(), mark);
        if !self.out.contains(&pair) {
            self.out.push(pair);
        }
    }

    fn mark_reach(&mut self, mark: EnvelopeMark) {
        let pair = ("<hook-reach>".to_string(), mark);
        if !self.out.contains(&pair) {
            self.out.push(pair);
        }
    }

    fn owner(&self) -> Option<String> {
        if self.prefix.is_empty() {
            None
        } else {
            Some(self.prefix.join("::"))
        }
    }

    fn collect_concern_facts(&mut self, owner: &str, body: &PrismNode<'pr>) {
        let Some(stmts) = body.as_statements_node() else { return };
        let statements: Vec<PrismNode<'pr>> = stmts.body().iter().collect();
        let concern = statements.iter().any(|s| {
            s.as_call_node().is_some_and(|c| {
                call_name(&c) == "extend"
                    && c.receiver().is_none()
                    && call_args(&c).first().is_some_and(|a| {
                        constant_path::qualified_name(a)
                            .is_some_and(|n| n.trim_start_matches("::") == "ActiveSupport::Concern")
                    })
            })
        });
        if concern {
            self.mark(owner, EnvelopeMark::ConcernClassMethods);
        }
        for statement in statements {
            let Some(call) = statement.as_call_node() else { continue };
            let name = call_name(&call);
            if call.receiver().is_some() || call.block().is_none() {
                continue;
            }
            if name != "class_methods" && name != "included" && name != "prepended" {
                continue;
            }
            if name == "class_methods" {
                continue;
            }
            let hook = if concern {
                name.clone()
            } else if name == "included" {
                "concern_included".to_string()
            } else {
                "concern_prepended".to_string()
            };
            let Some(block) = call.block().and_then(|b| b.as_block_node()) else { continue };
            let Some(block_body) = block.body() else { continue };
            let mut calls = Vec::new();
            collect_self_calls(&block_body, &mut calls);
            for c in calls {
                self.mark(
                    owner,
                    EnvelopeMark::HookBodyCall {
                        hook: hook.clone(),
                        name: c,
                    },
                );
            }
        }
    }

    fn class_mixin_record(
        &mut self,
        call: &ruby_prism::CallNode<'pr>,
        _name: &str,
        _args: &[PrismNode<'pr>],
        recv: Option<&PrismNode<'pr>>,
    ) {
        self.record_hook_call(call);
        let Some((kind, arguments, _)) = mixin_call_view(call) else {
            return;
        };
        let Some(receiver) = recv else {
            return;
        };
        if is_constant(receiver) {
            let prefix = self.prefix.clone();
            self.record_via_with_prefix(&kind, receiver, &arguments, &prefix);
        } else if object_extension_receiver(Some(receiver)) {
            let scope = enclosing_scope(&self.root, &call.as_node());
            if fresh_local(Some(receiver), &scope) {
                return;
            }
            let prefix = self.prefix.clone();
            self.record_unknown_with_prefix(&kind, receiver, &arguments, &scope, &prefix);
        }
    }

    #[allow(clippy::too_many_arguments)] // the reference's `record_def_body` signature
    fn class_mixin_record_def(
        &mut self,
        def_node: &PrismNode<'pr>,
        side_singleton: bool,
        call: &ruby_prism::CallNode<'pr>,
        _name: &str,
        _args: &[PrismNode<'pr>],
        recv: Option<&PrismNode<'pr>>,
        prefix: &[String],
    ) {
        self.record_hook_call(call);
        let Some((kind, arguments, _)) = mixin_call_view(call) else {
            return;
        };
        let Some(receiver) = recv else {
            return;
        };
        if is_constant(receiver) {
            self.record_via_with_prefix(&kind, receiver, &arguments, prefix);
            return;
        }
        if !object_extension_receiver(Some(receiver)) {
            return;
        }
        if fresh_local(Some(receiver), def_node) {
            return;
        }
        if let Some(def) = def_node.as_def_node() {
            if let Some(host) =
                hook_parameter_host(&def, side_singleton, Some(receiver), prefix)
            {
                self.record_hook(&kind, &arguments, &host, prefix);
                return;
            }
        }
        self.record_unknown_with_prefix(&kind, receiver, &arguments, def_node, prefix);
    }

    fn record_hook_call(&mut self, call: &ruby_prism::CallNode<'pr>) {
        if !hook_call(call) {
            return;
        }
        let receiver = call.receiver();
        let names: Option<Vec<String>> =
            if let Some(r) = receiver.as_ref().filter(|r| is_constant(r)) {
                Some(constant_receiver_candidates(r, &self.prefix))
            } else if lexical_self_receiver(receiver.as_ref()) && !self.prefix.is_empty() {
                Some(vec![self.prefix.join("::")])
            } else {
                None
            };
        match names {
            None => self.mark_reach(EnvelopeMark::ClassReachedAny),
            Some(names) => {
                for n in names {
                    self.mark(&n, EnvelopeMark::ClassReached);
                }
            }
        }
    }

    fn record_via_with_prefix(
        &mut self,
        kind: &str,
        receiver: &PrismNode<'pr>,
        arguments: &[PrismNode<'pr>],
        prefix: &[String],
    ) {
        let receivers = constant_receiver_candidates(receiver, prefix);
        for name in each_module_name(arguments, prefix) {
            if kind == "extend" {
                for via in &receivers {
                    self.mark(&name, EnvelopeMark::ClassReachedVia(via.clone()));
                }
            } else {
                for via in &receivers {
                    self.mark(&name, EnvelopeMark::ClassMixedVia(via.clone()));
                }
            }
        }
    }

    fn record_unknown_with_prefix(
        &mut self,
        kind: &str,
        receiver: &PrismNode<'pr>,
        arguments: &[PrismNode<'pr>],
        scope: &PrismNode<'pr>,
        prefix: &[String],
    ) {
        if kind == "extend" {
            for name in each_module_name(arguments, prefix) {
                self.mark(&name, EnvelopeMark::ClassReached);
            }
            return;
        }
        let classes = constructed_classes(Some(receiver), scope, prefix);
        for name in each_module_name(arguments, prefix) {
            match &classes {
                None => self.mark(&name, EnvelopeMark::ClassMixed),
                Some(classes) => {
                    for klass in classes {
                        self.mark(&name, EnvelopeMark::ClassMixedOn(klass.clone()));
                    }
                }
            }
        }
    }

    fn record_hook(
        &mut self,
        kind: &str,
        arguments: &[PrismNode<'pr>],
        host: &str,
        prefix: &[String],
    ) {
        for name in each_module_name(arguments, prefix) {
            let mark = if kind == "extend" {
                EnvelopeMark::HookExtends(name)
            } else {
                EnvelopeMark::HookMixes(name)
            };
            self.mark(host, mark);
            self.mark(host, EnvelopeMark::HookTargets);
        }
    }

    fn constant_write_marks(
        &mut self,
        node: &PrismNode<'pr>,
        value: &PrismNode<'pr>,
        name: Option<String>,
        record_alias: bool,
    ) {
        if record_alias && alias_value(value) {
            let names: Vec<String> = if let Some(write) = node.as_constant_path_write_node() {
                constant_receiver_candidates(&write.target().as_node(), &self.prefix)
            } else if let Some(write) = node.as_constant_path_or_write_node() {
                constant_receiver_candidates(&write.target().as_node(), &self.prefix)
            } else {
                name.clone().into_iter().collect()
            };
            for n in names {
                self.mark(&n, EnvelopeMark::ConstantAlias);
            }
        }
        let unwrapped = unwrap_meta_rvalue(value);
        if unwrapped.as_call_node().is_some_and(|c| {
            call_name(&c) == "new"
                && c.receiver().is_some_and(|r| {
                    constant_path::qualified_name(&r)
                        .is_some_and(|n| n.trim_start_matches("::") == "Module")
                })
        }) {
            if let Some(name) = name {
                let qualified = if name.contains("::") || self.prefix.is_empty() {
                    name
                } else {
                    format!("{}::{}", self.prefix.join("::"), name)
                };
                self.mark(&qualified, EnvelopeMark::Module);
                self.mark(&qualified, EnvelopeMark::NotInert);
            }
        }
    }
}

fn unwrap_meta_rvalue<'pr>(value: &PrismNode<'pr>) -> PrismNode<'pr> {
    let mut v = node_copy(value);
    if let Some(or) = v.as_or_node() {
        v = or.right();
    }
    loop {
        let Some(call) = v.as_call_node() else { break };
        if call_name(&call) != "freeze" {
            break;
        }
        let Some(recv) = call.receiver() else { break };
        v = recv;
    }
    v
}

fn collect_self_calls(node: &PrismNode<'_>, out: &mut Vec<String>) {
    struct Finder<'a> {
        out: &'a mut Vec<String>,
    }
    impl<'pr> Visit<'pr> for Finder<'_> {
        fn visit_def_node(&mut self, _node: &ruby_prism::DefNode<'pr>) {}
        fn visit_class_node(&mut self, _node: &ruby_prism::ClassNode<'pr>) {}
        fn visit_module_node(&mut self, _node: &ruby_prism::ModuleNode<'pr>) {}
        fn visit_singleton_class_node(&mut self, _node: &ruby_prism::SingletonClassNode<'pr>) {}
        fn visit_lambda_node(&mut self, _node: &ruby_prism::LambdaNode<'pr>) {}
        fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
            if node.receiver().is_none()
                || node.receiver().is_some_and(|r| r.as_self_node().is_some())
            {
                self.out.push(call_name(node));
            }
            ruby_prism::visit_call_node(self, node);
        }
    }
    let mut f = Finder { out };
    f.visit(node);
}

fn dynamic_surface_call(call: &ruby_prism::CallNode<'_>) -> bool {
    let name = call_name(call);
    if SURFACE_EVAL_CALLS.contains(&name.as_str()) {
        return true;
    }
    let args = call_args(call);
    if SURFACE_SEND_CALLS.contains(&name.as_str()) {
        return match mixin_call_view(call) {
            Some((_, margs, _)) => dynamic_mixin_arguments(&margs),
            None => true,
        };
    }
    if SURFACE_NAMING_CALLS.contains(&name.as_str()) {
        return args.is_empty() || literal_name(&args[0]).is_none();
    }
    if SURFACE_MIXIN_CALLS.contains(&name.as_str()) {
        return dynamic_mixin_arguments(&args);
    }
    false
}

fn dynamic_mixin_arguments(args: &[PrismNode<'_>]) -> bool {
    args.iter()
        .any(|a| !(is_constant(a) || a.as_self_node().is_some()))
}

fn computed_first_name(args: &[PrismNode<'_>]) -> bool {
    args.first().is_some_and(|a| literal_name(a).is_none())
}

fn runs_computed_self_definer(node: Option<&PrismNode<'_>>) -> bool {
    struct Finder {
        found: bool,
    }
    impl<'pr> Visit<'pr> for Finder {
        fn visit_def_node(&mut self, _node: &ruby_prism::DefNode<'pr>) {}
        fn visit_class_node(&mut self, _node: &ruby_prism::ClassNode<'pr>) {}
        fn visit_module_node(&mut self, _node: &ruby_prism::ModuleNode<'pr>) {}
        fn visit_singleton_class_node(&mut self, _node: &ruby_prism::SingletonClassNode<'pr>) {}
        fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
            let name = call_name(node);
            if name == "define_method"
                && node
                    .receiver()
                    .is_none_or(|r| r.as_self_node().is_some())
                && computed_first_name(&call_args(node))
            {
                self.found = true;
                return;
            }
            if rebinds_self_block(node) {
                if let Some(r) = node.receiver() {
                    self.visit(&r);
                }
                if let Some(args) = node.arguments() {
                    self.visit(&args.as_node());
                }
                return;
            }
            ruby_prism::visit_call_node(self, node);
        }
    }
    let Some(node) = node else { return false };
    let mut f = Finder { found: false };
    f.visit(node);
    f.found
}

fn rebinds_self_block(call: &ruby_prism::CallNode<'_>) -> bool {
    let name = call_name(call);
    matches!(
        name.as_str(),
        "define_method"
            | "class_eval"
            | "module_eval"
            | "class_exec"
            | "module_exec"
            | "instance_eval"
            | "instance_exec"
    ) && call.block().is_some()
}

// ---------------------------------------------------------------------------
// HookEscapes (#3771)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum EscapeContext {
    Body,
    Singleton,
    Block,
    Sdef,
    Def,
}

#[derive(Default)]
struct EscapeState {
    names: HashSet<String>,
    any: bool,
    inert: HashSet<(String, String, bool)>,
    written: HashSet<String>,
    written_any: bool,
    in_module: bool,
    foreign: bool,
    singleton_defs: bool,
}

struct Escaper<'pr> {
    state: EscapeState,
    prefix: Vec<String>,
    context: EscapeContext,
    _marker: std::marker::PhantomData<&'pr ()>,
}

impl<'pr> Escaper<'pr> {
    fn new() -> Self {
        Self {
            state: EscapeState::default(),
            prefix: Vec::new(),
            context: EscapeContext::Body,
            _marker: std::marker::PhantomData,
        }
    }

    fn nest(context: EscapeContext) -> EscapeContext {
        match context {
            EscapeContext::Def | EscapeContext::Sdef => context,
            _ => EscapeContext::Block,
        }
    }

    fn def_context(&self, def: &ruby_prism::DefNode<'_>) -> EscapeContext {
        if !self.state.in_module {
            return EscapeContext::Def;
        }
        let receiver = def.receiver();
        let singleton = receiver.as_ref().is_some_and(|r| r.as_self_node().is_some())
            || (receiver.is_none()
                && self.context == EscapeContext::Singleton
                && !self.state.foreign)
            || (receiver.is_none()
                && self.state.singleton_defs
                && self.context == EscapeContext::Body);
        if singleton {
            EscapeContext::Sdef
        } else {
            EscapeContext::Def
        }
    }

    fn walk_write(&mut self, name: &str, value: &PrismNode<'pr>) {
        if !literal_value(value) {
            self.state.written.insert(name.to_string());
        }
        self.visit(value);
    }

    fn walk_call(&mut self, call: &ruby_prism::CallNode<'pr>) {
        self.record_constant_call(call);
        let view = mixin_call_view(call);
        let receiver = call.receiver();
        let Some((_kind, arguments, via_send)) = view else {
            self.walk_plain_call(call);
            return;
        };
        if arguments.is_empty() {
            self.walk_plain_call(call);
            return;
        }
        let context = self.context;
        let inert = !via_send
            && context == EscapeContext::Body
            && (receiver.is_none()
                || receiver.as_ref().is_some_and(|r| r.as_self_node().is_some())
                || receiver.as_ref().is_some_and(is_constant));
        if let Some(r) = receiver.as_ref().filter(|r| r.as_self_node().is_none()) {
            self.context = Self::nest(context);
            self.visit(r);
            self.context = context;
        }
        let target = if inert {
            Some(self.mixin_target(receiver.as_ref()))
        } else {
            None
        };
        for arg in &arguments {
            self.walk_mixin_argument(arg, target.as_ref(), context);
        }
        if let Some(block) = call.block() {
            self.visit(&block);
        }
    }

    fn walk_plain_call(&mut self, call: &ruby_prism::CallNode<'pr>) {
        let receiver = call.receiver();
        let context = self.context;
        let implicit = receiver
            .as_ref()
            .is_none_or(|r| r.as_self_node().is_some());
        if implicit && self.state.in_module && context != EscapeContext::Def && !takes_names(call) {
            self.escape_lexical();
        }
        if call_name(call) == "nesting" && self.state.in_module {
            for name in &self.prefix {
                if let Some(last) = name.split("::").last() {
                    self.state.names.insert(last.to_string());
                }
            }
        }
        if !implicit {
            if let Some(r) = &receiver {
                self.visit(r);
            }
        }
        if let Some(arguments) = call.arguments() {
            self.visit(&arguments.as_node());
        }
        if let Some(block) = call.block() {
            let rebound = !implicit && SURFACE_EVAL_CALLS.contains(&call_name(call).as_str());
            self.context = if rebound { EscapeContext::Def } else { context };
            self.visit(&block);
            self.context = context;
        }
    }

    fn record_constant_call(&mut self, call: &ruby_prism::CallNode<'_>) {
        let inv = reflective_invocation(call);
        let name = match &inv {
            Some(i) => i.method_name.clone().unwrap_or_default(),
            None => call_name(call),
        };
        let writer = name == "const_set";
        if !writer && name != "const_get" {
            return;
        }
        let args = match &inv {
            Some(i) => invocation_argument_nodes(i).unwrap_or_default(),
            None => call_args(call),
        };
        let last = args.first().and_then(literal_last_segment);
        match last {
            None => {
                if writer {
                    self.state.written_any = true;
                } else {
                    self.state.any = true;
                }
            }
            Some(seg) => {
                if writer {
                    self.state.written.insert(seg);
                } else {
                    self.state.names.insert(seg);
                }
            }
        }
    }

    fn mixin_target(&self, receiver: Option<&PrismNode<'_>>) -> (String, bool) {
        if let Some(r) = receiver.filter(|r| is_constant(r)) {
            return (path_last_segment(r), true);
        }
        if self.prefix.is_empty() {
            return ("Object".to_string(), false);
        }
        let last = self
            .prefix
            .last()
            .and_then(|p| p.split("::").last())
            .unwrap_or("")
            .to_string();
        (last, self.state.in_module)
    }

    fn walk_mixin_argument(
        &mut self,
        argument: &PrismNode<'pr>,
        target: Option<&(String, bool)>,
        context: EscapeContext,
    ) {
        if is_constant(argument) {
            if let Some((target_name, spreads)) = target {
                if constant_path::qualified_name(argument).is_some() {
                    self.state
                        .inert
                        .insert((path_last_segment(argument), target_name.clone(), *spreads));
                    return;
                }
            }
            self.escape(argument);
        } else if argument.as_self_node().is_some() {
            self.escape_lexical();
        } else {
            if !is_literal_argument(argument) {
                self.state.any = true;
            }
            self.context = Self::nest(context);
            self.visit(argument);
            self.context = context;
        }
    }

    fn escape(&mut self, node: &PrismNode<'pr>) {
        self.state.names.insert(path_last_segment(node));
        if let Some(path) = node.as_constant_path_node() {
            let mut root = path.as_node();
            while let Some(p) = root.as_constant_path_node() {
                let Some(parent) = p.parent() else { break };
                if parent.as_constant_path_node().is_none() {
                    if !is_constant(&parent) {
                        let saved = self.context;
                        self.context = EscapeContext::Block;
                        self.visit(&parent);
                        self.context = saved;
                    }
                    break;
                }
                root = parent;
            }
        }
    }

    fn escape_lexical(&mut self) {
        if self.prefix.is_empty() {
            self.state.any = true;
            return;
        }
        if let Some(last) = self.prefix.last().and_then(|p| p.split("::").last()) {
            self.state.names.insert(last.to_string());
        }
    }

    fn record_marks(&self, out: &mut Vec<(String, EnvelopeMark)>) {
        let reach = "<hook-reach>";
        for name in &self.state.names {
            out.push((reach.to_string(), EnvelopeMark::Escaped(name.clone())));
        }
        for (module, receiver, class_receiver) in &self.state.inert {
            out.push((
                reach.to_string(),
                EnvelopeMark::Inert {
                    module: module.clone(),
                    receiver: receiver.clone(),
                    class_receiver: *class_receiver,
                },
            ));
        }
        for name in &self.state.written {
            out.push((reach.to_string(), EnvelopeMark::Written(name.clone())));
        }
        if self.state.written_any {
            out.push((reach.to_string(), EnvelopeMark::WrittenAny));
        }
        if self.state.any {
            out.push((reach.to_string(), EnvelopeMark::ClassReachedAny));
        }
    }
}

impl<'pr> Visit<'pr> for Escaper<'pr> {
    fn visit_class_node(&mut self, node: &ruby_prism::ClassNode<'pr>) {
        let context = self.context;
        if let Some(sup) = node.superclass() {
            self.context = Self::nest(context);
            self.visit(&sup);
            self.context = context;
        }
        let Some(inner) =
            constant_path::declaration_prefix(&self.prefix, &node.constant_path())
        else {
            self.state.any = true;
            return;
        };
        let saved = (
            self.state.in_module,
            self.state.foreign,
            self.state.singleton_defs,
        );
        self.state.in_module = false;
        self.state.foreign = false;
        self.state.singleton_defs = false;
        let saved_prefix = std::mem::replace(&mut self.prefix, inner);
        self.context = EscapeContext::Body;
        if let Some(body) = node.body() {
            self.visit(&body);
        }
        self.context = context;
        self.prefix = saved_prefix;
        self.state.in_module = saved.0;
        self.state.foreign = saved.1;
        self.state.singleton_defs = saved.2;
    }

    fn visit_module_node(&mut self, node: &ruby_prism::ModuleNode<'pr>) {
        let context = self.context;
        let Some(inner) =
            constant_path::declaration_prefix(&self.prefix, &node.constant_path())
        else {
            self.state.any = true;
            return;
        };
        let saved = (
            self.state.in_module,
            self.state.foreign,
            self.state.singleton_defs,
        );
        self.state.in_module = true;
        self.state.foreign = false;
        self.state.singleton_defs = module_function_body(node.body().as_ref());
        let saved_prefix = std::mem::replace(&mut self.prefix, inner);
        self.context = EscapeContext::Body;
        if let Some(body) = node.body() {
            self.visit(&body);
        }
        self.context = context;
        self.prefix = saved_prefix;
        self.state.in_module = saved.0;
        self.state.foreign = saved.1;
        self.state.singleton_defs = saved.2;
    }

    fn visit_singleton_class_node(&mut self, node: &ruby_prism::SingletonClassNode<'pr>) {
        let context = self.context;
        let expr = node.expression();
        let own = expr.as_self_node().is_some();
        if !own {
            self.context = Self::nest(context);
            self.visit(&expr);
            self.context = context;
        }
        let saved = self.state.foreign;
        self.state.foreign = !own;
        self.context = if context == EscapeContext::Body {
            EscapeContext::Singleton
        } else {
            Self::nest(context)
        };
        if let Some(body) = node.body() {
            self.visit(&body);
        }
        self.context = context;
        self.state.foreign = saved;
    }

    fn visit_def_node(&mut self, node: &ruby_prism::DefNode<'pr>) {
        let context = self.context;
        let name = call_name_from_id(node.name());
        if MIXIN_HOOK_NAMES.contains(&name.as_str())
            && !matches!(context, EscapeContext::Body | EscapeContext::Singleton)
        {
            self.escape_lexical();
        }
        if let Some(recv) = node.receiver() {
            if recv.as_self_node().is_none() {
                self.context = Self::nest(context);
                self.visit(&recv);
                self.context = context;
            }
        }
        let inner = self.def_context(node);
        self.context = inner;
        if let Some(params) = node.parameters() {
            self.visit(&params.as_node());
        }
        if let Some(body) = node.body() {
            self.visit(&body);
        }
        self.context = context;
    }

    fn visit_block_node(&mut self, node: &ruby_prism::BlockNode<'pr>) {
        let context = self.context;
        self.context = Self::nest(context);
        ruby_prism::visit_block_node(self, node);
        self.context = context;
    }

    fn visit_lambda_node(&mut self, node: &ruby_prism::LambdaNode<'pr>) {
        let context = self.context;
        self.context = Self::nest(context);
        ruby_prism::visit_lambda_node(self, node);
        self.context = context;
    }

    fn visit_constant_read_node(&mut self, node: &ruby_prism::ConstantReadNode<'pr>) {
        self.escape(&node.as_node());
    }

    fn visit_constant_path_node(&mut self, node: &ruby_prism::ConstantPathNode<'pr>) {
        self.escape(&node.as_node());
    }

    fn visit_constant_write_node(&mut self, node: &ruby_prism::ConstantWriteNode<'pr>) {
        let name = constant_string(node.name().as_slice());
        self.walk_write(&name, &node.value());
    }

    fn visit_constant_or_write_node(&mut self, node: &ruby_prism::ConstantOrWriteNode<'pr>) {
        let name = constant_string(node.name().as_slice());
        self.walk_write(&name, &node.value());
    }

    fn visit_constant_and_write_node(&mut self, node: &ruby_prism::ConstantAndWriteNode<'pr>) {
        let name = constant_string(node.name().as_slice());
        self.walk_write(&name, &node.value());
    }

    fn visit_constant_operator_write_node(
        &mut self,
        node: &ruby_prism::ConstantOperatorWriteNode<'pr>,
    ) {
        let name = constant_string(node.name().as_slice());
        self.walk_write(&name, &node.value());
    }

    fn visit_constant_path_write_node(&mut self, node: &ruby_prism::ConstantPathWriteNode<'pr>) {
        let name = path_last_segment(&node.target().as_node());
        self.walk_write(&name, &node.value());
    }

    fn visit_constant_path_or_write_node(
        &mut self,
        node: &ruby_prism::ConstantPathOrWriteNode<'pr>,
    ) {
        let name = path_last_segment(&node.target().as_node());
        self.walk_write(&name, &node.value());
    }

    fn visit_constant_path_and_write_node(
        &mut self,
        node: &ruby_prism::ConstantPathAndWriteNode<'pr>,
    ) {
        let name = path_last_segment(&node.target().as_node());
        self.walk_write(&name, &node.value());
    }

    fn visit_constant_path_operator_write_node(
        &mut self,
        node: &ruby_prism::ConstantPathOperatorWriteNode<'pr>,
    ) {
        let name = path_last_segment(&node.target().as_node());
        self.walk_write(&name, &node.value());
    }

    fn visit_constant_target_node(&mut self, node: &ruby_prism::ConstantTargetNode<'pr>) {
        self.state
            .written
            .insert(constant_string(node.name().as_slice()));
    }

    fn visit_constant_path_target_node(
        &mut self,
        node: &ruby_prism::ConstantPathTargetNode<'pr>,
    ) {
        let name = path_last_segment(&node.as_node());
        self.state.written.insert(name);
    }

    fn visit_self_node(&mut self, _node: &ruby_prism::SelfNode<'pr>) {
        if self.context != EscapeContext::Def {
            self.escape_lexical();
        }
    }

    fn visit_alias_method_node(&mut self, node: &ruby_prism::AliasMethodNode<'pr>) {
        let old = node.old_name();
        let hook = literal_name(&old).is_some_and(|n| MIXIN_HOOK_NAMES.contains(&n.as_str()));
        if hook && !self.state.foreign {
            self.escape_lexical();
        }
    }

    fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
        self.walk_call(node);
    }
}

fn module_function_body(body: Option<&PrismNode<'_>>) -> bool {
    body.and_then(|b| b.as_statements_node()).is_some_and(|stmts| {
        stmts.body().iter().any(|s| {
            s.as_call_node()
                .is_some_and(|c| call_name(&c) == "module_function")
        })
    })
}

fn takes_names(call: &ruby_prism::CallNode<'_>) -> bool {
    let name = call_name(call);
    if call.block().is_some() {
        return false;
    }
    if !(VISIBILITY_TOGGLES.contains(&name.as_str())
        || ATTR_MACROS.contains(&name.as_str())
        || name == "private_constant")
    {
        return false;
    }
    call.arguments().is_none_or(|args| {
        args.arguments().iter().all(|a| {
            a.as_symbol_node().is_some() || a.as_string_node().is_some()
        })
    })
}

fn literal_last_segment(node: &PrismNode<'_>) -> Option<String> {
    let text = literal_name(node)?;
    text.split("::").last().filter(|s| !s.is_empty()).map(str::to_string)
}

fn path_last_segment(node: &PrismNode<'_>) -> String {
    if let Some(r) = node.as_constant_read_node() {
        return constant_string(r.name().as_slice());
    }
    if let Some(p) = node.as_constant_path_node() {
        if let Some(n) = p.name() {
            return constant_string(n.as_slice());
        }
    }
    if let Some(t) = node.as_constant_path_target_node() {
        if let Some(n) = t.name() {
            return constant_string(n.as_slice());
        }
    }
    constant_path::qualified_name(node)
        .and_then(|n| n.split("::").last().map(str::to_string))
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// ValueUses (#3769)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum UseOwner {
    Class,
    Other,
}

struct ValueUses {
    out: Vec<(String, EnvelopeMark)>,
    seen: HashSet<String>,
    mixin_redefined: bool,
    owner: UseOwner,
}

impl ValueUses {
    fn new() -> Self {
        Self {
            out: Vec::new(),
            seen: HashSet::new(),
            mixin_redefined: false,
            owner: UseOwner::Other,
        }
    }

    fn redefined(&mut self) {
        self.mixin_redefined = true;
    }

    fn visit_path(&mut self, node: &PrismNode<'_>) {
        let name = constant_path::qualified_name(node)
            .or_else(|| {
                node.as_constant_path_node()
                    .and_then(|p| p.name())
                    .map(|n| constant_string(n.as_slice()))
            })
            .or_else(|| {
                node.as_constant_path_target_node()
                    .and_then(|p| p.name())
                    .map(|n| constant_string(n.as_slice()))
            })
            .unwrap_or_default();
        if !name.is_empty() {
            self.mark(&name);
        }
        let parent = node
            .as_constant_path_node()
            .and_then(|p| p.parent())
            .or_else(|| node.as_constant_path_target_node().and_then(|p| p.parent()));
        if let Some(parent) = parent {
            if !is_constant(&parent) {
                self.visit(&parent);
            }
        }
    }

    fn mark(&mut self, name: &str) {
        if self.seen.contains(name) {
            return;
        }
        self.seen.insert(name.to_string());
        let written = name.trim_start_matches("::");
        if written.is_empty() {
            return;
        }
        if !written.contains("::") {
            self.out
                .push(("<value-used>".to_string(), EnvelopeMark::ValueUse(written.to_string())));
            return;
        }
        let segments: Vec<&str> = written.split("::").collect();
        for start in 0..segments.len() {
            let suffix = segments[start..].join("::");
            self.out.push((
                "<value-used>".to_string(),
                EnvelopeMark::ValueUse(suffix),
            ));
        }
    }
}

impl<'pr> Visit<'pr> for ValueUses {
    fn visit_constant_read_node(&mut self, node: &ruby_prism::ConstantReadNode<'pr>) {
        self.mark(&constant_string(node.name().as_slice()));
    }

    fn visit_constant_path_node(&mut self, node: &ruby_prism::ConstantPathNode<'pr>) {
        self.visit_path(&node.as_node());
    }

    fn visit_constant_path_target_node(
        &mut self,
        node: &ruby_prism::ConstantPathTargetNode<'pr>,
    ) {
        self.visit_path(&node.as_node());
    }

    fn visit_constant_write_node(&mut self, node: &ruby_prism::ConstantWriteNode<'pr>) {
        self.mark(&constant_string(node.name().as_slice()));
        ruby_prism::visit_constant_write_node(self, node);
    }

    fn visit_constant_or_write_node(&mut self, node: &ruby_prism::ConstantOrWriteNode<'pr>) {
        self.mark(&constant_string(node.name().as_slice()));
        ruby_prism::visit_constant_or_write_node(self, node);
    }

    fn visit_constant_and_write_node(&mut self, node: &ruby_prism::ConstantAndWriteNode<'pr>) {
        self.mark(&constant_string(node.name().as_slice()));
        ruby_prism::visit_constant_and_write_node(self, node);
    }

    fn visit_constant_operator_write_node(
        &mut self,
        node: &ruby_prism::ConstantOperatorWriteNode<'pr>,
    ) {
        self.mark(&constant_string(node.name().as_slice()));
        ruby_prism::visit_constant_operator_write_node(self, node);
    }

    fn visit_constant_target_node(&mut self, node: &ruby_prism::ConstantTargetNode<'pr>) {
        self.mark(&constant_string(node.name().as_slice()));
    }

    fn visit_class_node(&mut self, node: &ruby_prism::ClassNode<'pr>) {
        let owner = self.owner;
        let inner = if meta_class(node) {
            UseOwner::Other
        } else {
            UseOwner::Class
        };
        if let Some(sup) = node.superclass() {
            self.visit(&sup);
        }
        self.owner = inner;
        if let Some(body) = node.body() {
            self.visit(&body);
        }
        self.owner = owner;
    }

    fn visit_module_node(&mut self, node: &ruby_prism::ModuleNode<'pr>) {
        let owner = self.owner;
        self.owner = UseOwner::Other;
        if let Some(body) = node.body() {
            self.visit(&body);
        }
        self.owner = owner;
    }

    fn visit_singleton_class_node(&mut self, node: &ruby_prism::SingletonClassNode<'pr>) {
        let owner = self.owner;
        let expr = node.expression();
        self.visit(&expr);
        self.owner = UseOwner::Other;
        if let Some(body) = node.body() {
            self.visit(&body);
        }
        self.owner = owner;
    }

    fn visit_call_node(&mut self, node: &ruby_prism::CallNode<'pr>) {
        let inv = reflective_invocation(node);
        if let Some(name) = lookup_name(node, inv.as_ref()) {
            self.mark(&name);
        }
        if mixin_definer(node, inv.as_ref()) {
            self.redefined();
        }
        let view = mixin_call_view(node);
        let constant_new = call_name(node) == "new"
            && node.receiver().is_some_and(|r| is_constant(&r));
        if !constant_new {
            if let Some(r) = node.receiver() {
                self.visit(&r);
            }
        }
        if let Some(arguments) = node.arguments() {
            if view.is_some() {
                for arg in arguments.arguments().iter() {
                    if !is_constant(&arg) {
                        self.visit(&arg);
                    }
                }
            } else {
                self.visit(&arguments.as_node());
            }
        }
        if let Some(block) = node.block() {
            self.visit(&block);
        }
    }

    fn visit_def_node(&mut self, node: &ruby_prism::DefNode<'pr>) {
        let name = call_name_from_id(node.name());
        if mixin_method(&name)
            && (node.receiver().is_some() || self.owner != UseOwner::Class)
        {
            self.redefined();
        }
        ruby_prism::visit_def_node(self, node);
    }

    fn visit_alias_method_node(&mut self, node: &ruby_prism::AliasMethodNode<'pr>) {
        if literal_name(&node.new_name()).is_some_and(|n| mixin_method(&n)) {
            self.redefined();
        }
        ruby_prism::visit_alias_method_node(self, node);
    }
}

fn meta_class(class: &ruby_prism::ClassNode<'_>) -> bool {
    let name_of = |n: &PrismNode<'_>| -> Option<String> {
        if let Some(r) = n.as_constant_read_node() {
            return Some(constant_string(r.name().as_slice()));
        }
        if let Some(p) = n.as_constant_path_node() {
            if p.parent().is_none() {
                return p.name().map(|n| constant_string(n.as_slice()));
            }
        }
        None
    };
    name_of(&class.constant_path())
        .or_else(|| class.superclass().and_then(|s| name_of(&s)))
        .is_some_and(|n| n == "Module" || n == "Class")
}

fn mixin_method(name: &str) -> bool {
    MIXIN_KINDS.contains(&name) || MIXIN_INTERNALS.contains(&name)
}

fn lookup_name(call: &ruby_prism::CallNode<'_>, inv: Option<&Invocation<'_>>) -> Option<String> {
    let name = call_name(call);
    if matches!(name.as_str(), "constantize" | "safe_constantize") {
        return call.receiver().and_then(|r| literal_name(&r));
    }
    if let Some(inv) = inv {
        if !matches!(
            inv.method_name.as_deref(),
            Some("const_get" | "const_set" | "remove_const")
        ) {
            return None;
        }
        return invocation_argument_nodes(inv)
            .and_then(|a| a.first().map(node_copy))
            .and_then(|n| literal_name(&n));
    }
    if matches!(name.as_str(), "const_get" | "const_set" | "remove_const") {
        return call_args(call).first().and_then(literal_name);
    }
    None
}

fn mixin_definer(call: &ruby_prism::CallNode<'_>, inv: Option<&Invocation<'_>>) -> bool {
    let args = if let Some(inv) = inv {
        if !inv
            .method_name
            .as_deref()
            .is_some_and(|m| DEFINER_NAME_CALLS.contains(&m))
        {
            return false;
        }
        invocation_argument_nodes(inv)
    } else {
        if !DEFINER_NAME_CALLS.contains(&call_name(call).as_str()) {
            return false;
        }
        Some(call_args(call))
    };
    args.and_then(|a| a.first().and_then(|n| literal_name(n)))
        .is_some_and(|n| mixin_method(&n))
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

pub(crate) fn collect_mixin_marks(root: &PrismNode<'_>) -> Vec<(String, EnvelopeMark)> {
    let mut collector = Collector {
        root: node_copy(root),
        out: Vec::new(),
        prefix: Vec::new(),
        in_def: 0,
        singleton_ctx: false,
        defs: Vec::new(),
    };
    collector.visit(root);

    let mut escaper = Escaper::new();
    escaper.visit(root);
    escaper.record_marks(&mut collector.out);

    let mut uses = ValueUses::new();
    uses.visit(root);
    collector.out.extend(uses.out);
    if uses.mixin_redefined {
        collector
            .out
            .push(("<value-used>".to_string(), EnvelopeMark::MixinRedefined));
    }
    collector.out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse;

    fn marks(src: &str) -> Vec<(String, EnvelopeMark)> {
        let result = parse(src.as_bytes());
        collect_mixin_marks(&result.node())
    }

    fn has(ms: &[(String, EnvelopeMark)], owner: &str, mark: &EnvelopeMark) -> bool {
        ms.iter().any(|(o, m)| o == owner && m == mark)
    }

    #[test]
    fn class_mixed_on_local_receiver_marks_the_module() {
        let ms = marks("module Loud\n def greet = 1\nend\nk = Page\nk.prepend(Loud)\n");
        assert!(has(&ms, "Loud", &EnvelopeMark::ClassMixed));
        assert!(has(&ms, "Loud", &EnvelopeMark::Module));
    }

    #[test]
    fn constant_alias_and_via_marks() {
        let ms = marks("K = Page\nK.prepend(Loud)\n");
        assert!(has(&ms, "K", &EnvelopeMark::ConstantAlias));
        assert!(has(&ms, "Loud", &EnvelopeMark::ClassMixedVia("K".to_string())));
    }

    #[test]
    fn hook_host_and_escaped_constant() {
        let ms = marks(
            "module T\n def self.included(base)\n  base.prepend(Loud)\n end\nend\nU = T\n",
        );
        assert!(has(&ms, "T", &EnvelopeMark::HookMixes("Loud".to_string())));
        assert!(has(&ms, "T", &EnvelopeMark::HookTargets));
        assert!(has(&ms, "<hook-reach>", &EnvelopeMark::Escaped("T".to_string())));
    }

    #[test]
    fn non_constant_mixin_argument_reaches_any() {
        let ms = marks("class Z\n include(ENV[\"X\"] ? Comparable : Comparable)\nend\n");
        assert!(has(&ms, "<hook-reach>", &EnvelopeMark::ClassReachedAny));
    }

    #[test]
    fn singleton_class_of_constructed_object_marks_on_class() {
        let ms = marks("x = Page.new\nx.singleton_class.prepend(Loud)\n");
        assert!(has(&ms, "Loud", &EnvelopeMark::ClassMixedOn("Page".to_string())));
        assert!(!has(&ms, "Loud", &EnvelopeMark::ClassMixed));
    }

    #[test]
    fn value_use_and_inert_marks() {
        let ms = marks("module L\n include D\nend\nU = L\n");
        assert!(has(&ms, "L", &EnvelopeMark::Module));
        assert!(!has(&ms, "L", &EnvelopeMark::NotInert));
        assert!(has(&ms, "<value-used>", &EnvelopeMark::ValueUse("L".to_string())));
    }

    #[test]
    fn hook_rebound_parameter_is_not_a_host() {
        let ms = marks(
            "module T\n def self.extended(base)\n  base = Page\n  base.prepend(Loud)\n end\nend\n",
        );
        assert!(!has(&ms, "T", &EnvelopeMark::HookMixes("Loud".to_string())));
        assert!(has(&ms, "Loud", &EnvelopeMark::ClassMixed));
    }

    #[test]
    fn non_inert_module_body_and_built_module() {
        let ms = marks("module M\n attr_accessor(*NAMES)\nend\nK = Module.new do\n def y = 1\nend\n");
        assert!(has(&ms, "M", &EnvelopeMark::NotInert));
        assert!(has(&ms, "K", &EnvelopeMark::Module));
        assert!(has(&ms, "K", &EnvelopeMark::NotInert));
    }

    #[test]
    fn mixin_redefinition_and_value_use_segments() {
        let ms = marks("class Class\n def prepend(x) = x\nend\nU = Object::L\n");
        assert!(has(&ms, "<value-used>", &EnvelopeMark::MixinRedefined));
        assert!(has(&ms, "<value-used>", &EnvelopeMark::ValueUse("L".to_string())));
        assert!(has(&ms, "<value-used>", &EnvelopeMark::ValueUse("Object::L".to_string())));
    }

    #[test]
    fn object_extension_marks_unnamed_and_named() {
        let ms = marks("o = Object.new\no.extend(Loud)\no.extend(helper)\n");
        assert!(has(&ms, "Loud", &EnvelopeMark::ObjectExtended));
        assert!(has(&ms, "?", &EnvelopeMark::ObjectExtended));
    }

    #[test]
    fn concern_and_body_call_marks() {
        let ms = marks(
            "module C\n extend ActiveSupport::Concern\n included do\n  validates :x\n end\nend\n",
        );
        assert!(has(&ms, "C", &EnvelopeMark::ConcernClassMethods));
        assert!(has(&ms, "C", &EnvelopeMark::BodyCall("included".to_string())));
        assert!(has(
            &ms,
            "C",
            &EnvelopeMark::HookBodyCall {
                hook: "included".to_string(),
                name: "validates".to_string()
            }
        ));
    }
}
