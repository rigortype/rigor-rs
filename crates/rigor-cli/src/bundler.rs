//! Target-project Bundler awareness: the `Gemfile.lock` reader, the bundle
//! `sig/` walk, and the `Gemfile.lock`-gated bundled RBS overlays.
//!
//! Ports three reference modules step by step (issue #171):
//!
//! - `Environment::LockfileResolver` — the locked gem set, read the way
//!   Bundler's `LockfileParser` reads it: `GEM`, `GIT` and `PATH` stanzas,
//!   every platform variant, and the empty set wherever Bundler raises.
//! - `Environment::BundleSigDiscovery` — the bundle root (`bundler.bundle_path:`,
//!   else the project's `.bundle/config` `BUNDLE_PATH`, `vendor/bundle/`, then
//!   the user-global `$HOME/.bundle/config` `BUNDLE_PATH`) and its
//!   `ruby/*/gems/*/sig` + `ruby/*/bundler/gems/*/sig` directories, filtered
//!   by the lockfile.
//! - ADR-72's overlay selection (`Environment.gem_overlay_paths`): a locked
//!   gem whose RBS coverage is `:missing` gets its bundled overlay.
//!
//! Wherever the port cannot tell what the reference reads (a lockfile shape
//! whose Bundler behaviour is host-dependent or unmodelled, a non-String
//! `bundler:` value, a `.bundle/config` the port cannot decode), the reader
//! answers [`Lock::Unmodelled`] / `None` and the callers keep the pre-#171
//! behaviour: the `GEM`-section overlay gate and no bundle walk.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::config::{BundlerConfig, BundlerValue};

/// A locked `Gemfile.lock` gem name → the bundled overlay plugin id it maps to
/// (reference `GEM_OVERLAY_PLUGIN_IDS`). Only gems whose overlay rigor-rs
/// actually bundles are listed.
const GEM_OVERLAY_PLUGIN_IDS: &[(&str, &str)] = &[("activesupport", "activesupport-core-ext")];

/// Reference `BundleSigDiscovery::SKIPPED_GEMS_BY_DEFAULT`: gems rigor already
/// covers (`DEFAULT_LIBRARIES` + `data/vendored_gem_sigs/`), skipped by the
/// walk when no lockfile filters it. A pin surface — the
/// `skipped_gems_match_the_pin` test diffs it against the submodule.
pub const SKIPPED_GEMS_BY_DEFAULT: &[&str] = &[
    "pathname", "optparse", "json", "yaml", "fileutils",
    "tempfile", "tmpdir", "stringio", "forwardable",
    "digest", "securerandom", "uri", "logger", "date",
    "pp", "delegate", "singleton", "observable", "abbrev",
    "find", "tsort", "shellwords", "benchmark", "base64",
    "did_you_mean", "monitor", "mutex_m", "timeout",
    "open3", "erb", "etc", "ipaddr", "bigdecimal",
    "bigdecimal-math", "prettyprint",
    "random-formatter", "time", "open-uri", "resolv",
    "csv", "pstore", "objspace", "io-console", "cgi", "cgi-escape",
    "strscan",
    "prism", "rbs",
    "pg", "mysql2", "nokogiri", "bcrypt", "redis", "idn-ruby", "racc",
    "bundler", "rubygems",
];

// ===========================================================================
// The locked gem set (`LockfileResolver`)
// ===========================================================================

/// One locked gem (reference `LockfileResolver::LockedGem`), reduced to what
/// the port reads: the bundle directory name of every locked variant
/// (`locked_dir_names`), whether a `GIT` stanza locked it, and a `PATH`
/// stanza's directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockedGem {
    pub name: String,
    /// `<name>-<version>` for a `ruby` variant, `<name>-<version>-<platform>`
    /// otherwise — one per locked variant (#1844).
    pub dir_names: BTreeSet<String>,
    pub git_source: bool,
    /// The `PATH` stanza's `remote:` expanded against the lockfile's
    /// directory; `None` for every other source.
    pub path_source: Option<PathBuf>,
}

/// What the reference's `LockfileResolver.locked_gems` returns, or that the
/// port cannot tell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lock {
    /// The locked gems by name. Empty when there is no lockfile or Bundler
    /// refuses it (the reference's `EMPTY`).
    Parsed(BTreeMap<String, LockedGem>),
    /// A lockfile whose Bundler reading the port does not model.
    Unmodelled,
}

/// The reference's resolved lockfile for `bundler.lockfile:` /
/// `bundler.auto_detect` (`LockfileResolver.resolve_lockfile_path`): the
/// configured file when it exists, else `<root>/Gemfile.lock` under
/// auto-detection. `Err` for a configured value the port does not model.
fn resolve_lockfile_path(cfg: &BundlerConfig, root: &Path) -> Result<Option<PathBuf>, ()> {
    match &cfg.lockfile {
        BundlerValue::Unmodelled => Err(()),
        BundlerValue::Set(text) => {
            let path = crate::config::expand_config_entry(text, root);
            Ok(path.is_file().then_some(path))
        }
        BundlerValue::Unset => {
            if !cfg.auto_detect {
                return Ok(None);
            }
            let path = root.join("Gemfile.lock");
            Ok(path.is_file().then_some(path))
        }
    }
}

/// The locked gem set for a project rooted at `root` (the process cwd).
#[must_use]
pub fn locked_gems(cfg: &BundlerConfig, root: &Path) -> Lock {
    locked_gems_inner(cfg, root, true)
}

/// The same read with no stderr warning, for port-internal probes that do not
/// correspond to a reference `LockfileResolver` call (the conformance gate's
/// collection check), so they do not duplicate the reference's warning count.
pub fn locked_gems_quiet(cfg: &BundlerConfig, root: &Path) -> Lock {
    locked_gems_inner(cfg, root, false)
}

fn locked_gems_inner(cfg: &BundlerConfig, root: &Path, warn: bool) -> Lock {
    let root = absolute_root(root);
    let env = BundlerEnv::from_process(&root);
    let path = match resolve_lockfile_path(cfg, &root) {
        Err(()) => return Lock::Unmodelled,
        Ok(None) => return Lock::Parsed(BTreeMap::new()),
        Ok(Some(path)) => path,
    };
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(err) => {
            // An unreadable file: the reference rescues the read error too,
            // but warns on stderr before returning the empty set.
            if warn {
                if let Some(error) = read_error(&path, &err) {
                    warn_malformed(&path, &error);
                }
            }
            return Lock::Parsed(BTreeMap::new());
        }
    };
    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(_) => {
            // `relative_lockfile_path` runs before the body is examined, so a
            // `~user` expansion failure wins over the invalid-byte wrap.
            if let Some(error) = unexpanded_label_error(&env) {
                if warn {
                    warn_malformed(&path, &error);
                }
                return Lock::Parsed(BTreeMap::new());
            }
            // Bundler's parser raises `ArgumentError` (invalid byte sequence)
            // on the first regex match, which its constructor wraps as an
            // unreadable lockfile at 1:1.
            if warn {
                let label = lockfile_label(&env).unwrap_or_default();
                warn_malformed(&path, &LockError::lockfile_unreadable(&label, 1));
            }
            return Lock::Parsed(BTreeMap::new());
        }
    };
    parse_lockfile_with(&text, &path, &env, warn)
}

fn absolute_root(root: &Path) -> PathBuf {
    std::path::absolute(root).unwrap_or_else(|_| root.to_path_buf())
}

/// The process inputs Bundler's `PATH` source and lockfile-error messages
/// read (`Bundler.root`, `Bundler.default_lockfile`).
pub(crate) struct BundlerEnv {
    pub cwd: PathBuf,
    pub bundle_gemfile: Option<std::ffi::OsString>,
    pub bundle_lockfile: Option<std::ffi::OsString>,
    pub spec_run: bool,
    pub home: Option<String>,
}

impl BundlerEnv {
    fn from_process(cwd: &Path) -> Self {
        BundlerEnv {
            cwd: cwd.to_path_buf(),
            bundle_gemfile: std::env::var_os("BUNDLE_GEMFILE"),
            bundle_lockfile: std::env::var_os("BUNDLE_LOCKFILE"),
            spec_run: std::env::var_os("BUNDLER_SPEC_RUN").is_some(),
            home: crate::config::dir_home(),
        }
    }

    /// Whether `Bundler.root` resolves (else `GemfileNotFound`, and the
    /// whole lockfile reads as empty): `BUNDLE_GEMFILE`, else a `gems.rb` /
    /// `Gemfile` file walking up from the cwd, else the first `.bundle/`
    /// directory walking up, unless that is the user-global one.
    fn root_found(&self) -> Result<bool, ()> {
        if self.bundle_gemfile.as_ref().is_some_and(|g| !g.is_empty()) {
            return Ok(true);
        }
        if self.spec_run {
            return Err(());
        }
        if search_up(&self.cwd, &["gems.rb", "Gemfile"], Path::is_file).is_some() {
            return Ok(true);
        }
        let Some(bundle_dir) = search_up(&self.cwd, &[".bundle"], Path::is_dir) else {
            return Ok(false);
        };
        let Some(home) = &self.home else {
            return Err(());
        };
        Ok(bundle_dir != Path::new(home).join(".bundle"))
    }
}

/// `SharedHelpers#search_up`: each of `names` in the cwd, then in each parent
/// up to the filesystem root; the first that satisfies `accept`.
fn search_up(cwd: &Path, names: &[&str], accept: fn(&Path) -> bool) -> Option<PathBuf> {
    let mut current = crate::conformance_gate::expand_path(cwd);
    loop {
        if !current.is_dir() {
            return None;
        }
        for name in names {
            let candidate = current.join(name);
            if accept(&candidate) {
                return Some(candidate);
            }
        }
        current = current.parent()?.to_path_buf();
    }
}

/// One `GEM` / `GIT` / `PATH` source, as created at its `  specs:` line.
#[derive(Debug, Clone)]
enum Source {
    Gem,
    Git,
    Path(PathBuf),
}

/// One `Bundler::LazySpecification`: name, version, platform, source.
struct Spec {
    name: String,
    dir_name: String,
    source: Source,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Method {
    Source,
    Dependency,
    Checksum,
    Other,
}

/// One exception Bundler raises while reading a lockfile, reduced to what the
/// reference's warning prints: the exception class and its message.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LockError {
    class: &'static str,
    message: String,
}

impl LockError {
    fn new(class: &'static str, message: impl Into<String>) -> Self {
        LockError { class, message: message.into() }
    }

    /// `Bundler::LockfileParser`'s `rescue ArgumentError` wrapper.
    fn lockfile_unreadable(label: &str, line: usize) -> Self {
        LockError::new(
            "Bundler::LockfileError",
            format!(
                "Your lockfile is unreadable. Run `rm {label}` and then `bundle install` to \
                 generate a new lockfile. The error occurred while evaluating {label}:{line}:1"
            ),
        )
    }

    /// `LockfileParser#initialize`'s `rescue ArgumentError` when
    /// `relative_lockfile_path` raises before `@lockfile_path` and `@pos`
    /// are assigned. Both interpolations are nil, so the label and the
    /// position are empty (`while evaluating :`).
    fn unreadable_unexpanded() -> Self {
        LockError::new(
            "Bundler::LockfileError",
            "Your lockfile is unreadable. Run `rm ` and then `bundle install` to \
             generate a new lockfile. The error occurred while evaluating :",
        )
    }

    fn merge_conflicts(label: &str) -> Self {
        LockError::new(
            "Bundler::LockfileError",
            format!(
                "Your {label} contains merge conflicts.\nRun `git checkout HEAD -- {label}` first \
                 to get a clean lock."
            ),
        )
    }

    fn no_method(method: &str, receiver: &str) -> Self {
        LockError::new("NoMethodError", format!("undefined method '{method}' for {receiver}"))
    }
}

/// Why a parse stopped: Bundler raises (the reference reads the empty set and
/// warns on stderr), or the port cannot tell.
#[derive(Debug, PartialEq, Eq)]
enum Stop {
    Raise(LockError),
    Unmodelled,
}

/// The reference's warning line for a malformed lockfile.
fn malformed_warning(path: &Path, error: &LockError) -> String {
    format!(
        "rigor: ignoring malformed {} ({}: {})",
        path.display(),
        error.class,
        error.message
    )
}

fn warn_malformed(path: &Path, error: &LockError) {
    eprintln!("{}", malformed_warning(path, error));
}

/// A `File.read` failure as the Ruby exception class and message the
/// reference warns with. Unknown kinds stay quiet rather than guess.
fn read_error(path: &Path, err: &std::io::Error) -> Option<LockError> {
    let (class, text) = match err.kind() {
        std::io::ErrorKind::PermissionDenied => ("Errno::EACCES", "Permission denied"),
        std::io::ErrorKind::NotFound => ("Errno::ENOENT", "No such file or directory"),
        _ => return None,
    };
    Some(LockError::new(class, format!("{text} @ rb_sysopen - {}", path.display())))
}

/// `SharedHelpers.relative_lockfile_path`: `Bundler.default_lockfile` relative
/// to the cwd, or `"Gemfile.lock"` when no gemfile is found.
///
/// `Err` when `Pathname#expand_path` on `BUNDLE_GEMFILE` raises (`~user`
/// whose passwd entry is missing). `BUNDLE_LOCKFILE`, when set, is returned
/// before that expansion, as `default_lockfile` does.
fn lockfile_label(env: &BundlerEnv) -> Result<String, ()> {
    if let Some(given) = env.bundle_lockfile.as_ref().filter(|v| !v.is_empty()) {
        return Ok(crate::relative_path(&given.to_string_lossy(), Some(&env.cwd)));
    }
    let gemfile = if let Some(given) = env.bundle_gemfile.as_ref().filter(|v| !v.is_empty()) {
        expand_bundle_gemfile(&given.to_string_lossy(), &env.cwd, env.home.as_deref())?
    } else {
        match search_up(&env.cwd, &["gems.rb", "Gemfile"], Path::is_file) {
            Some(path) => path,
            None => return Ok("Gemfile.lock".to_string()),
        }
    };
    let is_gems_rb = gemfile.file_name().is_some_and(|name| name == "gems.rb");
    let lockfile = if is_gems_rb {
        gemfile.with_extension("locked")
    } else {
        PathBuf::from(format!("{}.lock", gemfile.to_string_lossy()))
    };
    Ok(crate::relative_path(&lockfile.to_string_lossy(), Some(&env.cwd)))
}

/// The `LockfileError` an unexpanded `~user` label becomes, or `None` when
/// the label resolves.
fn unexpanded_label_error(env: &BundlerEnv) -> Option<LockError> {
    lockfile_label(env).err().map(|()| LockError::unreadable_unexpanded())
}

/// `Bundler.default_gemfile`: `Pathname.new(ENV["BUNDLE_GEMFILE"]).expand_path`.
/// A leading `~`/`~/` substitutes `Dir.home` (a missing home stays literal —
/// the rescued `ConfigPath` spelling, which already matches). A leading
/// `~user` substitutes that user's passwd home, the way `File.expand_path`
/// does, and raises when the user does not exist. This is only the lockfile
/// label: `ConfigPath` still leaves `~name` literal (#631).
fn expand_bundle_gemfile(given: &str, cwd: &Path, home: Option<&str>) -> Result<PathBuf, ()> {
    let text = if given == "~" || given.starts_with("~/") {
        match home {
            Some(home) => format!("{home}{}", &given[1..]),
            None => given.to_string(),
        }
    } else if let Some((user, tail)) = tilde_user(given) {
        let user_home = crate::config::passwd_home_named(user).ok_or(())?;
        format!("{user_home}{tail}")
    } else {
        given.to_string()
    };
    let path = Path::new(&text);
    let joined = if path.is_absolute() { path.to_path_buf() } else { cwd.join(path) };
    Ok(crate::conformance_gate::expand_path(&joined))
}

/// `~user` / `~user/…` as `File.expand_path` reads it. The name runs from
/// after `~` to the first `/`; the tail keeps that slash so `home + tail`
/// is the join. Bare `~` and `~/` are `Dir.home`, not a user lookup.
fn tilde_user(given: &str) -> Option<(&str, &str)> {
    let rest = given.strip_prefix('~')?;
    if rest.is_empty() || rest.starts_with('/') {
        return None;
    }
    let user_len = rest.find('/').unwrap_or(rest.len());
    let user = &rest[..user_len];
    if user.is_empty() {
        return None;
    }
    Some((user, &rest[user_len..]))
}

/// `Bundler::LockfileParser.new(text)` followed by the reference's
/// `do_parse` fold, for the lockfile at `lockfile_path`.
#[cfg(test)]
pub(crate) fn parse_lockfile(text: &str, lockfile_path: &Path, env: &BundlerEnv) -> Lock {
    parse_lockfile_with(text, lockfile_path, env, true)
}

fn parse_lockfile_with(text: &str, lockfile_path: &Path, env: &BundlerEnv, warn: bool) -> Lock {
    // `LockfileParser#initialize` resolves the label before it reads the
    // body. A raising `~user` expansion is an unreadable lockfile with an
    // empty label, whatever the bytes say — including a lockfile Bundler
    // would otherwise accept.
    if let Some(error) = unexpanded_label_error(env) {
        if warn {
            warn_malformed(lockfile_path, &error);
        }
        return Lock::Parsed(BTreeMap::new());
    }
    match parse_specs(text, lockfile_path, env) {
        Err(Stop::Raise(error)) => {
            if warn {
                warn_malformed(lockfile_path, &error);
            }
            Lock::Parsed(BTreeMap::new())
        }
        Err(Stop::Unmodelled) => Lock::Unmodelled,
        Ok(specs) => {
            let mut out: BTreeMap<String, LockedGem> = BTreeMap::new();
            // `@specs.values.sort_by!(&:full_name)`: the map is keyed by it.
            for spec in specs.into_values() {
                let git = matches!(spec.source, Source::Git);
                let path = match spec.source {
                    Source::Path(p) => Some(p),
                    _ => None,
                };
                match out.get_mut(&spec.name) {
                    // `merge_variant`: the prior entry keeps its `path_source`.
                    Some(prior) => {
                        prior.dir_names.insert(spec.dir_name);
                        prior.git_source |= git;
                    }
                    None => {
                        out.insert(
                            spec.name.clone(),
                            LockedGem {
                                name: spec.name,
                                dir_names: BTreeSet::from([spec.dir_name]),
                                git_source: git,
                                path_source: path,
                            },
                        );
                    }
                }
            }
            Lock::Parsed(out)
        }
    }
}

fn parse_specs(text: &str, lockfile_path: &Path, env: &BundlerEnv) -> Result<BTreeMap<String, Spec>, Stop> {
    let label = lockfile_label(env).unwrap_or_default();
    if ["<<<<<<<", "=======", ">>>>>>>", "|||||||"].iter().any(|m| text.contains(m)) {
        return Err(Stop::Raise(LockError::merge_conflicts(&label)));
    }
    let lockfile_dir = crate::conformance_gate::expand_path(lockfile_path)
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let mut specs: BTreeMap<String, Spec> = BTreeMap::new();
    let mut method: Option<Method> = None;
    let mut source_type = "";
    let mut opts: Vec<(String, String)> = Vec::new();
    let mut current_source: Option<Source> = None;
    let mut current_spec = false;
    let mut checksummed: BTreeSet<String> = BTreeSet::new();
    for (line_no, line) in split_lines(text) {
        if line.chars().all(is_ruby_space) {
            continue;
        }
        match line {
            "GIT" | "GEM" | "PATH" | "PLUGIN SOURCE" => {
                method = Some(Method::Source);
                source_type = match line {
                    "GIT" => "GIT",
                    "GEM" => "GEM",
                    "PATH" => "PATH",
                    _ => "PLUGIN SOURCE",
                };
                current_source = None;
                opts.clear();
                continue;
            }
            "DEPENDENCIES" => {
                method = Some(Method::Dependency);
                continue;
            }
            "CHECKSUMS" => {
                method = Some(Method::Checksum);
                continue;
            }
            "PLATFORMS" | "RUBY VERSION" | "BUNDLED WITH" => {
                method = Some(Method::Other);
                continue;
            }
            _ => {}
        }
        if !line.starts_with(is_ruby_space) {
            method = None;
            continue;
        }
        match method {
            None | Some(Method::Other) => {}
            Some(Method::Source) => {
                if line == "  specs:" {
                    current_source = Some(source_from_lock(
                        source_type,
                        &opts,
                        &lockfile_dir,
                        env,
                        &label,
                        line_no,
                    )?);
                } else if let Some((key, value)) = option_line(line) {
                    opts.push((key, value));
                } else if let Some(nv) = name_version(line) {
                    if nv.spaces == 4 {
                        let version = gem_version(nv.version)
                            .ok_or_else(|| Stop::Raise(LockError::lockfile_unreadable(&label, line_no)))?;
                        let platform = lock_platform(nv.platform)?;
                        let Some(source) = &current_source else {
                            // `nil.add_dependency_names` — NoMethodError.
                            return Err(Stop::Raise(LockError::no_method("add_dependency_names", "nil")));
                        };
                        let full = full_name(nv.name, &version, platform.as_deref());
                        specs.insert(
                            full.clone(),
                            Spec { name: nv.name.to_string(), dir_name: full, source: source.clone() },
                        );
                        current_spec = true;
                    } else if nv.spaces == 6 {
                        if !current_spec {
                            return Err(Stop::Raise(LockError::no_method("dependencies", "nil")));
                        }
                        if !requirements_valid(nv.version) {
                            return Err(Stop::Raise(LockError::lockfile_unreadable(&label, line_no)));
                        }
                    }
                }
            }
            Some(Method::Dependency) => {
                if let Some(nv) = name_version(line) {
                    if nv.spaces == 2 && !requirements_valid(nv.version) {
                        return Err(Stop::Raise(LockError::lockfile_unreadable(&label, line_no)));
                    }
                }
            }
            Some(Method::Checksum) => {
                let Some(nv) = name_version(line) else { continue };
                if nv.spaces != 2 {
                    continue;
                }
                let version = gem_version(nv.version)
                    .ok_or_else(|| Stop::Raise(LockError::lockfile_unreadable(&label, line_no)))?;
                let platform = lock_platform(nv.platform)?;
                let full = full_name(nv.name, &version, platform.as_deref());
                if !specs.contains_key(&full) {
                    continue;
                }
                if let Some(sums) = nv.checksum {
                    if !checksummed.insert(full) {
                        return Err(Stop::Unmodelled);
                    }
                    for sum in ruby_split(sums, ',') {
                        let sum = sum.trim_matches(is_ruby_space);
                        let ok = sum.strip_prefix("sha256=").is_some_and(|d| {
                            d.len() == 64 && d.bytes().all(|b| b.is_ascii_hexdigit())
                        });
                        if !ok {
                            return Err(Stop::Unmodelled);
                        }
                    }
                }
            }
        }
    }
    Ok(specs)
}

/// `TYPES[@type].from_lock(@opts)` at a `  specs:` line.
fn source_from_lock(
    source_type: &str,
    opts: &[(String, String)],
    lockfile_dir: &Path,
    env: &BundlerEnv,
    label: &str,
    line_no: usize,
) -> Result<Source, Stop> {
    let remote = opts.iter().find(|(k, _)| k == "remote").map(|(_, v)| v.as_str());
    // A repeated key becomes an Array upstream. `GEM` reads its remotes as
    // one; the other sources do not model it.
    let repeated = opts.iter().enumerate().any(|(i, (k, _))| opts[..i].iter().any(|(j, _)| j == k));
    match source_type {
        "GIT" if repeated => Err(Stop::Unmodelled),
        "GIT" => Ok(Source::Git),
        "GEM" => {
            // `Rubygems#add_remote` walks the remotes in FILE order (the
            // parser's reverse and `from_lock`'s reverse cancel out):
            // `normalize_uri` raises `Gem::URI::InvalidURIError` on a URI
            // `Gem::URI` rejects, and `ArgumentError` (wrapped by the parser
            // as an unreadable lockfile at this `specs:` line) on a relative
            // one or an HTTP(S) URI with no host. The first raise wins, so
            // the walk ends at a remote that might raise unmodelled.
            let mut unmodelled = false;
            for (_, remote) in opts.iter().filter(|(k, _)| k == "remote") {
                match gem_uri_check(remote) {
                    UriCheck::Invalid => return Err(Stop::Raise(gem_uri_error(remote))),
                    UriCheck::NotAbsolute => {
                        return Err(Stop::Raise(LockError::lockfile_unreadable(label, line_no)))
                    }
                    UriCheck::Valid => {}
                    UriCheck::Accepted => unmodelled = true,
                    UriCheck::Unmodelled => return Err(Stop::Unmodelled),
                }
            }
            if unmodelled {
                Err(Stop::Unmodelled)
            } else {
                Ok(Source::Gem)
            }
        }
        "PATH" if repeated => Err(Stop::Unmodelled),
        "PATH" => {
            let Some(remote) = remote else {
                return Err(Stop::Unmodelled);
            };
            if remote.starts_with('~') {
                return Err(Stop::Unmodelled);
            }
            if !env.root_found().map_err(|()| Stop::Unmodelled)? {
                // `Bundler.root` — `GemfileNotFound`.
                return Err(Stop::Raise(LockError::new(
                    "Bundler::GemfileNotFound",
                    "Could not locate Gemfile or .bundle/ directory",
                )));
            }
            let path = if remote.starts_with('/') {
                PathBuf::from(remote)
            } else {
                lockfile_dir.join(remote)
            };
            Ok(Source::Path(crate::conformance_gate::expand_path(&path)))
        }
        // `PLUGIN SOURCE` loads a Bundler plugin from the host.
        _ => Err(Stop::Unmodelled),
    }
}

/// How `Bundler::Source::Rubygems#normalize_uri` treats a `GEM` remote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UriCheck {
    Valid,
    /// `Gem::URI::InvalidURIError`.
    Invalid,
    /// `normalize_uri`'s `ArgumentError` (`!uri.absolute?` or an HTTP(S) URI
    /// with no host), which `LockfileParser` wraps as an unreadable lockfile.
    NotAbsolute,
    /// Upstream accepts it, but the port does not model the source.
    Accepted,
    /// May raise something the port does not model.
    Unmodelled,
}

/// `Gem::URI(URINormalizer.normalize_suffix(remote))` for a `GEM` remote:
/// `RFC3986_Parser#split` raises on a non-ASCII string or one matching
/// neither `RFC3986_URI` nor `RFC3986_relative_ref`; a parsed relative URI
/// (or an HTTP(S) one without a host) raises `normalize_uri`'s
/// `ArgumentError`.
fn gem_uri_check(remote: &str) -> UriCheck {
    if !remote.is_ascii() {
        return UriCheck::Invalid;
    }
    let uri = if remote.ends_with('/') { remote.to_string() } else { format!("{remote}/") };
    let Some((scheme, rest)) = uri.split_once(':').filter(|(s, _)| is_uri_scheme(s)) else {
        return relative_ref_check(&uri);
    };
    let scheme = scheme.to_ascii_lowercase();
    let http = matches!(scheme.as_str(), "http" | "https");
    if let Some(authority) = rest.strip_prefix("//") {
        if !rfc3986_hier_authority(authority.as_bytes()) {
            return UriCheck::Invalid;
        }
        return match scheme.as_str() {
            // Their `initialize` raises on some well-formed URIs.
            "mailto" | "ldap" | "ldaps" => UriCheck::Unmodelled,
            "http" | "https" | "file" if uri.starts_with(&scheme) => UriCheck::Valid,
            _ => UriCheck::Accepted,
        };
    }
    let Some((path, query)) = split_path_query(rest) else {
        return UriCheck::Invalid;
    };
    if !is_path_chars(path) {
        return UriCheck::Invalid;
    }
    // `Generic#query=` runs unless the query is folded into an opaque part.
    let opaque = !path.is_empty() && !path.starts_with('/');
    if !http || (!opaque && query.is_some_and(bad_query_escape)) {
        return UriCheck::Unmodelled;
    }
    UriCheck::NotAbsolute
}

/// `RFC3986_relative_ref` for a string with no scheme.
fn relative_ref_check(uri: &str) -> UriCheck {
    let Some((path, query)) = split_path_query(uri) else {
        return UriCheck::Invalid;
    };
    if !is_path_chars(path) {
        // `//authority` also admits an IP literal's brackets.
        return if path.starts_with("//") { UriCheck::Unmodelled } else { UriCheck::Invalid };
    }
    // `path-noscheme`: no `:` in the first segment.
    if !path.starts_with('/') && path.split('/').next().is_some_and(|s| s.contains(':')) {
        return UriCheck::Invalid;
    }
    if query.is_some_and(bad_query_escape) {
        return UriCheck::Unmodelled;
    }
    UriCheck::NotAbsolute
}

/// `path [ "?" query ] [ "#" fragment ]`; `None` on a bad fragment (which
/// excludes a second `#`). The query is `[^#]*`.
fn split_path_query(text: &str) -> Option<(&str, Option<&str>)> {
    let (head, fragment) = match text.split_once('#') {
        Some((head, fragment)) => (head, Some(fragment)),
        None => (text, None),
    };
    let fragment_ok = fragment.is_none_or(|f| {
        pct_run(f.as_bytes(), 0, |c| seg_char(c) || c == b'?') == f.len()
    });
    fragment_ok.then(|| match head.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (head, None),
    })
}

fn is_path_chars(path: &str) -> bool {
    pct_run(path.as_bytes(), 0, seg_char) == path.len()
}

/// `Generic#query=`: `%\H\H` after dropping `\t\r\n`.
fn bad_query_escape(query: &str) -> bool {
    let bytes: Vec<u8> = query.bytes().filter(|c| !b"\t\r\n".contains(c)).collect();
    bytes
        .windows(3)
        .any(|w| w[0] == b'%' && !w[1].is_ascii_hexdigit() && !w[2].is_ascii_hexdigit())
}

/// `scheme = ALPHA *( ALPHA / DIGIT / "+" / "-" / "." )` before `:`.
fn is_uri_scheme(scheme: &str) -> bool {
    let mut chars = scheme.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

/// The `Gem::URI::InvalidURIError` message `Gem::URI(uri)` raises for a
/// remote `gem_uri_check` called invalid. `uri` is already suffix-normalised.
fn gem_uri_error(remote: &str) -> LockError {
    let normalized = if remote.ends_with('/') { remote.to_string() } else { format!("{remote}/") };
    let message = if normalized.is_ascii() {
        format!("bad Gem::URI (is not Gem::URI?): {}", ruby_inspect_ascii(&normalized))
    } else {
        format!("Gem::URI must be ascii only {}", ruby_dump(&normalized))
    };
    LockError::new("Gem::URI::InvalidURIError", message)
}

/// Ruby's `String#inspect` for an ASCII-only string (the form `Gem::URI`
/// reports for a syntactically invalid URI).
fn ruby_inspect_ascii(text: &str) -> String {
    let mut out = String::from("\"");
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '#' if matches!(chars.peek(), Some('{' | '$' | '@')) => out.push_str("\\#"),
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x0c' => out.push_str("\\f"),
            '\x0b' => out.push_str("\\v"),
            '\x07' => out.push_str("\\a"),
            '\x08' => out.push_str("\\b"),
            '\x1b' => out.push_str("\\e"),
            c if c.is_ascii_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Ruby's `String#dump` for a valid UTF-8 string (the form `Gem::URI`
/// reports for a non-ASCII URI).
fn ruby_dump(text: &str) -> String {
    let mut out = String::from("\"");
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '#' if matches!(chars.peek(), Some('{' | '$' | '@')) => out.push_str("\\#"),
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x0c' => out.push_str("\\f"),
            '\x0b' => out.push_str("\\v"),
            '\x07' => out.push_str("\\a"),
            '\x08' => out.push_str("\\b"),
            '\x1b' => out.push_str("\\e"),
            c if c.is_ascii_control() => out.push_str(&format!("\\x{:02X}", c as u32)),
            c if !c.is_ascii() => {
                let cp = c as u32;
                if cp <= 0xFFFF {
                    out.push_str(&format!("\\u{cp:04X}"));
                } else {
                    out.push_str(&format!("\\u{{{cp:X}}}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// `RFC3986_URI` after `<scheme>://` (`[userinfo@]host[:port]`, then
/// path-abempty, `?query`, `#fragment`), plus `Generic#query=`'s escape
/// check. Every run in the regex is possessive
/// and a failed alternative cannot succeed on another branch, so one
/// left-to-right scan decides it.
fn rfc3986_hier_authority(b: &[u8]) -> bool {
    // `(?:(?<userinfo>…)@)?`: dropped when its run does not end at `@`.
    let mut i = pct_run(b, 0, userinfo_char);
    i = if b.get(i) == Some(&b'@') { i + 1 } else { 0 };
    if b.get(i) == Some(&b'[') {
        let Some(close) = b[i..].iter().position(|&c| c == b']') else {
            return false;
        };
        if !ip_literal(&b[i + 1..i + close]) {
            return false;
        }
        i += close + 1;
    } else {
        // `IPv4address | reg-name`: reg-name is a superset that runs at
        // least as far.
        i = pct_run(b, i, reg_name_char);
    }
    if b.get(i) == Some(&b':') {
        i += 1 + b[i + 1..].iter().take_while(|c| c.is_ascii_digit()).count();
    }
    if b.get(i) == Some(&b'/') {
        i = pct_run(b, i + 1, seg_char);
    }
    if b.get(i) == Some(&b'?') {
        let end = i + b[i..].iter().position(|&c| c == b'#').unwrap_or(b.len() - i);
        if std::str::from_utf8(&b[i + 1..end]).is_ok_and(bad_query_escape) {
            return false;
        }
        i = end;
    }
    if b.get(i) == Some(&b'#') {
        i = pct_run(b, i + 1, |c| seg_char(c) || c == b'?');
    }
    i == b.len()
}

/// `(?:%\h\h|[set])*+` from `i`.
fn pct_run(b: &[u8], mut i: usize, set: impl Fn(u8) -> bool) -> usize {
    loop {
        match b.get(i) {
            Some(b'%') if b.len() > i + 2 && b[i + 1].is_ascii_hexdigit() && b[i + 2].is_ascii_hexdigit() => i += 3,
            Some(&c) if set(c) => i += 1,
            _ => return i,
        }
    }
}

/// `[!$&-.0-9;=A-Z_a-z~]` — `&-.` is the range `&'()*+,-.`.
fn reg_name_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || b"!$&'()*+,-.;=_~".contains(&c)
}

fn userinfo_char(c: u8) -> bool {
    reg_name_char(c) || c == b':'
}

fn seg_char(c: u8) -> bool {
    userinfo_char(c) || c == b'@' || c == b'/'
}

/// `IP-literal` between the brackets: `IPv6address | IPvFuture`.
fn ip_literal(s: &[u8]) -> bool {
    if let Some(rest) = s.strip_prefix(b"v") {
        let hex = rest.iter().take_while(|c| c.is_ascii_hexdigit()).count();
        return hex > 0
            && rest.get(hex) == Some(&b'.')
            && rest.len() > hex + 1
            && rest[hex + 1..].iter().all(|&c| userinfo_char(c));
    }
    ipv6_address(s)
}

/// `IPv6address` as the reference's regex spells it. Its alternatives,
/// with `b` h16 groups before `::` and `a` 16-bit units after (an IPv4
/// tail counts 2): no `::` and 8 units; else `(a, b)` in `(7, 0)`, `(6, 1)`
/// — `\h{1,4}?` is a lazy quantifier, not an optional group — `(5, ≤2)`,
/// `(4, ≤3)`, `(3, ≤4)`, `(2, ≤5)`, `(1, ≤6)` and `(0, ≤7)`.
fn ipv6_address(s: &[u8]) -> bool {
    let text = std::str::from_utf8(s).unwrap_or("");
    let h16 = |g: &str| (1..=4).contains(&g.len()) && g.bytes().all(|c| c.is_ascii_hexdigit());
    // Units in a `:`-separated list whose last element may be an IPv4
    // address; `None` when an element is malformed.
    let units = |part: &str, ipv4_tail: bool| -> Option<usize> {
        if part.is_empty() {
            return Some(0);
        }
        let groups: Vec<&str> = part.split(':').collect();
        let (last, head) = groups.split_last()?;
        if !head.iter().all(|g| h16(g)) {
            return None;
        }
        if h16(last) {
            Some(groups.len())
        } else if ipv4_tail && ipv4_address(last) {
            Some(groups.len() + 1)
        } else {
            None
        }
    };
    match text.split_once("::") {
        None => units(text, true) == Some(8),
        Some((before, after)) => {
            if after.contains("::") {
                return false;
            }
            let (Some(b), Some(a)) = (units(before, false), units(after, true)) else {
                return false;
            };
            match a {
                7 => b == 0,
                6 => b == 1,
                0..=5 => b <= 7 - a,
                _ => false,
            }
        }
    }
}

/// `dec-octet "." dec-octet "." dec-octet "." dec-octet`, no leading zero.
fn ipv4_address(s: &str) -> bool {
    let octets: Vec<&str> = s.split('.').collect();
    octets.len() == 4
        && octets.iter().all(|o| {
            !o.is_empty()
                && o.len() <= 3
                && o.bytes().all(|c| c.is_ascii_digit())
                && (o.len() == 1 || !o.starts_with('0'))
                && o.parse::<u16>().is_ok_and(|n| n <= 255)
        })
}

/// `OPTIONS = /^  ([a-z]+): (.*)$/i`.
fn option_line(line: &str) -> Option<(String, String)> {
    let rest = line.strip_prefix("  ")?;
    let key_len = rest.bytes().take_while(u8::is_ascii_alphabetic).count();
    if key_len == 0 {
        return None;
    }
    let value = rest[key_len..].strip_prefix(": ")?;
    Some((rest[..key_len].to_string(), value.to_string()))
}

/// `lockfile.split(/((?:\r?\n)+)/)` without the separators, each line paired
/// with its 1-based line number (the `Position` Bundler reports on a parse
/// error).
fn split_lines(text: &str) -> Vec<(usize, &str)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut start = 0;
    let mut i = 0;
    let mut line = 1usize;
    while i < bytes.len() {
        let sep = |j: usize| -> usize {
            if bytes.get(j) == Some(&b'\n') {
                1
            } else if bytes.get(j) == Some(&b'\r') && bytes.get(j + 1) == Some(&b'\n') {
                2
            } else {
                0
            }
        };
        let first = sep(i);
        if first == 0 {
            i += 1;
            continue;
        }
        out.push((line, &text[start..i]));
        let mut j = i + first;
        line += 1;
        loop {
            let n = sep(j);
            if n == 0 {
                break;
            }
            line += 1;
            j += n;
        }
        start = j;
        i = j;
    }
    out.push((line, &text[start..]));
    out
}

/// Ruby's `\s`: ASCII space, `\t`, `\n`, `\v`, `\f`, `\r`.
fn is_ruby_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\x0b' | '\x0c' | '\r')
}

/// Ruby `String#split(",")`: trailing empty fields dropped.
fn ruby_split(text: &str, sep: char) -> Vec<&str> {
    let mut parts: Vec<&str> = text.split(sep).collect();
    while parts.last().is_some_and(|p| p.is_empty()) {
        parts.pop();
    }
    parts
}

/// The captures of Bundler's `NAME_VERSION` regex.
#[derive(Debug, PartialEq, Eq)]
struct NameVersion<'a> {
    spaces: usize,
    name: &'a str,
    version: Option<&'a str>,
    platform: Option<&'a str>,
    checksum: Option<&'a str>,
}

/// `NAME_VERSION = /^( {2}| {4}| {6})(?! )(.*?)(?: \(([^-]*)(?:-(.*))?\))?(!)?(?: ([^ ]+))?$/`,
/// matched with the regex's backtracking order: the shortest name for which
/// the rest matches, the version group preferred, the longest version and
/// platform first.
fn name_version(line: &str) -> Option<NameVersion<'_>> {
    let spaces = [2usize, 4, 6].into_iter().find(|&n| {
        line.len() >= n && line.as_bytes()[..n].iter().all(|&b| b == b' ') && line.as_bytes().get(n) != Some(&b' ')
    })?;
    let rest = &line[spaces..];
    for (end, _) in rest.char_indices().chain(std::iter::once((rest.len(), ' '))) {
        if let Some((version, platform, checksum)) = name_version_tail(&rest[end..]) {
            return Some(NameVersion { spaces, name: &rest[..end], version, platform, checksum });
        }
    }
    None
}

type Tail<'a> = (Option<&'a str>, Option<&'a str>, Option<&'a str>);

fn name_version_tail(tail: &str) -> Option<Tail<'_>> {
    if let Some(inner) = tail.strip_prefix(" (") {
        let vmax = inner.find('-').unwrap_or(inner.len());
        for vlen in (0..=vmax).rev().filter(|&n| inner.is_char_boundary(n)) {
            let after = &inner[vlen..];
            if let Some(region) = after.strip_prefix('-') {
                for plen in (0..=region.len()).rev().filter(|&n| region.is_char_boundary(n)) {
                    if let Some(r) = region[plen..].strip_prefix(')') {
                        if let Some(checksum) = bang_checksum(r) {
                            return Some((Some(&inner[..vlen]), Some(&region[..plen]), checksum));
                        }
                    }
                }
            }
            if let Some(r) = after.strip_prefix(')') {
                if let Some(checksum) = bang_checksum(r) {
                    return Some((Some(&inner[..vlen]), None, checksum));
                }
            }
        }
    }
    bang_checksum(tail).map(|checksum| (None, None, checksum))
}

/// `(!)?(?: ([^ ]+))?$` — the checksum, when the rest matches.
fn bang_checksum(rest: &str) -> Option<Option<&str>> {
    if let Some(c) = rest.strip_prefix('!').and_then(checksum_tail) {
        return Some(c);
    }
    checksum_tail(rest)
}

/// `(?: ([^ ]+))?$`.
fn checksum_tail(r: &str) -> Option<Option<&str>> {
    if r.is_empty() {
        return Some(None);
    }
    let c = r.strip_prefix(' ')?;
    (!c.is_empty() && !c.contains(' ')).then_some(Some(c))
}

/// `Gem::Version.new(v).to_s`, or `None` where it raises `ArgumentError`.
/// The `[^-]*` capture holds no `-`, so the prerelease half never applies.
fn gem_version(version: Option<&str>) -> Option<String> {
    let v = version.unwrap_or("").trim_matches(is_ruby_space);
    if v.is_empty() {
        return Some("0".to_string());
    }
    version_core(v).then(|| v.to_string())
}

/// `[0-9]+(?:\.[0-9a-zA-Z]+)*`, whole.
fn version_core(v: &str) -> bool {
    let mut parts = v.split('.');
    let head = parts.next().unwrap_or("");
    !head.is_empty()
        && head.bytes().all(|b| b.is_ascii_digit())
        && parts.all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric()))
}

/// `version.split(",").each(&:strip!)` then `Gem::Requirement.parse` per
/// element; a `BadRequirementError` makes Bundler's parse raise.
fn requirements_valid(version: Option<&str>) -> bool {
    let Some(version) = version else { return true };
    for element in ruby_split(version, ',') {
        let e = element.trim_matches(is_ruby_space);
        let ok = ["", "=", "!=", ">", "<", ">=", "<=", "~>"].iter().any(|op| {
            e.strip_prefix(op)
                .is_some_and(|rest| version_core(rest.trim_start_matches(is_ruby_space)))
        });
        if !ok {
            return false;
        }
    }
    true
}

/// A spec line's platform: `None` for `Gem::Platform::RUBY` (no capture, or
/// `""` / `"ruby"`, which `Gem::Platform.new` maps to it), else
/// `Gem::Platform.new(p).to_s`. `current` is the host's platform.
fn lock_platform(platform: Option<&str>) -> Result<Option<String>, Stop> {
    match platform {
        None | Some("" | "ruby") => Ok(None),
        Some("current") => Err(Stop::Unmodelled),
        Some(p) => Ok(Some(gem_platform(p))),
    }
}

/// `LazySpecification#full_name` — also the bundle directory name.
fn full_name(name: &str, version: &str, platform: Option<&str>) -> String {
    match platform {
        None => format!("{name}-{version}"),
        Some(p) => format!("{name}-{version}-{p}"),
    }
}

/// `Gem::Platform#initialize(String)` then `#to_s`.
fn gem_platform(arch: &str) -> String {
    let trimmed = arch.trim_end_matches('-');
    let (cpu, os) = match trimmed.split_once('-') {
        Some((c, o)) => (Some(c), Some(o)),
        None if trimmed.is_empty() => (None, None),
        None => (Some(trimmed), None),
    };
    let mut cpu_out: Option<String> = cpu.map(|c| if has_ix86(c) { "x86".to_string() } else { c.to_string() });
    let os_text = match os {
        Some(o) => Some(o),
        None => {
            cpu_out = None;
            cpu
        }
    };
    let (os_name, version): (String, Option<String>) = match os_text {
        None => ("unknown".into(), None),
        Some(os) => platform_os(os, &mut cpu_out),
    };
    let parts: Vec<String> = [cpu_out.clone(), Some(os_name), version].into_iter().flatten().collect();
    parts.join(if cpu_out.is_none() { "" } else { "-" })
}

/// `/i\d86/` anywhere.
fn has_ix86(cpu: &str) -> bool {
    let b = cpu.as_bytes();
    b.windows(4).any(|w| w[0] == b'i' && w[1].is_ascii_digit() && w[2] == b'8' && w[3] == b'6')
}

/// The `case os` arms of `Gem::Platform#initialize`.
fn platform_os(os: &str, cpu: &mut Option<String>) -> (String, Option<String>) {
    let digits = |s: &str| -> Option<String> {
        let n = s.bytes().take_while(u8::is_ascii_digit).count();
        (n > 0).then(|| s[..n].to_string())
    };
    // `<word>-?(\d+)?` at the leftmost `<word>`.
    let dashed_digits = |word: &str| -> Option<Option<String>> {
        let at = os.find(word)?;
        let after = &os[at + word.len()..];
        Some(digits(after.strip_prefix('-').unwrap_or(after)))
    };
    // `<word>-?(\d+(?:\.\d+)*)?`
    let dotted = |s: &str| -> Option<String> {
        let mut n = s.bytes().take_while(u8::is_ascii_digit).count();
        if n == 0 {
            return None;
        }
        loop {
            let rest = &s.as_bytes()[n..];
            let more = rest.iter().skip(1).take_while(|b| b.is_ascii_digit()).count();
            if rest.first() == Some(&b'.') && more > 0 {
                n += 1 + more;
            } else {
                break;
            }
        }
        Some(s[..n].to_string())
    };
    let dashed_dotted = |s: &str| dotted(s.strip_prefix('-').unwrap_or(s));
    // `<word>-?(\d+\.\d+)?`
    let dashed_pair = |word: &str| -> Option<Option<String>> {
        let at = os.find(word)?;
        let after = &os[at + word.len()..];
        let s = after.strip_prefix('-').unwrap_or(after);
        let a = s.bytes().take_while(u8::is_ascii_digit).count();
        let pair = (a > 0 && s.as_bytes().get(a) == Some(&b'.')).then(|| {
            let b = s[a + 1..].bytes().take_while(u8::is_ascii_digit).count();
            (b > 0).then(|| s[..a + 1 + b].to_string())
        });
        Some(pair.flatten())
    };
    let word = |s: &str| -> Option<String> {
        let n = s.bytes().take_while(|b| b.is_ascii_alphanumeric() || *b == b'_').count();
        (n > 0).then(|| s[..n].to_string())
    };
    if let Some(v) = dashed_digits("aix") {
        return ("aix".into(), v);
    }
    if os.contains("cygwin") {
        return ("cygwin".into(), None);
    }
    if let Some(v) = dashed_digits("darwin") {
        return ("darwin".into(), v);
    }
    if os == "macruby" {
        return ("macruby".into(), None);
    }
    if let Some(rest) = os.strip_prefix("macruby") {
        return ("macruby".into(), dashed_dotted(rest));
    }
    if let Some(v) = dashed_digits("freebsd") {
        return ("freebsd".into(), v);
    }
    if os == "java" || os == "jruby" {
        return ("java".into(), None);
    }
    if let Some(rest) = os.strip_prefix("java") {
        return ("java".into(), dashed_dotted(rest));
    }
    if let Some(rest) = os.strip_prefix("dalvik") {
        let s = rest.strip_prefix('-').unwrap_or(rest);
        // `^dalvik-?(\d+)?$` — anchored at both ends.
        if s.bytes().all(|b| b.is_ascii_digit()) {
            return ("dalvik".into(), digits(s));
        }
    }
    if os == "dotnet" {
        return ("dotnet".into(), None);
    }
    if let Some(rest) = os.strip_prefix("dotnet") {
        return ("dotnet".into(), dashed_dotted(rest));
    }
    if let Some(at) = os.find("linux") {
        let after = &os[at + 5..];
        return ("linux".into(), word(after.strip_prefix('-').unwrap_or(after)));
    }
    if os.contains("mingw32") {
        return ("mingw32".into(), None);
    }
    if let Some(at) = os.find("mingw") {
        let after = &os[at + 5..];
        return ("mingw".into(), word(after.strip_prefix('-').unwrap_or(after)));
    }
    if let Some((name, version)) = mswin(os) {
        if cpu.is_none() && name.ends_with("32") {
            *cpu = Some("x86".into());
        }
        return (name, version);
    }
    if os.contains("netbsdelf") {
        return ("netbsdelf".into(), None);
    }
    if let Some(v) = dashed_pair("openbsd") {
        return ("openbsd".into(), v);
    }
    if let Some(v) = dashed_pair("solaris") {
        return ("solaris".into(), v);
    }
    if os.contains("wasi") {
        return ("wasi".into(), None);
    }
    if let Some(head) = word(os) {
        // `^(\w+_platform)-?(\d+)?`: the longest leading word run ending in
        // `_platform` with at least one character before it.
        if let Some(end) = head.match_indices("_platform").filter(|(i, _)| *i > 0).map(|(i, _)| i + 9).max() {
            let after = &os[end..];
            return (head[..end].to_string(), digits(after.strip_prefix('-').unwrap_or(after)));
        }
    }
    ("unknown".into(), None)
}

/// `/(mswin\d+)(?:[_-](\d+))?/` at its leftmost match.
fn mswin(os: &str) -> Option<(String, Option<String>)> {
    let mut from = 0;
    while let Some(i) = os[from..].find("mswin") {
        let at = from + i;
        let after = &os[at + 5..];
        let n = after.bytes().take_while(u8::is_ascii_digit).count();
        if n > 0 {
            let name = os[at..at + 5 + n].to_string();
            let rest = &after[n..];
            let version = rest
                .strip_prefix(['_', '-'])
                .and_then(|r| {
                    let m = r.bytes().take_while(u8::is_ascii_digit).count();
                    (m > 0).then(|| r[..m].to_string())
                });
            return Some((name, version));
        }
        from = at + 5;
    }
    None
}

/// The pre-#171 overlay gate: the names locked under `GEM`'s `specs:` (four
/// spaces of indent). Kept as the fallback for a lockfile the port does not
/// model.
fn gem_section_names(text: &str) -> BTreeSet<String> {
    let mut gems = BTreeSet::new();
    let mut in_gem_section = false;
    for line in text.lines() {
        if !line.starts_with(' ') && !line.is_empty() {
            in_gem_section = line == "GEM";
            continue;
        }
        if !in_gem_section {
            continue;
        }
        let Some(rest) = line.strip_prefix("    ") else {
            continue;
        };
        if rest.starts_with(' ') {
            continue;
        }
        if let Some(name) = rest.split(' ').next() {
            if !name.is_empty() {
                gems.insert(name.to_string());
            }
        }
    }
    gems
}

// ===========================================================================
// The bundle `sig/` walk (`BundleSigDiscovery`)
// ===========================================================================

/// The bundle `sig/` directories the reference loads, and the locked names
/// they belong to (`locked_names_of`; empty without a lockfile).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BundleSigs {
    pub dirs: Vec<PathBuf>,
    pub names: BTreeSet<String>,
}

/// `BundleSigDiscovery.discover` for this configuration, or `None` when the
/// port cannot tell what the reference walks.
#[must_use]
pub fn discover(cfg: &BundlerConfig, root: &Path, lock: &Lock) -> Option<BundleSigs> {
    let root = absolute_root(root);
    let Lock::Parsed(locked) = lock else {
        return None;
    };
    let Some(bundle) = resolve_bundle_path(cfg, &root, crate::config::dir_home().as_deref())? else {
        return Some(BundleSigs::default());
    };
    // Issue #1122: the reference globs the bundle root through `RootedGlob`,
    // so a case-variant `BUNDLE_PATH` (`VENDOR/BUNDLE` over `vendor/bundle`)
    // yields the on-disk spelling for every discovered gem `sig/` — the same
    // spelling `project_sig_files` keys its files by and the run-stats prefix
    // test reads. Ruby's glob also renders the pattern's literal segments
    // (`ruby`, `gems`, `sig`), so each discovered dir goes through the same
    // renderer; one cache keeps the shared ancestors listed once. Off Darwin
    // it is the identity.
    let mut roots = rigor_index::GlobRootCache::new();
    let bundle = roots.glob_spelling(&bundle).unwrap_or(bundle);
    let all: Vec<PathBuf> = sig_glob(&bundle)
        .into_iter()
        .map(|dir| roots.glob_spelling(&dir).unwrap_or(dir))
        .collect();
    let mut out = BundleSigs::default();
    if locked.is_empty() {
        out.dirs = all
            .into_iter()
            .filter(|d| !SKIPPED_GEMS_BY_DEFAULT.contains(&gem_name_from_sig_path(d).as_str()))
            .collect();
        return Some(out);
    }
    let names = locked_dir_names(locked);
    for dir in all {
        if let Some(name) = locked_name_of(&dir, locked, &names) {
            if !SKIPPED_GEMS_BY_DEFAULT.contains(&name.as_str()) {
                out.names.insert(name);
                out.dirs.push(dir);
            }
        }
    }
    Some(out)
}

/// `resolve_bundle_path`: `Some(None)` when there is no bundle, `None` when
/// the port cannot tell.
fn resolve_bundle_path(cfg: &BundlerConfig, root: &Path, home: Option<&str>) -> Option<Option<PathBuf>> {
    match &cfg.bundle_path {
        BundlerValue::Unmodelled => None,
        BundlerValue::Set(text) => {
            let path = crate::config::expand_config_entry(text, root);
            Some(path.is_dir().then_some(path))
        }
        BundlerValue::Unset => {
            if !cfg.auto_detect {
                return Some(None);
            }
            // 1. The project's `.bundle/config` — taken whether or not the
            //    directory exists.
            if let Some(configured) = read_bundle_config_path(&root.join(".bundle").join("config"))? {
                return Some(Some(crate::config::expand_config_entry(&configured, root)));
            }
            // 2. `vendor/bundle/`.
            let vendor = root.join("vendor").join("bundle");
            if vendor.is_dir() {
                return Some(Some(vendor));
            }
            // 3. The user-global config, only when it names a directory.
            let Some(home) = home else {
                return Some(None);
            };
            let Some(configured) = read_bundle_config_path(&Path::new(home).join(".bundle").join("config"))? else {
                return Some(None);
            };
            let resolved = crate::config::expand_config_entry(&configured, root);
            Some(resolved.is_dir().then_some(resolved))
        }
    }
}

/// `read_bundle_config_path`: the `BUNDLE_PATH` a `.bundle/config` names
/// (`YAML.safe_load_file`; any failure reads as none). `None` when the port
/// cannot decode the file.
fn read_bundle_config_path(path: &Path) -> Option<Option<String>> {
    if !path.exists() {
        return Some(None);
    }
    let Ok(bytes) = std::fs::read(path) else {
        return Some(None);
    };
    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        // `File.open(path, 'r:bom|utf-8')` raises `ArgumentError` on a
        // UTF-16 BOM; libyaml fails an invalid UTF-8 octet as it decodes
        // its first 16 KiB raw chunk (`Psych::SyntaxError`). Both are
        // rescued. A bad byte past that chunk may come after the first
        // document, which Psych never decodes.
        Err(e) => {
            let bytes = e.as_bytes();
            let utf16 = bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]);
            return (utf16 || bytes.len() <= 8192).then_some(None);
        }
    };
    // `'r:bom|utf-8'` drops a leading UTF-8 BOM; `psych_doc` (libyaml, as
    // Psych drives it) handles any further one.
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let Ok(raw) = crate::psych_doc::parse_first_document(text) else {
        return Some(None);
    };
    let Ok(crate::psych_doc::Loaded::Map(pairs)) = crate::psych_doc::visit_config(&raw) else {
        return Some(None);
    };
    // `Hash#[]` reads the last of duplicate keys.
    let value = pairs.iter().rev().find(|(k, _)| {
        matches!(k, crate::psych_doc::Loaded::Scalar(crate::baseline::PsychScalar::Str(s)) if s == "BUNDLE_PATH")
    });
    let Some((_, value)) = value else {
        return Some(None);
    };
    if value.falsy() {
        return Some(None);
    }
    let text = value.to_s();
    Some((!text.is_empty()).then_some(text))
}

/// `RootedGlob.glob(bundle, pattern)` for both `SIG_GLOBS`: every
/// `ruby/*/gems/*/sig` and `ruby/*/bundler/gems/*/sig` entry. `*` skips
/// dot-named entries, as `Dir.glob` does.
fn sig_glob(bundle: &Path) -> Vec<PathBuf> {
    fn children(dir: &Path) -> Vec<PathBuf> {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut out: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        out.sort();
        out
    }
    let mut out = Vec::new();
    for ruby in children(&bundle.join("ruby")) {
        for layout in [ruby.join("gems"), ruby.join("bundler").join("gems")] {
            for gem in children(&layout) {
                let sig = gem.join("sig");
                if std::fs::symlink_metadata(&sig).is_ok() {
                    out.push(sig);
                }
            }
        }
    }
    out
}

/// `git_sourced_layout?`: `<…>/bundler/gems/<dir>/sig`.
fn git_sourced_layout(sig_dir: &Path) -> bool {
    let gems = sig_dir.parent().and_then(Path::parent);
    gems.and_then(Path::file_name).is_some_and(|n| n == "gems")
        && gems.and_then(Path::parent).and_then(Path::file_name).is_some_and(|n| n == "bundler")
}

fn gem_dir_name(sig_dir: &Path) -> String {
    sig_dir
        .parent()
        .and_then(Path::file_name)
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// `gem_name_from_sig_path`: strip `-<12 hex>` (git layout) or everything
/// from the first `-<digit>` (rubygems layout).
fn gem_name_from_sig_path(sig_dir: &Path) -> String {
    let dir = gem_dir_name(sig_dir);
    if git_sourced_layout(sig_dir) {
        let b = dir.as_bytes();
        if b.len() >= 13
            && b[b.len() - 13] == b'-'
            && b[b.len() - 12..].iter().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
        {
            return dir[..dir.len() - 13].to_string();
        }
        return dir;
    }
    let b = dir.as_bytes();
    match (0..b.len().saturating_sub(1)).find(|&i| b[i] == b'-' && b[i + 1].is_ascii_digit()) {
        Some(i) => dir[..i].to_string(),
        None => dir,
    }
}

/// `locked_dir_names`: bundle directory basename → locked gem name.
fn locked_dir_names(locked: &BTreeMap<String, LockedGem>) -> BTreeMap<String, String> {
    let mut names = BTreeMap::new();
    for gem in locked.values() {
        for dir in &gem.dir_names {
            names.insert(dir.clone(), gem.name.clone());
        }
    }
    names
}

/// `locked_name_of`: a git-layout directory by a currently git-sourced
/// locked name, a rubygems one by its exact `<name>-<version>[-<platform>]`.
fn locked_name_of(
    sig_dir: &Path,
    locked: &BTreeMap<String, LockedGem>,
    names: &BTreeMap<String, String>,
) -> Option<String> {
    if git_sourced_layout(sig_dir) {
        let name = gem_name_from_sig_path(sig_dir);
        return locked.get(&name).is_some_and(|g| g.git_source).then_some(name);
    }
    names.get(&gem_dir_name(sig_dir)).cloned()
}

// ===========================================================================
// ADR-72 overlays
// ===========================================================================

/// The overlay plugin ids auto-selected for a project rooted at `root`
/// (reference `gem_overlay_paths`): for each locked gem with a bundled
/// overlay whose RBS coverage is `:missing` — not a project path gem, no own
/// `sig/` in the bundle, no `rbs collection` copy — its plugin id.
///
/// `collection_dirs` are the run's `rbs collection` gem directories
/// (`<collection>/<name>/<version>`); `project_gems` the project's own path
/// gems. Falls back to the pre-#171 `GEM`-section gate when the lockfile or
/// the bundle walk is one the port does not model.
#[must_use]
pub fn auto_detected_overlays(
    cfg: &BundlerConfig,
    root: &Path,
    lock: &Lock,
    bundle: Option<&BundleSigs>,
    collection_dirs: &[PathBuf],
    project_gems: &BTreeSet<String>,
) -> Vec<String> {
    let (Lock::Parsed(locked), Some(bundle)) = (lock, bundle) else {
        return legacy_overlays(cfg, root);
    };
    let collection: BTreeSet<String> = collection_dirs
        .iter()
        .filter_map(|d| d.parent().and_then(Path::file_name))
        .map(|n| n.to_string_lossy().into_owned())
        .collect();
    GEM_OVERLAY_PLUGIN_IDS
        .iter()
        .filter(|(gem, _)| {
            locked.contains_key(*gem)
                && !project_gems.contains(*gem)
                && !bundle.names.contains(*gem)
                && !collection.contains(*gem)
        })
        .map(|(_, plugin)| (*plugin).to_string())
        .collect()
}

fn legacy_overlays(cfg: &BundlerConfig, root: &Path) -> Vec<String> {
    if !cfg.auto_detect {
        return Vec::new();
    }
    let locked = match std::fs::read_to_string(root.join("Gemfile.lock")) {
        Ok(text) => gem_section_names(&text),
        Err(_) => return Vec::new(),
    };
    GEM_OVERLAY_PLUGIN_IDS
        .iter()
        .filter(|(gem, _)| locked.contains(*gem))
        .map(|(_, plugin)| (*plugin).to_string())
        .collect()
}

#[cfg(test)]
mod tests;
