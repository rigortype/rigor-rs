//! Port of the reference's `Builtins::CRubyDefiners.defines?` — whether the
//! offline CRuby catalogue proves CRuby defines a method on a core class or
//! module itself. Built from the pinned reference's
//! `data/builtins/ruby_core/*.yml` (v0.4.8, `bbea1bac`): each class's
//! `instance_methods` and `aliases`, skipping a class or method entry marked
//! `rdoc_only`. Singleton methods, `undefined:` and `purity:` are not read.
//!
//! Core RBS is not this record: it redeclares inherited methods on a subclass
//! (`Integer#quo` and `File#to_path`, whose CRuby owners are `Numeric` and
//! `IO`) and declares methods CRuby no longer defines (`Process::Status#&`,
//! `Pathname#taint`). A class or method the catalogue does not list is not
//! proven.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

/// Does the catalogue prove CRuby defines `method_name` on `class_name`
/// itself? One leading `::` is stripped from the class name.
pub(crate) fn defines(class_name: &str, method_name: &str) -> bool {
    let class = class_name.strip_prefix("::").unwrap_or(class_name);
    index()
        .get(class)
        .is_some_and(|methods| methods.contains(method_name))
}

fn index() -> &'static HashMap<&'static str, HashSet<&'static str>> {
    static INDEX: OnceLock<HashMap<&'static str, HashSet<&'static str>>> = OnceLock::new();
    INDEX.get_or_init(|| {
        TABLE
            .iter()
            .map(|(class, methods)| (*class, methods.iter().copied().collect()))
            .collect()
    })
}

/// Generated from the pinned reference's `data/builtins/ruby_core/*.yml`.
static TABLE: &[(&str, &[&str])] = &[
    ("Array", &["&", "*", "+", "-", "<<", "<=>", "==", "[]", "[]=", "all?", "any?", "append", "assoc", "at", "bsearch", "bsearch_index", "clear", "collect", "collect!", "combination", "compact", "compact!", "concat", "count", "cycle", "deconstruct", "delete", "delete_at", "delete_if", "detect", "difference", "dig", "drop", "drop_while", "each", "each_index", "empty?", "eql?", "fetch", "fetch_values", "fill", "filter", "filter!", "find", "find_index", "first", "flatten", "flatten!", "freeze", "hash", "include?", "index", "initialize", "initialize_copy", "insert", "inspect", "intersect?", "intersection", "join", "keep_if", "last", "length", "map", "map!", "max", "min", "minmax", "none?", "one?", "permutation", "pop", "prepend", "product", "push", "rassoc", "reject", "reject!", "repeated_combination", "repeated_permutation", "replace", "reverse", "reverse!", "reverse_each", "rfind", "rindex", "rotate", "rotate!", "sample", "select", "select!", "shift", "shuffle", "shuffle!", "size", "slice", "slice!", "sort", "sort!", "sort_by!", "sum", "take", "take_while", "to_a", "to_ary", "to_h", "to_s", "transpose", "union", "uniq", "uniq!", "unshift", "values_at", "zip", "|"]),
    ("Comparable", &["<", "<=", "==", ">", ">=", "between?", "clamp"]),
    ("Complex", &["*", "**", "+", "-", "-@", "/", "<=>", "==", "abs", "abs2", "angle", "arg", "coerce", "conj", "conjugate", "denominator", "eql?", "fdiv", "finite?", "hash", "imag", "imaginary", "infinite?", "inspect", "magnitude", "numerator", "phase", "polar", "quo", "rationalize", "real", "real?", "rect", "rectangular", "to_c", "to_f", "to_i", "to_r", "to_s"]),
    ("Data", &["==", "deconstruct", "deconstruct_keys", "eql?", "hash", "initialize", "initialize_copy", "inspect", "members", "to_h", "to_s", "with"]),
    ("Date", &["+", "-", "<<", "<=>", "===", ">>", "ajd", "amjd", "asctime", "ctime", "cwday", "cweek", "cwyear", "day", "day_fraction", "deconstruct_keys", "downto", "england", "eql?", "fill", "friday?", "gregorian", "gregorian?", "hash", "httpdate", "infinite?", "initialize", "initialize_copy", "inspect", "inspect_raw", "iso8601", "italy", "jd", "jisx0301", "julian", "julian?", "ld", "leap?", "marshal_dump", "marshal_dump_old", "marshal_load", "mday", "mjd", "mon", "monday?", "month", "new_start", "next", "next_day", "next_month", "next_year", "nth_kday?", "prev_day", "prev_month", "prev_year", "rfc2822", "rfc3339", "rfc822", "saturday?", "start", "step", "strftime", "succ", "sunday?", "thursday?", "to_date", "to_datetime", "to_s", "to_time", "tuesday?", "upto", "wday", "wednesday?", "xmlschema", "yday", "year"]),
    ("DateTime", &["deconstruct_keys", "hour", "iso8601", "jisx0301", "min", "minute", "new_offset", "offset", "rfc3339", "sec", "sec_fraction", "second", "second_fraction", "strftime", "to_date", "to_datetime", "to_s", "to_time", "xmlschema", "zone"]),
    ("Encoding", &["_dump", "ascii_compatible?", "dummy?", "inspect", "names", "to_s"]),
    ("Enumerable", &["all?", "any?", "chunk", "chunk_while", "collect", "collect_concat", "compact", "count", "cycle", "detect", "drop", "drop_while", "each_cons", "each_entry", "each_slice", "each_with_index", "each_with_object", "entries", "filter", "filter_map", "find", "find_all", "find_index", "first", "flat_map", "grep", "grep_v", "group_by", "include?", "inject", "map", "max", "max_by", "member?", "min", "min_by", "minmax", "minmax_by", "none?", "one?", "partition", "reduce", "reject", "reverse_each", "select", "slice_after", "slice_before", "slice_when", "sort", "sort_by", "sum", "take", "take_while", "tally", "to_a", "to_h", "uniq", "zip"]),
    ("Exception", &["==", "backtrace", "backtrace_locations", "cause", "detailed_message", "exception", "full_message", "initialize", "inspect", "message", "set_backtrace", "to_s"]),
    ("File", &["atime", "birthtime", "chmod", "chown", "ctime", "flock", "lstat", "mtime", "size", "truncate"]),
    ("Float", &["%", "*", "**", "+", "-", "-@", "/", "<", "<=", "<=>", "==", "===", ">", ">=", "abs", "ceil", "coerce", "divmod", "eql?", "fdiv", "finite?", "floor", "hash", "infinite?", "inspect", "magnitude", "modulo", "nan?", "negative?", "next_float", "positive?", "prev_float", "quo", "round", "to_f", "to_i", "to_int", "to_s", "truncate", "zero?"]),
    ("FrozenError", &["initialize", "receiver"]),
    ("Hash", &["<", "<=", "==", ">", ">=", "[]", "[]=", "any?", "assoc", "clear", "compact", "compact!", "compare_by_identity", "compare_by_identity?", "deconstruct_keys", "default", "default=", "default_proc", "default_proc=", "delete", "delete_if", "dig", "each", "each_key", "each_pair", "each_value", "empty?", "eql?", "except", "fetch", "fetch_values", "filter", "filter!", "flatten", "freeze", "has_key?", "has_value?", "hash", "include?", "initialize", "initialize_copy", "inspect", "invert", "keep_if", "key", "key?", "keys", "length", "member?", "merge", "merge!", "rassoc", "rehash", "reject", "reject!", "replace", "select", "select!", "shift", "size", "slice", "store", "to_a", "to_h", "to_hash", "to_proc", "to_s", "transform_keys", "transform_keys!", "transform_values", "transform_values!", "update", "value?", "values", "values_at"]),
    ("IO", &["<<", "advise", "autoclose=", "autoclose?", "binmode", "binmode?", "close", "close_on_exec=", "close_on_exec?", "close_read", "close_write", "closed?", "each", "each_byte", "each_char", "each_codepoint", "each_line", "eof", "eof?", "external_encoding", "fcntl", "fdatasync", "fileno", "flush", "fsync", "getbyte", "getc", "gets", "initialize", "initialize_copy", "inspect", "internal_encoding", "ioctl", "isatty", "lineno", "lineno=", "path", "pid", "pos", "pos=", "pread", "print", "printf", "putc", "puts", "pwrite", "read", "read_nonblock", "readbyte", "readchar", "readline", "readlines", "readpartial", "reopen", "rewind", "seek", "set_encoding", "set_encoding_by_bom", "sync", "sync=", "sysread", "sysseek", "syswrite", "tell", "timeout", "timeout=", "to_i", "to_io", "to_path", "tty?", "ungetbyte", "ungetc", "wait", "wait_priority", "wait_readable", "wait_writable", "write", "write_nonblock"]),
    ("Integer", &["%", "&", "*", "**", "+", "-", "-@", "/", "<", "<<", "<=", "<=>", "==", "===", ">", ">=", ">>", "[]", "^", "abs", "allbits?", "anybits?", "bit_length", "ceil", "ceildiv", "chr", "denominator", "digits", "div", "divmod", "downto", "even?", "fdiv", "floor", "inspect", "integer?", "magnitude", "modulo", "next", "nobits?", "numerator", "odd?", "ord", "pow", "pred", "remainder", "round", "size", "succ", "times", "to_f", "to_i", "to_int", "to_s", "truncate", "upto", "zero?", "|", "~"]),
    ("KeyError", &["initialize", "key", "receiver"]),
    ("LocalJumpError", &["exit_value", "reason"]),
    ("MatchData", &["==", "[]", "begin", "bytebegin", "byteend", "byteoffset", "captures", "deconstruct", "deconstruct_keys", "end", "eql?", "hash", "initialize_copy", "inspect", "length", "match", "match_length", "named_captures", "names", "offset", "post_match", "pre_match", "regexp", "size", "string", "to_a", "to_s", "values_at"]),
    ("Method", &["<<", "==", "===", ">>", "[]", "arity", "box", "call", "clone", "curry", "dup", "eql?", "hash", "inspect", "name", "original_name", "owner", "parameters", "receiver", "source_location", "super_method", "to_proc", "to_s", "unbind"]),
    ("NameError", &["initialize", "local_variables", "name", "receiver"]),
    ("NoMatchingPatternKeyError", &["initialize", "key", "matchee"]),
    ("NoMethodError", &["args", "initialize", "private_call?"]),
    ("Numeric", &["%", "+@", "-@", "<=>", "abs", "ceil", "clone", "coerce", "conj", "conjugate", "div", "divmod", "dup", "eql?", "fdiv", "finite?", "floor", "i", "imag", "imaginary", "infinite?", "integer?", "magnitude", "modulo", "negative?", "nonzero?", "positive?", "real", "real?", "remainder", "round", "singleton_method_added", "step", "to_int", "truncate", "zero?"]),
    ("Pathname", &["+", "/", "<=>", "==", "===", "absolute?", "add_trailing_separator", "ascend", "atime", "basename", "binread", "binwrite", "birthtime", "blockdev?", "chardev?", "children", "chmod", "chop_basename", "chown", "cleanpath", "cleanpath_aggressive", "cleanpath_conservative", "ctime", "del_trailing_separator", "delete", "descend", "directory?", "dirname", "each_child", "each_entry", "each_filename", "each_line", "empty?", "entries", "eql?", "executable?", "executable_real?", "exist?", "expand_path", "extname", "file?", "fnmatch", "fnmatch?", "freeze", "ftype", "glob", "grpowned?", "has_trailing_separator?", "hash", "initialize", "inspect", "join", "lchmod", "lchown", "lstat", "lutime", "make_link", "make_symlink", "mkdir", "mkpath", "mountpoint?", "mtime", "open", "opendir", "owned?", "parent", "pipe?", "plus", "prepend_prefix", "read", "readable?", "readable_real?", "readlines", "readlink", "realdirpath", "realpath", "relative?", "relative_path_from", "rename", "rmdir", "root?", "setgid?", "setuid?", "size", "size?", "socket?", "split", "split_names", "stat", "sticky?", "sub", "sub_ext", "symlink?", "sysopen", "to_path", "to_s", "truncate", "unlink", "utime", "world_readable?", "world_writable?", "writable?", "writable_real?", "write", "zero?"]),
    ("Proc", &["<<", "==", ">>", "arity", "binding", "clone", "curry", "dup", "eql?", "hash", "inspect", "lambda?", "parameters", "ruby2_keywords", "source_location", "to_proc", "to_s"]),
    ("Random", &["==", "initialize_copy"]),
    ("Range", &["%", "==", "===", "begin", "bsearch", "count", "cover?", "each", "end", "entries", "eql?", "exclude_end?", "first", "hash", "include?", "initialize", "initialize_copy", "inspect", "last", "max", "member?", "min", "minmax", "overlap?", "reverse_each", "size", "step", "to_a", "to_s", "to_set"]),
    ("Rational", &["*", "**", "+", "-", "-@", "/", "<=>", "==", "abs", "ceil", "coerce", "denominator", "fdiv", "floor", "hash", "inspect", "magnitude", "negative?", "numerator", "positive?", "quo", "rationalize", "round", "to_f", "to_i", "to_r", "to_s", "truncate"]),
    ("Regexp", &["==", "===", "=~", "casefold?", "encoding", "eql?", "fixed_encoding?", "hash", "initialize", "initialize_copy", "inspect", "match", "match?", "named_captures", "names", "options", "source", "timeout", "to_s", "~"]),
    ("Set", &["&", "+", "-", "<", "<<", "<=", "<=>", "==", "===", ">", ">=", "^", "add", "add?", "classify", "clear", "collect!", "compare_by_identity", "compare_by_identity?", "delete", "delete?", "delete_if", "difference", "disjoint?", "divide", "each", "empty?", "eql?", "filter!", "flatten", "flatten!", "hash", "include?", "initialize", "initialize_copy", "inspect", "intersect?", "intersection", "join", "keep_if", "length", "map!", "member?", "merge", "proper_subset?", "proper_superset?", "reject!", "replace", "reset", "select!", "size", "subset?", "subtract", "superset?", "to_a", "to_s", "to_set", "union", "|"]),
    ("String", &["%", "*", "+", "+@", "-@", "<<", "<=>", "==", "===", "=~", "[]", "[]=", "append_as_bytes", "ascii_only?", "b", "byteindex", "byterindex", "bytes", "bytesize", "byteslice", "bytesplice", "capitalize", "capitalize!", "casecmp", "casecmp?", "center", "chars", "chomp", "chomp!", "chop", "chop!", "chr", "clear", "codepoints", "concat", "count", "crypt", "dedup", "delete", "delete!", "delete_prefix", "delete_prefix!", "delete_suffix", "delete_suffix!", "downcase", "downcase!", "dump", "dup", "each_byte", "each_char", "each_codepoint", "each_grapheme_cluster", "each_line", "empty?", "encoding", "end_with?", "eql?", "force_encoding", "freeze", "getbyte", "grapheme_clusters", "gsub", "gsub!", "hash", "hex", "include?", "index", "initialize", "initialize_copy", "insert", "inspect", "intern", "length", "lines", "ljust", "lstrip", "lstrip!", "match", "match?", "next", "next!", "oct", "ord", "partition", "prepend", "replace", "reverse", "reverse!", "rindex", "rjust", "rpartition", "rstrip", "rstrip!", "scan", "scrub", "scrub!", "setbyte", "size", "slice", "slice!", "split", "squeeze", "squeeze!", "start_with?", "strip", "strip!", "sub", "sub!", "succ", "succ!", "sum", "swapcase", "swapcase!", "to_f", "to_i", "to_s", "to_str", "to_sym", "tr", "tr!", "tr_s", "tr_s!", "undump", "unicode_normalize", "unicode_normalize!", "unicode_normalized?", "upcase", "upcase!", "upto", "valid_encoding?"]),
    ("Struct", &["==", "[]", "[]=", "deconstruct", "deconstruct_keys", "dig", "each", "each_pair", "eql?", "filter", "hash", "initialize", "initialize_copy", "inspect", "length", "members", "select", "size", "to_a", "to_h", "to_s", "values", "values_at"]),
    ("Symbol", &["<=>", "==", "===", "=~", "[]", "capitalize", "casecmp", "casecmp?", "downcase", "empty?", "encoding", "end_with?", "inspect", "length", "match", "match?", "next", "size", "slice", "start_with?", "succ", "swapcase", "to_proc", "upcase"]),
    ("SyntaxError", &["initialize"]),
    ("SystemCallError", &["errno", "initialize"]),
    ("SystemExit", &["initialize", "status", "success?"]),
    ("Time", &["+", "-", "<=>", "asctime", "ceil", "ctime", "day", "deconstruct_keys", "dst?", "eql?", "floor", "friday?", "getgm", "getlocal", "getutc", "gmt?", "gmt_offset", "gmtime", "gmtoff", "hash", "hour", "initialize", "initialize_copy", "inspect", "isdst", "iso8601", "localtime", "mday", "min", "mon", "monday?", "month", "nsec", "round", "saturday?", "sec", "strftime", "subsec", "sunday?", "thursday?", "to_a", "to_f", "to_i", "to_r", "to_s", "tuesday?", "tv_nsec", "tv_sec", "tv_usec", "usec", "utc", "utc?", "utc_offset", "wday", "wednesday?", "xmlschema", "yday", "year", "zone"]),
    ("UnboundMethod", &["==", "arity", "bind", "bind_call", "clone", "dup", "eql?", "hash", "inspect", "name", "original_name", "owner", "parameters", "source_location", "super_method", "to_s"]),
    ("Warning", &["warn"]),
];

#[cfg(test)]
mod tests {
    use super::defines;

    #[test]
    fn integer_methods_come_from_the_catalogue() {
        assert!(!defines("Integer", "quo"));
        assert!(defines("Integer", "digits"));
        assert!(defines("Integer", "floor"));
        assert!(defines("::Integer", "digits"));
        assert!(!defines("Numeric", "quo"));
    }

    #[test]
    fn listed_classes_and_methods_are_proven() {
        assert!(defines("String", "center"));
        assert!(defines("Comparable", "clamp"));
        assert!(defines("IO", "to_path"));
    }

    #[test]
    fn unlisted_and_rdoc_only_entries_are_not_proven() {
        assert!(!defines("File", "to_path"));
        assert!(!defines("Pathname", "taint"));
        assert!(!defines("Random", "seed"));
        assert!(!defines("ARGF", "each"));
    }
}
