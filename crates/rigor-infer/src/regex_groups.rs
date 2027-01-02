//! Port of `Rigor::Inference::Narrowing::RegexGroups`
//! (`reference/rigor/lib/rigor/inference/narrowing/regex_groups.rb` at
//! v0.5.1): what a successful match of a regex source sets: for each capture
//! group, and for each group name, whether every match sets it (`Required`),
//! no match ever sets it (`Never`: inside a negative lookaround), some match
//! provably leaves it unset (`Optional`), or the engine cannot tell (absent
//! from the statuses, read as unknown); and how many groups the pattern
//! numbers.
//!
//! [`analyze`] parses the source with the same small recursive descent that
//! follows Onigmo's Ruby syntax for the forms it knows and gives up on the
//! rest: a source it cannot read for certain answers `None`, and every caller
//! then keeps the RBS answer. It gives up on a stacked quantifier (`(a){2}?`),
//! a bracket class holding a nested class other than a POSIX bracket, a
//! `(?#…)` comment holding a backslash or followed by a quantifier, an option
//! group that names `x`, a subexpression call (`\g<1>`), an unknown `(?`
//! form, an unbalanced parenthesis, and a quantifier with nothing to repeat.
//! In extended (`x`) mode it drops unescaped whitespace and `#` comments
//! outside a bracket class, as Onigmo does.
//!
//! The statuses are one-directional: `Optional` is said only where the walk
//! sees a way to match without the group, `Required` only where every way
//! sets it, and `Never` only where the group sits inside a negative
//! lookaround, which never participates in the match; any doubt is unknown.

use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum GroupKey {
    Index(usize),
    Name(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    Required,
    Optional,
    Never,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Analysis {
    pub count: Option<usize>,
    pub statuses: BTreeMap<GroupKey, Status>,
}

/// The 1-based indices of the groups every match of `analysis` sets.
pub(crate) fn required_indices(analysis: Option<&Analysis>) -> BTreeSet<usize> {
    let Some(analysis) = analysis else {
        return BTreeSet::new();
    };
    analysis
        .statuses
        .iter()
        .filter_map(|(key, status)| match (key, status) {
            (GroupKey::Index(index), Status::Required) => Some(*index),
            _ => None,
        })
        .collect()
}

/// Issue #1476 — the 1-based indices of the groups no match of `analysis`
/// ever sets: inside a negative lookaround, which never participates in the
/// match. Their `$N` reads `nil` on the match edge.
pub(crate) fn never_indices(analysis: Option<&Analysis>) -> BTreeSet<usize> {
    let Some(analysis) = analysis else {
        return BTreeSet::new();
    };
    analysis
        .statuses
        .iter()
        .filter_map(|(key, status)| match (key, status) {
            (GroupKey::Index(index), Status::Never) => Some(*index),
            _ => None,
        })
        .collect()
}

/// Whether `source` carries a back-reference escape outside a bracket class
/// (`Parser#backreference`). A back-reference fails the match where its group
/// is unset, so `analyze` keeps only the required statuses then; callers that
/// fill in dropped names must not read them as may-be-unset (#4058).
pub(crate) fn backreference(source: &str, extended: bool) -> bool {
    let mut parser = Parser::new(source, extended, false);
    parser.parse().is_ok() && parser.backreference
}

/// The [`Analysis`] of `source`, or `None` when the walk does not read it.
pub(crate) fn analyze(source: &str, extended: bool) -> Option<Analysis> {
    if stacked_quantifier(source) {
        return None;
    }

    let mut parser = Parser::new(source, extended, false);
    let mut root = parser.parse().ok()?;
    if parser.groups.iter().any(|group| group.name.is_some()) {
        parser = Parser::new(source, extended, true);
        root = parser.parse().ok()?;
    }
    let mut statuses = BTreeMap::new();
    group_statuses(&root, Context::Required, &mut statuses);
    name_statuses(&root, &parser.groups, &mut statuses);
    let required: BTreeMap<GroupKey, Status> = statuses
        .iter()
        .filter(|(_, status)| **status == Status::Required)
        .map(|(key, status)| (key.clone(), *status))
        .collect();
    if parser.scoped_options {
        return Some(Analysis {
            count: None,
            statuses: required,
        });
    }
    if parser.backreference {
        return Some(Analysis {
            count: Some(parser.count()),
            statuses: required,
        });
    }
    Some(Analysis {
        count: Some(parser.count()),
        statuses,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Context {
    Required,
    Optional,
    Never,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GroupKind {
    /// A plain `(…)` group (capturing unless the pattern is named).
    Capture,
    Plain,
    Look,
    Never,
    Absence,
    Conditional,
}

#[derive(Clone, Debug)]
struct Group {
    kind: GroupKind,
    index: Option<usize>,
    name: Option<String>,
    body: Alternation,
}

type Alternation = Vec<Sequence>;
type Sequence = Vec<(Atom, bool)>;

#[derive(Clone, Debug)]
enum Atom {
    Char,
    Zero,
    Group(Group),
}

/// `STACKED_QUANTIFIER = /\+[?+]?[*{]|\+[?+][?+]|\}[*+?{]/`.
fn stacked_quantifier(source: &str) -> bool {
    let chars: Vec<char> = source.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '+' => {
                // `\+[?+]?[*{]` or `\+[?+][?+]`.
                if let Some(&next) = chars.get(i + 1) {
                    if matches!(next, '?' | '+') {
                        if let Some(&after) = chars.get(i + 2) {
                            if matches!(after, '?' | '+') {
                                return true;
                            }
                        }
                    }
                }
                let after_opt = if matches!(chars.get(i + 1), Some('?' | '+')) {
                    i + 2
                } else {
                    i + 1
                };
                if matches!(chars.get(after_opt), Some('*' | '{')) {
                    return true;
                }
            }
            '}' => {
                if matches!(chars.get(i + 1), Some('*' | '+' | '?' | '{')) {
                    return true;
                }
            }
            _ => {}
        }
        i += 1;
    }
    false
}

fn extended_space(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\n' | '\r' | '\u{c}')
}

fn zero_width_escape(ch: char) -> bool {
    "AzZbBGK123456789k".contains(ch)
}

fn backreference_escape(ch: char) -> bool {
    "123456789k".contains(ch)
}

fn quantifier_start(ch: char) -> bool {
    matches!(ch, '?' | '*' | '+' | '{')
}

/// `INTERVAL = /\G\{(?:(\d+)(?:,\d*)?|,\d+)\}/` matched at `pos`:
/// `(end_position, minimum)`.
fn interval_at(chars: &[char], pos: usize) -> Option<(usize, usize)> {
    if chars.get(pos) != Some(&'{') {
        return None;
    }
    let mut i = pos + 1;
    let digits_start = i;
    while chars.get(i).is_some_and(|c| c.is_ascii_digit()) {
        i += 1;
    }
    let first_digits = i - digits_start;
    if first_digits > 0 {
        let min: usize = chars[digits_start..i]
            .iter()
            .collect::<String>()
            .parse()
            .unwrap_or(1);
        if chars.get(i) == Some(&',') {
            i += 1;
            while chars.get(i).is_some_and(|c| c.is_ascii_digit()) {
                i += 1;
            }
        }
        if chars.get(i) == Some(&'}') {
            return Some((i + 1, min));
        }
        return None;
    }
    if chars.get(i) != Some(&',') {
        return None;
    }
    i += 1;
    let second_start = i;
    while chars.get(i).is_some_and(|c| c.is_ascii_digit()) {
        i += 1;
    }
    if i == second_start || chars.get(i) != Some(&'}') {
        return None;
    }
    // `{,\d+}`: the reference reads `match[1].to_i` where group 1 is nil;
    // treat it as minimum 0 (the Ruby regex semantics).
    Some((i + 1, 0))
}

/// `OPTION_GROUP = /\G\?([imxadu]*(?:-[imxadu]*)?)([:)])/` at `pos`:
/// `(end_position, options, terminator)`.
fn option_group_at(chars: &[char], pos: usize) -> Option<(usize, String, char)> {
    if chars.get(pos) != Some(&'?') {
        return None;
    }
    let mut i = pos + 1;
    let mut options = String::new();
    while chars
        .get(i)
        .is_some_and(|c| "imxadu".contains(*c))
    {
        options.push(chars[i]);
        i += 1;
    }
    if chars.get(i) == Some(&'-') {
        options.push('-');
        i += 1;
        while chars
            .get(i)
            .is_some_and(|c| "imxadu".contains(*c))
        {
            options.push(chars[i]);
            i += 1;
        }
    }
    let terminator = *chars.get(i)?;
    if terminator != ':' && terminator != ')' {
        return None;
    }
    Some((i + 1, options, terminator))
}

/// `NAMED_GROUP = /\G\?(?:<([A-Za-z_]\w*)>|'([A-Za-z_]\w*)')/` at `pos`:
/// `(end_position, name)`.
fn named_group_at(chars: &[char], pos: usize) -> Option<(usize, String)> {
    if chars.get(pos) != Some(&'?') {
        return None;
    }
    let terminator = match chars.get(pos + 1) {
        Some(&'<') => '>',
        Some(&'\'') => '\'',
        _ => return None,
    };
    let name_start = pos + 2;
    let first = *chars.get(name_start)?;
    if !(first.is_ascii_alphabetic() || first == '_') {
        return None;
    }
    let mut i = name_start + 1;
    while chars
        .get(i)
        .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_')
    {
        i += 1;
    }
    if chars.get(i) != Some(&terminator) {
        return None;
    }
    Some((i + 1, chars[name_start..i].iter().collect()))
}

/// `POSIX_BRACKET = /\G:\^?[a-z]+:\]/` matched at `pos`.
fn posix_bracket_end(chars: &[char], pos: usize) -> Option<usize> {
    if chars.get(pos) != Some(&':') {
        return None;
    }
    let mut i = pos + 1;
    if chars.get(i) == Some(&'^') {
        i += 1;
    }
    let letters_start = i;
    while chars.get(i).is_some_and(|c| c.is_ascii_lowercase()) {
        i += 1;
    }
    if i == letters_start {
        return None;
    }
    if chars.get(i) != Some(&':') || chars.get(i + 1) != Some(&']') {
        return None;
    }
    Some(i + 2)
}

struct Parser {
    source: Vec<char>,
    extended: bool,
    pos: usize,
    groups: Vec<Group>,
    named: bool,
    scoped_options: bool,
    backreference: bool,
}

impl Parser {
    fn new(source: &str, extended: bool, named: bool) -> Self {
        Self {
            source: source.chars().collect(),
            extended,
            pos: 0,
            groups: Vec::new(),
            named,
            scoped_options: false,
            backreference: false,
        }
    }

    fn count(&self) -> usize {
        self.groups.iter().filter(|group| group.index.is_some()).count()
    }

    fn parse(&mut self) -> Result<Alternation, ()> {
        let root = self.alternation()?;
        if self.pos != self.source.len() {
            return Err(());
        }
        Ok(root)
    }

    fn peek(&self) -> Option<char> {
        self.source.get(self.pos).copied()
    }

    fn alternation(&mut self) -> Result<Alternation, ()> {
        let mut branches = vec![self.sequence()?];
        while self.peek() == Some('|') {
            self.pos += 1;
            branches.push(self.sequence()?);
        }
        Ok(branches)
    }

    fn sequence(&mut self) -> Result<Sequence, ()> {
        let mut items = Vec::new();
        loop {
            self.skip_insignificant()?;
            let Some(chr) = self.peek() else { break };
            if chr == '|' || chr == ')' {
                break;
            }
            if quantifier_start(chr) && self.quantifier_at() {
                return Err(());
            }
            let Some(item) = self.atom()? else {
                continue;
            };
            let min = self.quantifier()?;
            items.push((item, min));
        }
        Ok(items)
    }

    /// Skips extended-mode whitespace and comments, and `(?#…)` comments in
    /// either mode. A comment followed by a quantifier is not read.
    fn skip_insignificant(&mut self) -> Result<(), ()> {
        let mut commented = false;
        loop {
            let is_comment = self.source[self.pos..].starts_with(&['(', '?', '#'])
                || (self.extended && self.peek() == Some('#'));
            if is_comment {
                self.skip_comment()?;
                commented = true;
            } else if self.extended && self.peek().is_some_and(extended_space) {
                self.pos += 1;
            } else {
                break;
            }
        }
        if commented && self.quantifier_at() {
            return Err(());
        }
        Ok(())
    }

    fn skip_comment(&mut self) -> Result<(), ()> {
        if self.peek() == Some('#') {
            let newline = self.source[self.pos..]
                .iter()
                .position(|&c| c == '\n')
                .map(|offset| self.pos + offset);
            self.pos = match newline {
                Some(pos) => pos + 1,
                None => self.source.len(),
            };
            return Ok(());
        }
        let close = self.source[self.pos..]
            .iter()
            .position(|&c| c == ')')
            .map(|offset| self.pos + offset);
        let Some(close) = close else {
            return Err(());
        };
        if self.source[self.pos..close].contains(&'\\') {
            return Err(());
        }
        self.pos = close + 1;
        Ok(())
    }

    fn atom(&mut self) -> Result<Option<Atom>, ()> {
        let Some(chr) = self.peek() else {
            return Ok(Some(Atom::Char));
        };
        self.pos += 1;
        match chr {
            '(' => self.group(),
            '[' => {
                self.char_class()?;
                Ok(Some(Atom::Char))
            }
            '\\' => Ok(Some(self.escape()?)),
            '^' | '$' => Ok(Some(Atom::Zero)),
            _ => Ok(Some(Atom::Char)),
        }
    }

    fn quantifier(&mut self) -> Result<bool, ()> {
        if self.extended {
            self.skip_insignificant()?;
        }
        let min = match self.peek() {
            Some('?') | Some('*') => 0,
            Some('+') => 1,
            Some('{') => match interval_at(&self.source, self.pos) {
                Some((end, min)) => {
                    self.pos = end;
                    self.suffix_and_stack()?;
                    return Ok(min == 0);
                }
                None => return Ok(false),
            },
            _ => return Ok(false),
        };
        self.pos += 1;
        self.suffix_and_stack()?;
        Ok(min == 0)
    }

    fn suffix_and_stack(&mut self) -> Result<(), ()> {
        if matches!(self.peek(), Some('?' | '+')) {
            self.pos += 1;
        }
        self.skip_insignificant()
    }

    fn quantifier_at(&self) -> bool {
        let Some(chr) = self.peek() else {
            return false;
        };
        if !quantifier_start(chr) {
            return false;
        }
        chr != '{' || interval_at(&self.source, self.pos).is_some()
    }

    fn escape(&mut self) -> Result<Atom, ()> {
        let Some(chr) = self.peek() else {
            return Err(());
        };
        if chr == 'g' {
            return Err(());
        }
        self.pos += 1;
        self.backreference |= backreference_escape(chr);
        Ok(if zero_width_escape(chr) {
            Atom::Zero
        } else {
            Atom::Char
        })
    }

    fn char_class(&mut self) -> Result<(), ()> {
        if self.peek() == Some('^') {
            self.pos += 1;
        }
        if self.peek() == Some(']') {
            self.pos += 1;
        }
        loop {
            let Some(chr) = self.peek() else {
                return Err(());
            };
            self.pos += 1;
            match chr {
                ']' => return Ok(()),
                '\\' => self.pos += 1,
                '[' => {
                    let Some(end) = posix_bracket_end(&self.source, self.pos) else {
                        return Err(());
                    };
                    self.pos = end;
                }
                _ => {}
            }
        }
    }

    fn group(&mut self) -> Result<Option<Atom>, ()> {
        let Some((kind, name)) = self.group_kind()? else {
            return Ok(None);
        };
        let capturing = name.is_some()
            || (kind == GroupKind::Capture && !self.named);
        let record = Group {
            kind: if kind == GroupKind::Capture {
                GroupKind::Plain
            } else {
                kind
            },
            index: capturing.then(|| self.count() + 1),
            name,
            body: Vec::new(),
        };
        let slot = self.groups.len();
        self.groups.push(record);
        let body = self.alternation()?;
        if self.peek() != Some(')') {
            return Err(());
        }
        self.pos += 1;
        self.groups[slot].body = body;
        Ok(Some(Atom::Group(self.groups[slot].clone())))
    }

    fn group_kind(&mut self) -> Result<Option<(GroupKind, Option<String>)>, ()> {
        if self.peek() != Some('?') {
            return Ok(Some((GroupKind::Capture, None)));
        }
        if self.source[self.pos..].starts_with(&['?', '(']) {
            self.conditional_group()?;
            return Ok(Some((GroupKind::Conditional, None)));
        }
        if let Some((end, name)) = named_group_at(&self.source, self.pos) {
            self.pos = end;
            return Ok(Some((GroupKind::Capture, Some(name))));
        }
        const LOOKAROUND: &[(&str, GroupKind)] = &[
            ("?=", GroupKind::Look),
            ("?!", GroupKind::Never),
            ("?<=", GroupKind::Look),
            ("?<!", GroupKind::Never),
            ("?>", GroupKind::Plain),
            ("?~", GroupKind::Absence),
            ("?:", GroupKind::Plain),
        ];
        for (prefix, kind) in LOOKAROUND {
            let chars: Vec<char> = prefix.chars().collect();
            if self.source[self.pos..].starts_with(&chars) {
                self.pos += chars.len();
                return Ok(Some((*kind, None)));
            }
        }
        self.option_group()
    }

    fn conditional_group(&mut self) -> Result<(), ()> {
        self.pos += 2;
        let Some(close) = self.source[self.pos..]
            .iter()
            .position(|&c| c == ')')
            .map(|offset| self.pos + offset)
        else {
            return Err(());
        };
        let condition: Vec<char> = self.source[self.pos..close].to_vec();
        let valid = (!condition.is_empty() && condition.iter().all(|c| c.is_ascii_digit()))
            || (condition.len() > 2
                && condition.first() == Some(&'<')
                && condition.last() == Some(&'>')
                && !condition[1..condition.len() - 1].iter().any(|c| matches!(c, '<' | '>')))
            || (condition.len() > 2
                && condition.first() == Some(&'\'')
                && condition.last() == Some(&'\'')
                && !condition[1..condition.len() - 1].contains(&'\''));
        if !valid {
            return Err(());
        }
        self.pos = close + 1;
        Ok(())
    }

    fn option_group(&mut self) -> Result<Option<(GroupKind, Option<String>)>, ()> {
        let Some((end, options, terminator)) = option_group_at(&self.source, self.pos) else {
            return Err(());
        };
        if options.contains('x') || options.is_empty() {
            return Err(());
        }
        self.pos = end;
        if terminator == ':' {
            return Ok(Some((GroupKind::Plain, None)));
        }
        self.scoped_options = true;
        Ok(None)
    }
}

fn group_statuses(
    alternation: &Alternation,
    context: Context,
    statuses: &mut BTreeMap<GroupKey, Status>,
) {
    let many = alternation.len() > 1;
    for sequence in alternation {
        let branch = if many {
            branch_context(context, sequence)
        } else {
            context
        };
        for (atom, min_zero) in sequence {
            let Atom::Group(group) = atom else {
                continue;
            };
            let mut item = if *min_zero {
                quantified_context(branch, group)
            } else {
                branch
            };
            item = inner_context(item, group.kind);
            if let Some(index) = group.index {
                if item != Context::Unknown {
                    statuses.insert(GroupKey::Index(index), context_status(item));
                }
            }
            group_statuses(&group.body, item, statuses);
        }
    }
}

fn context_status(context: Context) -> Status {
    match context {
        Context::Required => Status::Required,
        Context::Optional => Status::Optional,
        Context::Never => Status::Never,
        Context::Unknown => unreachable!(),
    }
}

/// The context the branch `sequence` of an alternation gives its groups. A
/// `Never` context stays: a group inside a negative lookaround is never set,
/// whatever the alternation around it does.
fn branch_context(context: Context, sequence: &Sequence) -> Context {
    if matches!(context, Context::Unknown | Context::Never) {
        return context;
    }
    if nullable_sequence(sequence) && context == Context::Required {
        Context::Unknown
    } else {
        Context::Optional
    }
}

/// The context a group repeated zero or more times gets from its enclosing
/// `context`.
fn quantified_context(context: Context, group: &Group) -> Context {
    if context != Context::Required {
        return context;
    }
    if nullable_group(group) {
        Context::Unknown
    } else {
        Context::Optional
    }
}

/// The context the body of a group of `kind` gets: a negative lookaround
/// never sets its groups (#1476), an absence group is not modelled, and a
/// conditional group's branches may not run (#3742).
fn inner_context(context: Context, kind: GroupKind) -> Context {
    match kind {
        GroupKind::Never => Context::Never,
        GroupKind::Absence => Context::Unknown,
        GroupKind::Conditional => {
            if matches!(context, Context::Unknown | Context::Never) {
                context
            } else {
                Context::Optional
            }
        }
        _ => context,
    }
}

fn name_statuses(
    root: &Alternation,
    groups: &[Group],
    statuses: &mut BTreeMap<GroupKey, Status>,
) {
    let mut by_name: BTreeMap<String, Vec<&Group>> = BTreeMap::new();
    for group in groups {
        if let Some(name) = &group.name {
            by_name.entry(name.clone()).or_default().push(group);
        }
    }
    let required = required_names(root);
    for (name, named) in by_name {
        let status = if required.contains(&name) {
            Some(Status::Required)
        } else {
            occurrence_status(&named, statuses)
        };
        if let Some(status) = status {
            statuses.insert(GroupKey::Name(name), status);
        }
    }
}

/// Issue #4055 — the status of a name no match guarantees: `Never` when every
/// occurrence sits inside a negative lookahead (#1476), `Optional` when every
/// occurrence either never sets or may go unset, and unknown when some
/// occurrence is unmodelled. A single occurrence reads its own status.
fn occurrence_status(named: &[&Group], statuses: &BTreeMap<GroupKey, Status>) -> Option<Status> {
    let kinds: Vec<Option<Status>> = named
        .iter()
        .map(|group| {
            group
                .index
                .and_then(|index| statuses.get(&GroupKey::Index(index)).copied())
        })
        .collect();
    if kinds.iter().all(|kind| *kind == Some(Status::Never)) {
        return Some(Status::Never);
    }
    if kinds
        .iter()
        .all(|kind| matches!(kind, Some(Status::Never | Status::Optional)))
    {
        return Some(Status::Optional);
    }
    None
}

/// The names some group of which every match of `alternation` sets.
fn required_names(alternation: &Alternation) -> BTreeSet<String> {
    let branch_sets: Vec<BTreeSet<String>> = alternation
        .iter()
        .map(|sequence| {
            let mut names = BTreeSet::new();
            for (atom, min_zero) in sequence {
                let Atom::Group(group) = atom else {
                    continue;
                };
                if *min_zero || !matches!(group.kind, GroupKind::Plain | GroupKind::Look) {
                    continue;
                }
                if let Some(name) = &group.name {
                    names.insert(name.clone());
                }
                names.extend(required_names(&group.body));
            }
            names
        })
        .collect();
    let mut iter = branch_sets.into_iter();
    let Some(first) = iter.next() else {
        return BTreeSet::new();
    };
    iter.fold(first, |acc, next| acc.intersection(&next).cloned().collect())
}

fn nullable_alternation(alternation: &Alternation) -> bool {
    alternation.iter().any(nullable_sequence)
}

fn nullable_sequence(sequence: &Sequence) -> bool {
    sequence.iter().all(|(atom, min_zero)| {
        *min_zero
            || matches!(atom, Atom::Zero)
            || matches!(atom, Atom::Group(group) if nullable_group(group))
    })
}

fn nullable_group(group: &Group) -> bool {
    group.kind != GroupKind::Plain || nullable_alternation(&group.body)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(analysis: &Analysis, key: GroupKey) -> Option<Status> {
        analysis.statuses.get(&key).copied()
    }

    #[test]
    fn required_optional_and_never_statuses_match_the_reference() {
        let a = analyze(r"(a)(b)?", false).unwrap();
        assert_eq!(a.count, Some(2));
        assert_eq!(status(&a, GroupKey::Index(1)), Some(Status::Required));
        assert_eq!(status(&a, GroupKey::Index(2)), Some(Status::Optional));

        let a = analyze(r"(?!(a))(b)", false).unwrap();
        assert_eq!(status(&a, GroupKey::Index(1)), Some(Status::Never));
        assert_eq!(status(&a, GroupKey::Index(2)), Some(Status::Required));
        assert_eq!(never_indices(Some(&a)), [1].into_iter().collect());

        let a = analyze(r"(a){2}b", false).unwrap();
        assert_eq!(a.count, Some(1));
        assert_eq!(status(&a, GroupKey::Index(1)), Some(Status::Required));

        let a = analyze(r"(?<a>x)?(?<b>y)", false).unwrap();
        assert_eq!(status(&a, GroupKey::Name("a".into())), Some(Status::Optional));
        assert_eq!(status(&a, GroupKey::Name("b".into())), Some(Status::Required));
    }

    #[test]
    fn unreadable_and_backreference_shapes_match_the_reference() {
        assert!(analyze(r"(a){2}?b", false).is_none());
        assert!(analyze(r"(a){2}?b", true).is_none());
        assert!(analyze(r"(a){2}b", true).is_some());
        assert!(analyze(r"[[b](]", false).is_none());
        assert!(analyze(r"(?#\\)a", false).is_none());
        assert!(analyze(r"(?x)a", false).is_none());
        assert!(analyze(r"(?-x:a)", false).is_none());
        assert!(analyze(r"\g<1>", false).is_none());
        assert!(analyze(r"(a", false).is_none());
        assert!(analyze(r"*a", false).is_none());
        assert!(analyze(r"(a)b\1", false).unwrap().statuses.len() == 1);
        assert!(backreference(r"(a)b\1", false));
        assert!(!backreference(r"(a)b", false));
        let extended = analyze("( a ) # comment", true).unwrap();
        assert_eq!(extended.count, Some(1));
    }
}
