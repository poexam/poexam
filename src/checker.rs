// SPDX-FileCopyrightText: 2026 Sébastien Helleu <flashcode@flashtux.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Checker for PO files.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs::File,
    io::Read,
    ops::Range,
    path::{Path, PathBuf},
};

use colored::Colorize;
use encoding_rs::Encoding;
use rayon::prelude::*;

use crate::{
    args,
    config::{self, Config, find_config_path},
    diagnostic::{Diagnostic, Severity},
    dict::{self, CachedDict},
    dir::find_po_files,
    fix::{Edit, FixTarget, apply_msgstr_fixes},
    po::{
        entry::Entry, format::language::Language, parser::Parser, wrap::format_message_block,
        writer::write_with_replacements,
    },
    result::display_result,
    rules::rule::{EntrySummary, Rule, Rules, get_all_rules, get_selected_rules},
};

/// Name of the diagnostic reported when the fixed file can not be written.
pub const FIX_WRITE_ERROR: &str = "fix-write-error";

#[derive(Default)]
pub struct CheckFileResult {
    pub path: PathBuf,
    pub config: Config,
    pub rules: Rules,
    pub diagnostics: Vec<Diagnostic>,
    /// How many distinct msgstrs were rewritten when `--fix` ran on this file.
    /// Always 0 when `--fix` was not requested or when nothing needed fixing.
    pub fixes_applied: usize,
    /// Language of the file (e.g. `pt_BR`).
    pub language: String,
    /// Summaries of the entries, by rule comparing the entries of all the
    /// files (see [`RuleChecker::uses_files`](crate::rules::rule::RuleChecker::uses_files)).
    pub summaries: BTreeMap<&'static str, Vec<EntrySummary>>,
}

#[derive(Default)]
pub struct Checker<'d> {
    pub path: PathBuf,
    pub config: Config,
    /// Dictionary used to check the context and source strings (English), with
    /// the words already checked in this file.
    pub dict_id: Option<CachedDict>,
    /// Dictionary used to check the translated strings (language of the file),
    /// with the words already checked in this file.
    pub dict_str: Option<CachedDict>,
    /// Lowercase words loaded from `check.force_trans_file` (one per line).
    /// Used by the `force-trans` rule.
    pub force_trans_words: Option<HashSet<String>>,
    /// Lowercase words loaded from `check.no_trans_file` (one per line).
    /// Used by the `no-trans` rule.
    pub no_trans_words: Option<HashSet<String>>,
    pub diagnostics: Vec<Diagnostic>,
    /// Summaries of the entries, by rule comparing the entries of all the
    /// files (see [`RuleChecker::uses_files`](crate::rules::rule::RuleChecker::uses_files)).
    pub summaries: BTreeMap<&'static str, Vec<EntrySummary>>,
    parser: Parser<'d>,
}

impl<'d> Checker<'d> {
    /// Create a new `Checker` for the given data and rules.
    pub fn new(data: &'d [u8]) -> Self {
        Checker {
            parser: Parser::new(data),
            ..Default::default()
        }
    }

    /// Set the path of the file being checked.
    pub fn with_path(mut self, path: &Path) -> Self {
        self.path = PathBuf::from(path);
        self
    }

    /// Set the path of the file being checked.
    pub fn with_config(mut self, config: Config) -> Self {
        self.config = config;
        self
    }

    /// Get the language of the file being checked (e.g. `pt_BR`).
    pub fn language(&self) -> &str {
        self.parser.language()
    }

    /// Get the language code of the file being checked (e.g. `pt`).
    pub fn language_code(&self) -> &str {
        self.parser.language_code()
    }

    /// Get the country of the file being checked (e.g. `BR`).
    pub fn country(&self) -> &str {
        self.parser.country()
    }

    /// Return the data of the file being checked (raw bytes).
    pub const fn data(&self) -> &'d [u8] {
        self.parser.data()
    }

    /// Return `true` if the diagnostics with this severity are reported
    /// (option `--severity`, all by default).
    pub fn is_severity_enabled(&self, severity: Severity) -> bool {
        self.config.check.severity_enabled(severity)
    }

    /// Return the encoding name.
    pub fn encoding_name(&self) -> &'static str {
        self.parser.encoding_name()
    }

    /// Return the number of plurals for the file being parsed.
    pub const fn nplurals(&self) -> u32 {
        self.parser.nplurals()
    }

    /// Load the word list for a `force-trans` / `no-trans` rule via
    /// [`config::load_word_list`], or emit a warning diagnostic when the file
    /// can not be read (mirrors the behavior of the spelling rules when a
    /// dictionary is missing).
    fn load_rule_word_list(
        &mut self,
        rule_name: &'static str,
        path: Option<PathBuf>,
    ) -> Option<HashSet<String>> {
        let path = path?;
        match config::load_word_list(&path) {
            Ok(words) => Some(words),
            Err(err) => {
                self.diagnostics.push(Diagnostic::new(
                    &self.path,
                    rule_name,
                    Severity::Warning,
                    format!(
                        "words file not found for rule '{rule_name}' (path: {}): {err}, {rule_name} rule ignored",
                        path.display()
                    ),
                ));
                None
            }
        }
    }

    /// Check the PO entry using the given rule.
    ///
    /// This function calls the following functions defined in the rule that implements
    /// the trait [`RuleChecker`](crate::rules::rule::RuleChecker):
    /// - [`check_entry`](crate::rules::rule::RuleChecker::check_entry): check the global entry
    /// - [`check_ctxt`](crate::rules::rule::RuleChecker::check_ctxt): check the context string (msgctxt)
    /// - [`check_msg`](crate::rules::rule::RuleChecker::check_msg): check the strings:
    ///   - `msgid` / `msgstr[0]`
    ///   - `msgid_plural` / `msgstr[n]` (for each n > 0)
    fn check_entry(&self, entry: &Entry, rule: &Rule, untranslated_rule: bool) -> Vec<Diagnostic> {
        let mut diags = vec![];
        let rule_is_untranslated = rule.name() == "untranslated";
        diags.extend(rule.check_entry(self, entry));
        if let Some(msgctxt) = &entry.msgctxt {
            diags.extend(rule.check_ctxt(self, entry, msgctxt));
        }
        if let (Some(msgid), Some(msgstr_0)) = (&entry.msgid, entry.msgstr.get(&0))
            && (!msgstr_0.value.is_empty() || (untranslated_rule && rule_is_untranslated))
        {
            diags.extend(rule.check_msg(self, entry, msgid, msgstr_0));
        }
        if let Some(msgid_plural) = &entry.msgid_plural {
            for (_, msgstr_n) in entry.iter_plural_strs() {
                if !msgstr_n.value.is_empty() || (untranslated_rule && rule_is_untranslated) {
                    diags.extend(rule.check_msg(self, entry, msgid_plural, msgstr_n));
                }
            }
        }
        diags
    }

    /// Return `true` if the rule must not check the entry, because of a
    /// `noqa` flag (except for the rule `noqa` and with option `--noqa`).
    fn rule_skipped(&self, entry: &Entry, rule: &Rule) -> bool {
        rule.name() != "noqa"
            && !self.config.check.noqa
            && (entry.noqa || entry.noqa_rules.iter().any(|r| r == rule.name()))
    }

    /// Load the dictionaries used by the spelling rules (called when the
    /// header is parsed, as the dictionary of translations depends on the
    /// language of the file).
    ///
    /// An error loading a dictionary is reported once, setting the
    /// `error_dict_id` / `error_dict_str` flags.
    fn load_dicts(&mut self, rules: &Rules, error_dict_id: &mut bool, error_dict_str: &mut bool) {
        if (rules.spelling_ctxt_rule || rules.spelling_id_rule || rules.spelling_extracted_rule)
            && self
                .config
                .check
                .spelling_enabled(&self.config.check.spelling_lang_id)
        {
            self.dict_id = match dict::get_dict(
                self.config.check.path_dicts.as_path(),
                self.config.check.path_words.as_ref(),
                &self.config.check.spelling_lang_id,
            ) {
                Ok(dict) => Some(CachedDict::new(dict)),
                Err(err) => {
                    if !*error_dict_id {
                        self.diagnostics.push(Diagnostic::new(
                            &self.path,
                            "spelling-ctxt-id",
                            Severity::Warning,
                            err.to_string(),
                        ));
                    }
                    *error_dict_id = true;
                    None
                }
            }
        }
        let language = self.parser.language();
        if (rules.spelling_str_rule && self.dict_str.is_none())
            && self.config.check.spelling_enabled(language)
        {
            self.dict_str = match dict::get_dict(
                self.config.check.path_dicts.as_path(),
                self.config.check.path_words.as_ref(),
                language,
            ) {
                Ok(dict) => Some(CachedDict::new(dict)),
                Err(err) => {
                    if !*error_dict_str {
                        self.diagnostics.push(Diagnostic::new(
                            &self.path,
                            "spelling-str",
                            Severity::Warning,
                            err.to_string(),
                        ));
                    }
                    *error_dict_str = true;
                    None
                }
            };
        }
    }

    /// Perform all checks on every entry of the PO file.
    ///
    /// This function calls the following function defined in the rule that implements
    /// the trait [`RuleChecker`](crate::rules::rule::RuleChecker):
    /// - [`check_file`](crate::rules::rule::RuleChecker::check_file): check the entire file
    ///
    /// Then, for each entry, it calls the function [`check_entry`](crate::checker::Checker::check_entry)
    /// to check the entry with the given rule.
    pub(crate) fn do_all_checks(&mut self, rules: &Rules) {
        self.parser.set_parse_comments(rules.comments);
        // Load word lists for `force-trans` / `no-trans` rules if enabled. These
        // lists are independent of the PO file's header, so we load them up
        // front and surface any file-read error as a single diagnostic.
        if rules.force_trans_rule {
            self.force_trans_words =
                self.load_rule_word_list("force-trans", self.config.check.force_trans_file.clone());
        }
        if rules.no_trans_rule {
            self.no_trans_words =
                self.load_rule_word_list("no-trans", self.config.check.no_trans_file.clone());
        }
        // Run rules for the entire file (e.g. check compilation of the file with msgfmt command).
        for rule in &rules.enabled {
            self.diagnostics.extend(rule.check_file(self));
        }
        let mut error_dict_id = false;
        let mut error_dict_str = false;
        // Entries kept for the rules checking all the entries at once.
        let mut entries = vec![];
        while let Some(entry) = self.parser.next() {
            if entry.is_header() {
                self.load_dicts(rules, &mut error_dict_id, &mut error_dict_str);
                if let Some(msgstr_0) = entry.msgstr.get(&0) {
                    for rule in &rules.enabled {
                        if self.rule_skipped(&entry, rule) {
                            continue;
                        }
                        self.diagnostics
                            .extend(rule.check_header(self, &entry, msgstr_0));
                    }
                }
                continue;
            }
            let filtered = (!entry.is_translated() && !rules.untranslated_rule)
                || (entry.fuzzy && !self.config.check.fuzzy && !rules.fuzzy_rule)
                || (entry.noqa && !self.config.check.noqa && !rules.noqa_rule)
                || (entry.obsolete && !self.config.check.obsolete && !rules.obsolete_rule);
            if filtered {
                // Only the rules checking all the entries see this entry.
                if rules.all_entries {
                    for rule in rules.enabled.iter().filter(|r| r.checks_all_entries()) {
                        if !self.rule_skipped(&entry, rule) {
                            self.diagnostics.extend(rule.check_entry(self, &entry));
                        }
                    }
                }
                continue;
            }
            for rule in &rules.enabled {
                if self.rule_skipped(&entry, rule) {
                    continue;
                }
                self.diagnostics
                    .extend(self.check_entry(&entry, rule, rules.untranslated_rule));
            }
            if rules.files {
                self.summarize_entry(rules, &entry);
            }
            if rules.entries {
                entries.push(entry);
            }
        }
        if rules.entries {
            self.check_all_entries(rules, &entries);
        }
        // The summaries are kept until all the files are checked.
        for summaries in self.summaries.values_mut() {
            summaries.shrink_to_fit();
        }
    }

    /// Keep the summary of the entry for the rules comparing the entries of
    /// all the files.
    fn summarize_entry(&mut self, rules: &Rules, entry: &Entry) {
        for rule in rules.enabled.iter().filter(|r| r.uses_files()) {
            if self.rule_skipped(entry, rule) {
                continue;
            }
            if let Some(summary) = rule.summarize_entry(entry) {
                self.summaries.entry(rule.name()).or_default().push(summary);
            }
        }
    }

    /// Run the rules checking all the entries of the file at once, each rule
    /// receiving the entries without a `noqa` flag for this rule.
    fn check_all_entries(&mut self, rules: &Rules, entries: &[Entry]) {
        for rule in rules.enabled.iter().filter(|r| r.uses_entries()) {
            let rule_entries: Vec<&Entry> = entries
                .iter()
                .filter(|entry| !self.rule_skipped(entry, rule))
                .collect();
            let diags = rule.check_entries(self, &rule_entries);
            self.diagnostics.extend(diags);
        }
    }
}

/// Encode a block built in UTF-8 with `encoding`, or return `None` if a char
/// can not be encoded (or if the encoding is not compatible with ASCII, e.g.
/// UTF-16).
fn encode_block(bytes: Vec<u8>, encoding: &'static Encoding) -> Option<Vec<u8>> {
    if encoding == encoding_rs::UTF_8 {
        return Some(bytes);
    }
    if encoding.output_encoding() != encoding {
        return None;
    }
    let block = String::from_utf8(bytes).ok()?;
    let (encoded, _, errors) = encoding.encode(&block);
    (!errors).then(|| encoded.into_owned())
}

/// Apply every fixable diagnostic to `data` and return the rewritten bytes
/// together with the count of distinct fixes that were actually applied
/// (msgstrs rewritten + entries deleted), or `None` if there is nothing to
/// rewrite (no fixes, or every fix is in conflict and skipped).
///
/// When `allow_unsafe` is false, fixes flagged unsafe (see [`Fix::safe`](crate::fix::Fix::safe)) are
/// skipped, so `--fix` alone applies only safe fixes; `--unsafe-fixes` sets this
/// to true to also apply the unsafe ones.
fn apply_fixes_to_data(
    data: &[u8],
    diagnostics: &[Diagnostic],
    page_width: usize,
    allow_unsafe: bool,
) -> Option<(Vec<u8>, usize)> {
    // Bucket fixes by target kind.
    let mut edits_by_range: BTreeMap<(usize, usize), Vec<Edit>> = BTreeMap::new();
    let mut entry_deletions: BTreeSet<(usize, usize)> = BTreeSet::new();
    let mut blocks: BTreeMap<(usize, usize), &[u8]> = BTreeMap::new();
    for diag in diagnostics {
        let Some(fix) = &diag.fix else { continue };
        if !fix.safe && !allow_unsafe {
            continue;
        }
        match &fix.target {
            FixTarget::Msgstr { file_byte_range } => {
                let key = (file_byte_range.start, file_byte_range.end);
                edits_by_range
                    .entry(key)
                    .or_default()
                    .extend(fix.edits.iter().cloned());
            }
            FixTarget::Entry { file_byte_range } => {
                entry_deletions.insert((file_byte_range.start, file_byte_range.end));
            }
            FixTarget::Block {
                file_byte_range,
                bytes,
            } => {
                blocks.insert((file_byte_range.start, file_byte_range.end), bytes);
            }
        }
    }
    if edits_by_range.is_empty() && entry_deletions.is_empty() && blocks.is_empty() {
        return None;
    }
    let mut replacements: Vec<(Range<usize>, Vec<u8>)> = Vec::new();
    // Entry deletions: splice the whole range out.
    for (start, end) in &entry_deletions {
        replacements.push((*start..*end, Vec::new()));
    }
    // Re-parse so we can look up the decoded value of each msgstr with edits
    // by its byte range, with the `no-wrap` flag and the format language of its
    // entry (not needed if there are only block replacements).
    let mut msgstr_values: HashMap<(usize, usize), (String, bool, Language)> = HashMap::new();
    let mut encoding = encoding_rs::UTF_8;
    if !edits_by_range.is_empty() {
        let mut parser = Parser::new(data);
        for entry in parser.by_ref() {
            // An entry not decoded from the encoding of the file, or a message
            // with escape sequences not decoded can not be written back from
            // its value.
            if entry.encoding_error {
                continue;
            }
            for msg in entry.msgstr.into_values() {
                let key = (msg.byte_range.start, msg.byte_range.end);
                if !msg.undecoded_escapes && edits_by_range.contains_key(&key) {
                    msgstr_values.insert(key, (msg.value, entry.nowrap, entry.format_language));
                }
            }
        }
        encoding = parser.encoding();
    }
    // The deleted entries don't overlap: only the last one starting before
    // the key can contain it.
    let in_deleted_entry = |key: (usize, usize)| {
        entry_deletions
            .range(..=(key.0, usize::MAX))
            .next_back()
            .is_some_and(|(_, end)| key.1 <= *end)
    };
    // Msgstr blocks rewritten by their edits.
    let mut rewritten: HashSet<(usize, usize)> = HashSet::new();
    for (key, edits) in edits_by_range {
        // Skip msgstr fixes whose target lives inside an entry that's being
        // deleted: the msgstr edit would conflict with the parent deletion,
        // and the change is moot since the whole entry is going away.
        if in_deleted_entry(key) {
            continue;
        }
        let Some((value, nowrap, format)) = msgstr_values.get(&key) else {
            continue;
        };
        let Ok(new_value) = apply_msgstr_fixes(value, &edits) else {
            continue;
        };
        if new_value == *value {
            continue;
        }
        let range = key.0..key.1;
        let original_block = &data[range.clone()];
        let width = if *nowrap { 0 } else { page_width };
        let bytes = format_message_block(original_block, &new_value, width, *format);
        // The values are decoded to UTF-8: encode the block with the encoding
        // of the file, skip it if a char can not be encoded.
        let Some(bytes) = encode_block(bytes, encoding) else {
            continue;
        };
        rewritten.insert(key);
        replacements.push((range, bytes));
    }
    // Replacements of whole blocks, skipped when the block is in a deleted
    // entry or already rewritten by the edits of its msgstr (rewrapped anyway).
    for (key, bytes) in blocks {
        if in_deleted_entry(key) || rewritten.contains(&key) {
            continue;
        }
        replacements.push((key.0..key.1, bytes.to_vec()));
    }
    if replacements.is_empty() {
        return None;
    }
    let count = replacements.len();
    write_with_replacements(data, replacements)
        .ok()
        .map(|bytes| (bytes, count))
}

/// Rewrite the file on disk with the fixed bytes, then re-run the rules on the
/// new contents so the returned diagnostics reflect the post-fix state.
///
/// Returns a `CheckFileResult` carrying either the re-check result or, if
/// writing the file fails, the result of the first check (`original`, the
/// file being unchanged on disk, so no problem is fixed) with a
/// `fix-write-error` diagnostic.
fn rewrite_and_recheck(
    path: &PathBuf,
    new_data: &[u8],
    fixes_applied: usize,
    mut original: CheckFileResult,
) -> CheckFileResult {
    if let Err(err) = std::fs::write(path, new_data) {
        original.diagnostics.push(Diagnostic::new(
            path.as_path(),
            FIX_WRITE_ERROR,
            Severity::Error,
            err.to_string(),
        ));
        return original;
    }
    let mut checker = Checker::new(new_data)
        .with_path(path)
        .with_config(original.config);
    checker.do_all_checks(&original.rules);
    file_result(path, checker, original.rules, fixes_applied)
}

/// Build the `CheckFileResult` of a checked file.
fn file_result(
    path: &Path,
    checker: Checker,
    rules: Rules,
    fixes_applied: usize,
) -> CheckFileResult {
    CheckFileResult {
        path: PathBuf::from(path),
        // Needed only by the rules comparing the entries of all the files.
        language: if rules.files {
            checker.language().to_string()
        } else {
            String::new()
        },
        config: checker.config,
        rules,
        diagnostics: checker.diagnostics,
        fixes_applied,
        summaries: checker.summaries,
    }
}

/// Build a `CheckFileResult` holding a single error diagnostic.
fn error_result(path: &Path, rule: &'static str, message: String) -> CheckFileResult {
    CheckFileResult {
        path: PathBuf::from(path),
        diagnostics: vec![Diagnostic::new(path, rule, Severity::Error, message)],
        ..Default::default()
    }
}

/// Return `true` if the path matches any of the `exclude` glob patterns.
///
/// Each pattern is matched against the path relative to `base_dir` (when the
/// file is under it), the absolute path and the file name, so `test_*.po`
/// excludes a file at any depth while `vendor/**` excludes a whole directory
/// tree under `base_dir`.
fn path_excluded(
    path: &Path,
    base_dir: Option<&Path>,
    exclude: &[String],
) -> Result<bool, globset::Error> {
    if exclude.is_empty() {
        return Ok(false);
    }
    let abs_path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let rel_path = base_dir
        .and_then(|dir| dir.canonicalize().ok())
        .and_then(|dir| abs_path.strip_prefix(dir).ok().map(Path::to_path_buf));
    for pattern in exclude {
        let matcher = globset::Glob::new(pattern)?.compile_matcher();
        if rel_path.as_deref().is_some_and(|rel| matcher.is_match(rel))
            || matcher.is_match(&abs_path)
            || matcher.is_match(path)
            || path.file_name().is_some_and(|name| matcher.is_match(name))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Return `true` if the language in the PO file header is in `langs`.
fn language_selected(data: &[u8], langs: &[String]) -> bool {
    // Parse entries up to the header to get the language of the file.
    let mut parser = Parser::new(data);
    for entry in parser.by_ref() {
        if entry.is_header() {
            break;
        }
    }
    langs.iter().any(|s| s == parser.language())
}

/// Check a single PO file and return the list of diagnostics found.
///
/// Return `None` when the path matches a pattern in the config key `exclude`,
/// or when the config key `langs` is set and the language in the PO file
/// header is not in the list: the file is then completely ignored.
fn check_file(path: &PathBuf, args: &args::CheckArgs) -> Option<CheckFileResult> {
    let path_config = if args.no_config {
        None
    } else {
        match args.config.as_ref() {
            Some(path) => match path.canonicalize() {
                Ok(abs_path) => Some(abs_path),
                Err(_) => Some(PathBuf::from(path)),
            },
            None => find_config_path(path),
        }
    };
    let config = match Config::new(path_config.as_ref()) {
        Ok(cfg) => cfg.with_args_check(args),
        Err(err) => {
            return Some(error_result(
                path,
                "config-error",
                format!(
                    "invalid config file (path: {}): {err}",
                    path_config.unwrap_or_default().display()
                ),
            ));
        }
    };
    // Patterns from the command line are relative to the current directory,
    // patterns from the config file are relative to the project root.
    let exclude_base = if args.exclude.is_some() {
        std::env::current_dir().ok()
    } else {
        config.root_dir()
    };
    match path_excluded(path, exclude_base.as_deref(), &config.check.exclude) {
        Ok(true) => return None,
        Ok(false) => {}
        Err(err) => {
            return Some(error_result(
                path,
                "config-error",
                format!("invalid exclude pattern: {err}"),
            ));
        }
    }
    let rules = match get_selected_rules(&config) {
        Ok(selected_rules) => selected_rules,
        Err(err) => {
            return Some(error_result(path, "rules-error", err.to_string()));
        }
    };
    let mut data: Vec<u8> = Vec::new();
    match File::open(path) {
        Ok(mut file) => {
            if let Err(err) = file.read_to_end(&mut data) {
                return Some(error_result(path, "read-error", err.to_string()));
            }
        }
        Err(err) => {
            return Some(error_result(path, "read-error", err.to_string()));
        }
    }
    if !config.check.langs.is_empty() && !language_selected(&data, &config.check.langs) {
        return None;
    }
    let mut checker = Checker::new(&data).with_path(path).with_config(config);
    checker.do_all_checks(&rules);
    if args.fix {
        if let Some((new_data, fixes_applied)) = apply_fixes_to_data(
            &data,
            &checker.diagnostics,
            checker.config.check.width,
            checker.config.check.unsafe_fixes,
        ) {
            let original = file_result(path, checker, rules, 0);
            return Some(rewrite_and_recheck(
                path,
                &new_data,
                fixes_applied,
                original,
            ));
        }
    }
    Some(file_result(path, checker, rules, 0))
}

/// Check and display result for all PO files.
pub fn run_check(args: &args::CheckArgs) -> i32 {
    // Rules given on the command line override the ones of any config file:
    // validate them once here, instead of reporting an error for each file.
    if let Err(err) = get_selected_rules(&Config::default().with_args_check(args)) {
        eprintln!("{}: {err}", "Error".red());
        return 2;
    }
    let start = std::time::Instant::now();
    let mut result: Vec<CheckFileResult> = find_po_files(&args.files)
        .par_iter()
        .filter_map(|path| check_file(path, args))
        .collect();
    if result.iter().any(|file| file.rules.files) {
        // The files are found in any order: sort them so that the rules
        // comparing the files report the same diagnostics on each run.
        result.par_sort_unstable_by(|a, b| a.path.cmp(&b.path));
        check_all_files(&mut result);
    }
    let elapsed = start.elapsed();
    display_result(&result, args, &elapsed)
}

/// Run the rules comparing the entries of all the checked files, each rule
/// receiving the files where it is enabled, and add their diagnostics to the
/// files.
fn check_all_files(result: &mut [CheckFileResult]) {
    for rule in get_all_rules().into_iter().filter(|r| r.uses_files()) {
        let indexes: Vec<usize> = result
            .iter()
            .enumerate()
            .filter(|(_, file)| file.rules.enabled.iter().any(|r| r.name() == rule.name()))
            .map(|(idx, _)| idx)
            .collect();
        if indexes.is_empty() {
            continue;
        }
        let files: Vec<&CheckFileResult> = indexes.iter().map(|idx| &result[*idx]).collect();
        let diags = rule.check_files(&files);
        for (idx, diag) in diags {
            result[indexes[idx]].diagnostics.push(diag);
        }
    }
}

/// Check in-memory PO `data` and return the diagnostics found, without reading
/// the file content from disk.
///
/// Unlike [`check_file`], the bytes that are linted are the ones passed in
/// `data`; `path` is used only to label diagnostics and to give disk-dependent
/// opt-in rules (e.g. `compilation`, `spelling-*`) a location to work from. This
/// is the entry point used by the language server, which lints the editor's
/// in-memory (possibly unsaved) buffer rather than the file on disk.
///
/// A rule-selection error (an unknown rule in the configuration) is surfaced as
/// a single `rules-error` diagnostic, so the caller always receives a list.
pub fn check_bytes(data: &[u8], path: &Path, config: Config) -> Vec<Diagnostic> {
    let mut rules = match get_selected_rules(&config) {
        Ok(rules) => rules,
        Err(err) => {
            return vec![Diagnostic::new(
                path,
                "rules-error",
                Severity::Error,
                err.to_string(),
            )];
        }
    };
    // A single buffer is checked: the entries are not compared with other
    // files, so they are not summarized.
    rules.files = false;
    let mut checker = Checker::new(data).with_path(path).with_config(config);
    checker.do_all_checks(&rules);
    checker.diagnostics
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(label: &str) -> tempfile::TempDir {
        tempfile::TempDir::with_prefix(format!("poexam-checker-{label}-")).expect("create temp dir")
    }

    #[test]
    fn test_rewrite_and_recheck_write_error_keeps_first_check() {
        let dir = tmp_dir("write-error");
        let path = dir.path().join("missing-dir").join("fr.po");
        let summary = EntrySummary {
            source: 1,
            translation: 2,
            line: 4,
        };
        let original = CheckFileResult {
            path: path.clone(),
            language: "fr".to_string(),
            summaries: BTreeMap::from([("inconsistent", vec![summary])]),
            ..Default::default()
        };
        let result = rewrite_and_recheck(&path, b"", 3, original);
        assert_eq!(result.fixes_applied, 0);
        assert_eq!(result.language, "fr");
        assert_eq!(result.summaries["inconsistent"], vec![summary]);
        assert_eq!(result.diagnostics.len(), 1);
        assert_eq!(result.diagnostics[0].rule, FIX_WRITE_ERROR);
    }

    fn default_check_args() -> args::CheckArgs {
        args::CheckArgs {
            files: vec![],
            show_settings: false,
            config: None,
            no_config: false,
            fuzzy: false,
            noqa: false,
            obsolete: false,
            exclude: None,
            langs: None,
            select: None,
            ignore: None,
            path_msgfmt: None,
            path_dicts: None,
            path_words: None,
            force_trans_file: None,
            no_trans_file: None,
            spelling_lang_id: None,
            spelling_langs: None,
            short_factor: None,
            long_factor: None,
            severity: vec![],
            punc_ignore_ellipsis: false,
            accelerator: None,
            variable_styles: vec![],
            no_errors: false,
            sort: args::CheckSort::default(),
            rule_stats: false,
            file_stats: false,
            output: args::CheckOutputFormat::default(),
            quiet: true,
            fix: false,
            unsafe_fixes: false,
            width: None,
        }
    }

    /// Minimal valid PO content with a `pt_BR` header and one translated entry.
    const PO_PT_BR: &str = "msgid \"\"
msgstr \"\"
\"Language: pt_BR\\n\"
\"Content-Type: text/plain; charset=UTF-8\\n\"

msgid \"hello\"
msgstr \"olá\"
";

    fn write_po(dir: &Path, name: &str, content: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, content).expect("write po file");
        path
    }

    #[test]
    fn test_new_returns_default_path_and_no_diagnostics() {
        let checker = Checker::new(b"");
        assert_eq!(checker.path, PathBuf::new());
        assert!(checker.diagnostics.is_empty());
        assert!(checker.dict_id.is_none());
        assert!(checker.dict_str.is_none());
    }

    #[test]
    fn test_with_path_sets_path() {
        let checker = Checker::new(b"").with_path(Path::new("foo/bar.po"));
        assert_eq!(checker.path, PathBuf::from("foo/bar.po"));
    }

    #[test]
    fn test_with_config_sets_config() {
        let mut config = Config::default();
        config.check.spelling_lang_id = "fr".to_string();
        let checker = Checker::new(b"").with_config(config);
        assert_eq!(checker.config.check.spelling_lang_id, "fr");
    }

    #[test]
    fn test_unparsed_state_has_default_metadata() {
        let checker = Checker::new(b"");
        assert_eq!(checker.language(), "");
        assert_eq!(checker.language_code(), "");
        assert_eq!(checker.country(), "");
        // No `Content-Type` header parsed yet → encoding defaults to UTF-8.
        assert_eq!(checker.encoding_name(), "UTF-8");
        assert_eq!(checker.nplurals(), 0);
    }

    #[test]
    fn test_language_extracted_from_header_after_parsing() {
        let mut checker = Checker::new(PO_PT_BR.as_bytes());
        // Empty rule set: parser walks all entries, populates header metadata,
        // and produces no diagnostics.
        checker.do_all_checks(&Rules::default());
        assert_eq!(checker.language(), "pt_BR");
        assert_eq!(checker.language_code(), "pt");
        assert_eq!(checker.country(), "BR");
        assert_eq!(checker.encoding_name(), "UTF-8");
        assert!(checker.diagnostics.is_empty());
    }

    #[test]
    fn test_do_all_checks_on_empty_input_does_nothing() {
        let mut checker = Checker::new(b"");
        checker.do_all_checks(&Rules::default());
        assert!(checker.diagnostics.is_empty());
    }

    #[test]
    fn test_check_file_missing_path_returns_read_error() {
        let missing = PathBuf::from("/this/path/should/not/exist/file.po");
        let mut args = default_check_args();
        args.no_config = true;
        let result = check_file(&missing, &args).expect("file is checked");
        assert_eq!(result.path, missing);
        assert_eq!(result.diagnostics.len(), 1);
        assert_eq!(result.diagnostics[0].rule, "read-error");
        assert_eq!(result.diagnostics[0].severity, Severity::Error);
    }

    #[test]
    fn test_check_file_invalid_config_returns_config_error() {
        let tmp = tmp_dir("bad-config");
        let cfg_path = tmp.path().join("poexam.toml");
        std::fs::write(&cfg_path, "this = is = not toml").expect("write bad config");
        let po_path = write_po(tmp.path(), "fr.po", PO_PT_BR);

        let mut args = default_check_args();
        args.config = Some(cfg_path);
        let result = check_file(&po_path, &args).expect("file is checked");
        assert_eq!(result.diagnostics.len(), 1);
        assert_eq!(result.diagnostics[0].rule, "config-error");
        assert_eq!(result.diagnostics[0].severity, Severity::Error);
    }

    #[test]
    fn test_check_file_invalid_rule_selector_returns_rules_error() {
        let tmp = tmp_dir("bad-rule");
        let po_path = write_po(tmp.path(), "fr.po", PO_PT_BR);

        let mut args = default_check_args();
        args.no_config = true;
        args.select = Some("does-not-exist-rule".to_string());
        let result = check_file(&po_path, &args).expect("file is checked");
        assert_eq!(result.diagnostics.len(), 1);
        assert_eq!(result.diagnostics[0].rule, "rules-error");
        assert_eq!(result.diagnostics[0].severity, Severity::Error);
    }

    #[test]
    fn test_check_file_no_config_runs_with_default_rules() {
        let tmp = tmp_dir("no-config");
        let po_path = write_po(tmp.path(), "fr.po", PO_PT_BR);

        let mut args = default_check_args();
        args.no_config = true;
        // Pick a non-default rule that won't fire on a non-fuzzy, non-obsolete entry.
        args.select = Some("fuzzy".to_string());
        let result = check_file(&po_path, &args).expect("file is checked");
        assert_eq!(result.path, po_path);
        assert!(
            result.diagnostics.is_empty(),
            "expected no diagnostics, got {:?}",
            result.diagnostics
        );
    }

    #[test]
    fn test_check_file_uses_args_config_when_provided() {
        // A `--config` path that doesn't exist must surface as a config error
        // (canonicalize fails → raw path passed to Config::new → read fails).
        let tmp = tmp_dir("missing-config");
        let po_path = write_po(tmp.path(), "fr.po", PO_PT_BR);
        let mut args = default_check_args();
        args.config = Some(PathBuf::from("/no/such/poexam.toml"));
        let result = check_file(&po_path, &args).expect("file is checked");
        assert_eq!(result.diagnostics.len(), 1);
        assert_eq!(result.diagnostics[0].rule, "config-error");
    }

    #[test]
    fn test_path_excluded() {
        let path = PathBuf::from("i18n/vendor/fr.po");
        // File name match, at any depth.
        assert!(path_excluded(&path, None, &["fr.po".to_string()]).unwrap());
        assert!(path_excluded(&path, None, &["fr*".to_string()]).unwrap());
        // Whole path match.
        assert!(path_excluded(&path, None, &["i18n/vendor/**".to_string()]).unwrap());
        assert!(path_excluded(&path, None, &["**/vendor/**".to_string()]).unwrap());
        // No match.
        assert!(!path_excluded(&path, None, &["de.po".to_string()]).unwrap());
        assert!(!path_excluded(&path, None, &["po/**".to_string()]).unwrap());
        assert!(!path_excluded(&path, None, &[]).unwrap());
        // Invalid pattern.
        assert!(path_excluded(&path, None, &["ab[cd".to_string()]).is_err());
    }

    #[test]
    fn test_path_excluded_relative_to_base_dir() {
        let tmp = tmp_dir("exclude-base");
        let vendor = tmp.path().join("i18n/vendor");
        std::fs::create_dir_all(&vendor).expect("create dirs");
        let po_path = write_po(&vendor, "fr.po", PO_PT_BR);
        let exclude = ["i18n/vendor/**".to_string()];
        assert!(path_excluded(&po_path, Some(tmp.path()), &exclude).unwrap());
        assert!(!path_excluded(&po_path, Some(&vendor), &exclude).unwrap());
        assert!(!path_excluded(&po_path, None, &exclude).unwrap());
    }

    #[test]
    fn test_check_file_exclude_from_config_relative_to_root() {
        // `exclude` in `<root>/.poexam/poexam.toml` applies from `<root>`,
        // whatever the current directory.
        let tmp = tmp_dir("exclude-config-root");
        let cfg_dir = tmp.path().join(".poexam");
        let vendor = tmp.path().join("ext/vendor");
        std::fs::create_dir_all(&cfg_dir).expect("create config dir");
        std::fs::create_dir_all(&vendor).expect("create vendor dir");
        std::fs::write(
            cfg_dir.join("poexam.toml"),
            "[check]\nexclude = [\"ext/**\"]\n",
        )
        .expect("write config");
        let excluded = write_po(&vendor, "fr.po", PO_PT_BR);
        let checked = write_po(tmp.path(), "fr.po", PO_PT_BR);
        let args = default_check_args();
        assert!(check_file(&excluded, &args).is_none());
        assert!(check_file(&checked, &args).is_some());
    }

    #[test]
    fn test_check_file_exclude_skips_matching_paths() {
        let tmp = tmp_dir("exclude-filter");
        let po_path = write_po(tmp.path(), "pt_BR.po", PO_PT_BR);

        let mut args = default_check_args();
        args.no_config = true;

        // Pattern matching the file name.
        args.exclude = Some("pt_*.po".to_string());
        assert!(check_file(&po_path, &args).is_none());

        // Pattern matching the whole path.
        args.exclude = Some(format!("{}/**", tmp.path().display()));
        assert!(check_file(&po_path, &args).is_none());

        // Non-matching pattern: the file is checked.
        args.exclude = Some("vendor/**".to_string());
        assert!(check_file(&po_path, &args).is_some());

        // Invalid pattern: surfaced as a config error.
        args.exclude = Some("bad[pattern".to_string());
        let result = check_file(&po_path, &args).expect("error result");
        assert_eq!(result.diagnostics.len(), 1);
        assert_eq!(result.diagnostics[0].rule, "config-error");
        assert_eq!(result.diagnostics[0].severity, Severity::Error);
    }

    #[test]
    fn test_check_file_langs_skips_other_languages() {
        let tmp = tmp_dir("langs-filter");
        let po_path = write_po(tmp.path(), "pt_BR.po", PO_PT_BR);

        let mut args = default_check_args();
        args.no_config = true;
        args.langs = Some("fr, pt_BR".to_string());
        assert!(check_file(&po_path, &args).is_some());

        args.langs = Some("fr, de".to_string());
        assert!(check_file(&po_path, &args).is_none());

        // A file without a header has no language: it is skipped too.
        let no_header = write_po(
            tmp.path(),
            "no_header.po",
            "msgid \"hello\"\nmsgstr \"olá\"\n",
        );
        args.langs = Some("pt_BR".to_string());
        assert!(check_file(&no_header, &args).is_none());
        args.langs = None;
        assert!(check_file(&no_header, &args).is_some());
    }

    #[test]
    fn test_run_check_clean_file_returns_zero() {
        let tmp = tmp_dir("run-clean");
        let po_path = write_po(tmp.path(), "fr.po", PO_PT_BR);

        let mut args = default_check_args();
        args.no_config = true;
        args.select = Some("fuzzy".to_string());
        args.files = vec![po_path];
        let code = run_check(&args);
        assert_eq!(code, 0);
    }

    #[test]
    fn test_run_check_invalid_rule_returns_two() {
        let tmp = tmp_dir("run-bad-rule");
        let po_path = write_po(tmp.path(), "fr.po", PO_PT_BR);

        let mut args = default_check_args();
        args.no_config = true;
        args.select = Some("does-not-exist-rule".to_string());
        args.files = vec![po_path.clone()];
        assert_eq!(run_check(&args), 2);

        args.select = None;
        args.ignore = Some("does-not-exist-rule".to_string());
        assert_eq!(run_check(&args), 2);
    }

    /// PO content with one whitespace-end and one whitespace-start issue.
    const PO_WHITESPACE_ISSUES: &str = "msgid \"\"
msgstr \"\"
\"Language: fr\\n\"
\"Content-Type: text/plain; charset=UTF-8\\n\"

msgid \"hello \"
msgstr \"bonjour\"

msgid \" world\"
msgstr \"monde\"
";

    #[test]
    fn test_fix_rewrites_msgstr_blocks_in_place() {
        let tmp = tmp_dir("fix-rewrite");
        let po_path = write_po(tmp.path(), "fr.po", PO_WHITESPACE_ISSUES);

        let mut args = default_check_args();
        args.no_config = true;
        args.select = Some("whitespace-start,whitespace-end".to_string());
        args.fix = true;
        let result = check_file(&po_path, &args).expect("file is checked");

        // Re-checking the rewritten file must report zero whitespace diagnostics.
        let whitespace_diags = result
            .diagnostics
            .iter()
            .filter(|d| d.rule == "whitespace-start" || d.rule == "whitespace-end")
            .count();
        assert_eq!(
            whitespace_diags, 0,
            "expected no whitespace diagnostics after --fix, got {:?}",
            result.diagnostics
        );

        // The file on disk should now contain the mirrored whitespace.
        let fixed = std::fs::read_to_string(&po_path).expect("read fixed file");
        assert!(fixed.contains("msgstr \"bonjour \""));
        assert!(fixed.contains("msgstr \" monde\""));
    }

    #[test]
    fn test_fix_wrapping() {
        let tmp = tmp_dir("fix-wrapping");
        let po_path = write_po(
            tmp.path(),
            "fr.po",
            "msgid \"\"\nmsgstr \"Content-Type: text/plain; charset=UTF-8\\n\"\n\n\
             msgid \"Hello\"\nmsgstr \"\"\n\"Bonjour \"\n\n\
             msgid \"Test\"\nmsgstr \"\"\n\"Test\"\n\n\
             #, no-wrap\nmsgid \"Test \"\nmsgstr \"word word word word word word word word word \
             word word word word word word\"\n",
        );
        let mut args = default_check_args();
        args.no_config = true;
        args.select = Some("wrapping,whitespace-end".to_string());
        args.fix = true;
        let result = check_file(&po_path, &args).expect("file is checked");
        assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
        let fixed = std::fs::read_to_string(&po_path).expect("read fixed file");
        // Both fixes on the same msgstr: whitespace removed and rewrapped.
        assert!(fixed.contains("msgid \"Hello\"\nmsgstr \"Bonjour\"\n"));
        assert!(fixed.contains("msgid \"Test\"\nmsgstr \"Test\"\n"));
        // The no-wrap entry is not wrapped by the whitespace fix.
        assert!(fixed.contains(
            "msgstr \"word word word word word word word word word word word word word word word \"\n"
        ));
    }

    #[test]
    fn test_fix_keeps_undecoded_escapes() {
        let tmp = tmp_dir("fix-undecoded-escapes");
        let content = "msgid \"\"\nmsgstr \"Content-Type: text/plain; charset=UTF-8\\n\"\n\n\
                       msgid \"Hello\"\nmsgstr \"\"\n\"Bon\\377jour \"\n\n\
                       msgid \"World\"\nmsgstr \"\"\n\"Mon\\qde \"\n";
        let po_path = write_po(tmp.path(), "fr.po", content);
        let mut args = default_check_args();
        args.no_config = true;
        args.select = Some("wrapping,whitespace-end".to_string());
        args.fix = true;
        let _ = check_file(&po_path, &args).expect("file is checked");
        // The byte not valid in UTF-8 and the invalid escape sequence can not
        // be written back: no fix.
        let fixed = std::fs::read_to_string(&po_path).expect("read fixed file");
        assert_eq!(fixed, content);
    }

    #[test]
    fn test_fix_encoding() {
        let tmp = tmp_dir("fix-encoding");
        let content = "msgid \"\"\nmsgstr \"Content-Type: text/plain; charset=ISO-8859-1\\n\"\n\n\
                       msgid \"Coffee\"\nmsgstr \"Café \"\n";
        let po_path = tmp.path().join("fr.po");
        std::fs::write(&po_path, encoding_rs::WINDOWS_1252.encode(content).0).expect("write");
        let mut args = default_check_args();
        args.no_config = true;
        args.select = Some("whitespace-end".to_string());
        args.fix = true;
        let result = check_file(&po_path, &args).expect("file is checked");
        assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
        // The fixed message is encoded in ISO-8859-1.
        let fixed = std::fs::read(&po_path).expect("read fixed file");
        let expected = content.replace("\"Café \"", "\"Café\"");
        assert_eq!(
            fixed,
            encoding_rs::WINDOWS_1252.encode(&expected).0.as_ref()
        );
    }

    #[test]
    fn test_encode_block() {
        let block = "msgstr \"Café\"\n".as_bytes().to_vec();
        assert_eq!(
            encode_block(block.clone(), encoding_rs::UTF_8),
            Some(block.clone())
        );
        assert_eq!(
            encode_block(block, encoding_rs::WINDOWS_1252),
            Some(b"msgstr \"Caf\xe9\"\n".to_vec())
        );
        // A char which can not be encoded.
        let block = "msgstr \"Ω\"\n".as_bytes().to_vec();
        assert_eq!(encode_block(block.clone(), encoding_rs::WINDOWS_1252), None);
        // An encoding not compatible with ASCII.
        assert_eq!(encode_block(block, encoding_rs::UTF_16LE), None);
    }

    #[test]
    fn test_fix_is_noop_when_no_fixable_diagnostics() {
        let tmp = tmp_dir("fix-noop");
        let po_path = write_po(tmp.path(), "fr.po", PO_PT_BR);
        let original = std::fs::read(&po_path).expect("read original");

        let mut args = default_check_args();
        args.no_config = true;
        args.select = Some("whitespace-start,whitespace-end".to_string());
        args.fix = true;
        let _ = check_file(&po_path, &args).expect("file is checked");

        let after = std::fs::read(&po_path).expect("read after");
        assert_eq!(
            after, original,
            "file must be byte-identical when there is nothing to fix"
        );
    }

    /// PO content carrying one safe fix (a leading-whitespace mismatch, fixed by
    /// `whitespace-start`) and one unsafe fix (a differing function name, fixed
    /// by `functions` via positional replacement).
    const PO_SAFE_AND_UNSAFE_FIXES: &str = "msgid \"\"
msgstr \"\"
\"Content-Type: text/plain; charset=UTF-8\\n\"

msgid \" hello\"
msgstr \"bonjour\"

msgid \"Call foo()\"
msgstr \"Appelez bar()\"
";

    #[test]
    fn test_fix_applies_only_safe_fixes_without_unsafe_flag() {
        let tmp = tmp_dir("fix-safe-only");
        let po_path = write_po(tmp.path(), "fr.po", PO_SAFE_AND_UNSAFE_FIXES);

        let mut args = default_check_args();
        args.no_config = true;
        args.select = Some("whitespace-start,functions".to_string());
        args.fix = true;
        let result = check_file(&po_path, &args).expect("file is checked");

        let fixed = std::fs::read_to_string(&po_path).expect("read fixed file");
        // Safe fix applied: the leading space is mirrored into the translation.
        assert!(fixed.contains("msgstr \" bonjour\""));
        // Unsafe fix NOT applied: the function name is left untouched.
        assert!(fixed.contains("msgstr \"Appelez bar()\""));
        // ... and its diagnostic still remains after the fix pass.
        assert!(
            result.diagnostics.iter().any(|d| d.rule == "functions"),
            "unsafe functions fix must not be applied without --unsafe-fixes"
        );
    }

    #[test]
    fn test_fix_applies_unsafe_fixes_with_unsafe_flag() {
        let tmp = tmp_dir("fix-unsafe");
        let po_path = write_po(tmp.path(), "fr.po", PO_SAFE_AND_UNSAFE_FIXES);

        let mut args = default_check_args();
        args.no_config = true;
        args.select = Some("whitespace-start,functions".to_string());
        args.fix = true;
        args.unsafe_fixes = true;
        let result = check_file(&po_path, &args).expect("file is checked");

        let fixed = std::fs::read_to_string(&po_path).expect("read fixed file");
        // Both the safe and the unsafe fix are applied.
        assert!(fixed.contains("msgstr \" bonjour\""));
        assert!(fixed.contains("msgstr \"Appelez foo()\""));
        // No functions diagnostic remains once the unsafe fix ran.
        assert!(
            !result.diagnostics.iter().any(|d| d.rule == "functions"),
            "functions fix should be applied with --unsafe-fixes"
        );
    }

    /// PO content with stray Unicode control characters in two translations:
    /// a ZERO WIDTH SPACE inside "Save" and a SOFT HYPHEN inside "installation".
    const PO_UNICODE_CTRL_ISSUES: &str = "msgid \"\"
msgstr \"\"
\"Language: fr\\n\"
\"Content-Type: text/plain; charset=UTF-8\\n\"

msgid \"Save\"
msgstr \"Sa\u{200B}ve\"

msgid \"installation\"
msgstr \"instal\u{00AD}lation\"
";

    /// PO content with inconsistent leading and trailing punctuation between
    /// source and translation: msgid uses `;` and `.`, msgstr uses `,` and `!!!`.
    const PO_PUNC_ISSUES: &str = "msgid \"\"
msgstr \"\"
\"Language: fr\\n\"
\"Content-Type: text/plain; charset=UTF-8\\n\"

msgid \";hello\"
msgstr \",bonjour\"

msgid \"tested.\"
msgstr \"testé!!!\"
";

    /// PO content with one live entry and one obsolete entry that has a
    /// translator comment on top.
    const PO_OBSOLETE_ISSUES: &str = "msgid \"\"
msgstr \"\"
\"Language: fr\\n\"
\"Content-Type: text/plain; charset=UTF-8\\n\"

msgid \"hello\"
msgstr \"bonjour\"

# old translator note
#~ msgid \"goodbye\"
#~ msgstr \"au revoir\"
";

    #[test]
    fn test_fix_deletes_obsolete_entries_including_comments() {
        let tmp = tmp_dir("fix-obsolete");
        let po_path = write_po(tmp.path(), "fr.po", PO_OBSOLETE_ISSUES);

        let mut args = default_check_args();
        args.no_config = true;
        args.select = Some("obsolete".to_string());
        args.obsolete = true;
        args.fix = true;
        let result = check_file(&po_path, &args).expect("file is checked");

        let remaining = result
            .diagnostics
            .iter()
            .filter(|d| d.rule == "obsolete")
            .count();
        assert_eq!(
            remaining, 0,
            "expected no obsolete diagnostics after --fix, got {:?}",
            result.diagnostics
        );

        let fixed = std::fs::read_to_string(&po_path).expect("read fixed file");
        // Live entry preserved.
        assert!(fixed.contains("msgid \"hello\""));
        assert!(fixed.contains("msgstr \"bonjour\""));
        // Obsolete entry and its preceding comment removed.
        assert!(!fixed.contains("goodbye"));
        assert!(!fixed.contains("au revoir"));
        assert!(!fixed.contains("old translator note"));
        assert!(!fixed.contains("#~"));
    }

    /// PO content with consecutive repeated words ("un un" and "et et") in
    /// the same translation.
    const PO_DOUBLE_WORDS_ISSUES: &str = "msgid \"\"
msgstr \"\"
\"Language: fr\\n\"
\"Content-Type: text/plain; charset=UTF-8\\n\"

msgid \"test\"
msgstr \"ceci est un un test et et\"
";

    #[test]
    fn test_fix_removes_consecutive_repeated_words() {
        let tmp = tmp_dir("fix-double-words");
        let po_path = write_po(tmp.path(), "fr.po", PO_DOUBLE_WORDS_ISSUES);

        let mut args = default_check_args();
        args.no_config = true;
        args.select = Some("double-words".to_string());
        args.fix = true;
        // The double-words fix is unsafe (a few constructions legitimately repeat
        // a word), so it is applied only with --unsafe-fixes.
        args.unsafe_fixes = true;
        let result = check_file(&po_path, &args).expect("file is checked");

        let remaining = result
            .diagnostics
            .iter()
            .filter(|d| d.rule == "double-words")
            .count();
        assert_eq!(
            remaining, 0,
            "expected no double-words diagnostics after --fix, got {:?}",
            result.diagnostics
        );

        let fixed = std::fs::read_to_string(&po_path).expect("read fixed file");
        assert!(fixed.contains("\"ceci est un test et\""));
        assert!(!fixed.contains("un un"));
        assert!(!fixed.contains("et et"));
    }

    /// PO content with a header missing both `Content-Type` and
    /// `Content-Transfer-Encoding`. Other required fields are present so the
    /// fix exercises only the auto-fixable subset.
    const PO_HEADER_MISSING_CONTENT_TYPE: &str = "msgid \"\"
msgstr \"\"
\"Project-Id-Version: poexam\\n\"
\"Last-Translator: Sébastien Helleu <flashcode@flashtux.org>\\n\"
\"Language-Team: French <translators-fr@example.com>\\n\"
\"Language: fr\\n\"
\"Report-Msgid-Bugs-To: flashcode@flashtux.org\\n\"
\"POT-Creation-Date: 2026-02-01 18:12:08+0100\\n\"
\"PO-Revision-Date: 2026-02-01 18:12:08+0100\\n\"

msgid \"hello\"
msgstr \"bonjour\"
";

    #[test]
    fn test_fix_appends_default_content_type_and_transfer_encoding_to_header() {
        let tmp = tmp_dir("fix-header");
        let po_path = write_po(tmp.path(), "fr.po", PO_HEADER_MISSING_CONTENT_TYPE);

        let mut args = default_check_args();
        args.no_config = true;
        args.select = Some("header".to_string());
        args.fix = true;
        let result = check_file(&po_path, &args).expect("file is checked");

        // Both fixable header diagnostics should be gone after --fix.
        let remaining = result
            .diagnostics
            .iter()
            .filter(|d| {
                d.message.contains("'Content-Type'")
                    || d.message.contains("'Content-Transfer-Encoding'")
            })
            .count();
        assert_eq!(
            remaining, 0,
            "expected no Content-Type/Content-Transfer-Encoding diagnostics after --fix, \
             got {:?}",
            result.diagnostics
        );

        // The rewritten file must include both new header fields.
        let fixed = std::fs::read_to_string(&po_path).expect("read fixed file");
        assert!(fixed.contains("Content-Type: text/plain; charset=UTF-8"));
        assert!(fixed.contains("Content-Transfer-Encoding: 8bit"));
    }

    /// PO content with French-typography violations the punc-space-str rule
    /// flags: regular space before `:` and `!`, missing space before `%`,
    /// regular spaces around `« »`.
    const PO_PUNC_SPACE_ISSUES: &str = "msgid \"\"
msgstr \"\"
\"Language: fr\\n\"
\"Content-Type: text/plain; charset=UTF-8\\n\"

msgid \"completion: 42%, this is a test!\"
msgstr \"achèvement : 42%, ceci est un test !\"

msgid \"French quotes: test\"
msgstr \"Guillemets : « test »\"
";

    #[test]
    fn test_fix_inserts_non_breaking_spaces_in_french_translation() {
        let tmp = tmp_dir("fix-punc-space");
        let po_path = write_po(tmp.path(), "fr.po", PO_PUNC_SPACE_ISSUES);

        let mut args = default_check_args();
        args.no_config = true;
        args.select = Some("punc-space-str".to_string());
        args.fix = true;
        let result = check_file(&po_path, &args).expect("file is checked");

        let remaining = result
            .diagnostics
            .iter()
            .filter(|d| d.rule == "punc-space-str")
            .count();
        assert_eq!(
            remaining, 0,
            "expected no punc-space-str diagnostics after --fix, got {:?}",
            result.diagnostics
        );

        let fixed = std::fs::read_to_string(&po_path).expect("read fixed file");
        // Regular space before `:` and `!` replaced with NBSP.
        assert!(fixed.contains("achèvement\u{00A0}:"));
        assert!(fixed.contains("test\u{00A0}!"));
        // NBSP inserted between digit and `%`.
        assert!(fixed.contains("42\u{00A0}%"));
        // Regular spaces around `« »` replaced with NBSPs.
        assert!(fixed.contains("«\u{00A0}test\u{00A0}»"));
    }

    #[test]
    fn test_fix_replaces_inconsistent_punctuation() {
        let tmp = tmp_dir("fix-punc");
        let po_path = write_po(tmp.path(), "fr.po", PO_PUNC_ISSUES);

        let mut args = default_check_args();
        args.no_config = true;
        args.select = Some("punc-start,punc-end".to_string());
        args.fix = true;
        let result = check_file(&po_path, &args).expect("file is checked");

        // Re-checking the rewritten file must report zero punc diagnostics.
        let remaining = result
            .diagnostics
            .iter()
            .filter(|d| d.rule == "punc-start" || d.rule == "punc-end")
            .count();
        assert_eq!(
            remaining, 0,
            "expected no punc diagnostics after --fix, got {:?}",
            result.diagnostics
        );

        // The file on disk should now contain the mirrored punctuation.
        let fixed = std::fs::read_to_string(&po_path).expect("read fixed file");
        assert!(fixed.contains("msgstr \";bonjour\""));
        assert!(fixed.contains("msgstr \"testé.\""));
    }

    #[test]
    fn test_fix_removes_stray_unicode_control_chars() {
        let tmp = tmp_dir("fix-unicode-ctrl");
        let po_path = write_po(tmp.path(), "fr.po", PO_UNICODE_CTRL_ISSUES);

        let mut args = default_check_args();
        args.no_config = true;
        args.select = Some("unicode-ctrl".to_string());
        args.fix = true;
        let result = check_file(&po_path, &args).expect("file is checked");

        // Both stray chars were fixable, so re-check reports no unicode-ctrl diagnostics.
        let remaining = result
            .diagnostics
            .iter()
            .filter(|d| d.rule == "unicode-ctrl")
            .count();
        assert_eq!(
            remaining, 0,
            "expected no unicode-ctrl diagnostics after --fix, got {:?}",
            result.diagnostics
        );

        // The rewritten file must contain the cleaned msgstrs.
        let fixed = std::fs::read_to_string(&po_path).expect("read fixed file");
        assert!(fixed.contains("msgstr \"Save\""));
        assert!(fixed.contains("msgstr \"installation\""));
        // And must not contain the stray characters anywhere.
        assert!(!fixed.contains('\u{200B}'));
        assert!(!fixed.contains('\u{00AD}'));
    }

    /// Build a default config restricted to the given selected rules.
    fn config_with_select(select: &[&str]) -> Config {
        let mut config = Config::default();
        config.check.select = select.iter().map(|s| (*s).to_string()).collect();
        config
    }

    #[test]
    fn test_check_bytes_reports_whitespace_issues() {
        let config = config_with_select(&["whitespace-start", "whitespace-end"]);
        let diags = check_bytes(PO_WHITESPACE_ISSUES.as_bytes(), Path::new("fr.po"), config);
        assert!(diags.iter().any(|d| d.rule == "whitespace-end"));
        assert!(diags.iter().any(|d| d.rule == "whitespace-start"));
    }

    #[test]
    fn test_check_bytes_lints_buffer_not_disk() {
        // A path that does not exist on disk: `check_bytes` must still lint the
        // in-memory bytes — it never opens the file.
        let missing = Path::new("/this/path/does/not/exist/fr.po");
        let config = config_with_select(&["whitespace-end"]);
        let diags = check_bytes(PO_WHITESPACE_ISSUES.as_bytes(), missing, config);
        assert!(diags.iter().any(|d| d.rule == "whitespace-end"));
    }

    #[test]
    fn test_check_bytes_clean_file_has_no_diagnostics() {
        // Selecting a rule that does not fire on a clean, non-fuzzy file yields nothing.
        let config = config_with_select(&["fuzzy"]);
        let diags = check_bytes(PO_PT_BR.as_bytes(), Path::new("fr.po"), config);
        assert!(diags.is_empty(), "expected no diagnostics, got {diags:?}");
    }

    #[test]
    fn test_check_bytes_noqa() {
        let content = "msgid \"\"\nmsgstr \"Language: fr\\n\"\n\n\
                       #, noqa\nmsgid \"a \"\nmsgstr \"b\"\n\n\
                       # noqa:whitespace-end\nmsgid \"c \"\nmsgstr \"d\"\n\n\
                       #, noqa:whitespace-end\nmsgid \"e \"\nmsgstr \"f\"\n";
        let count = |config: Config| {
            check_bytes(content.as_bytes(), Path::new("fr.po"), config)
                .iter()
                .filter(|d| d.rule == "whitespace-end")
                .count()
        };
        // Entries marked as "noqa" are not checked by default.
        assert_eq!(count(config_with_select(&["whitespace-end"])), 0);
        // The rule "noqa" does not check them either.
        assert_eq!(count(config_with_select(&["whitespace-end", "noqa"])), 0);
        // With option `--noqa`, they are checked.
        let mut config = config_with_select(&["whitespace-end"]);
        config.check.noqa = true;
        assert_eq!(count(config), 3);
    }

    #[test]
    fn test_check_bytes_noqa_header() {
        let content = "#, noqa:header\nmsgid \"\"\nmsgstr \"\"\n";
        let count = |config: Config| {
            check_bytes(content.as_bytes(), Path::new("fr.po"), config)
                .iter()
                .filter(|d| d.rule == "header")
                .count()
        };
        assert_eq!(count(config_with_select(&["header"])), 0);
        let mut config = config_with_select(&["header"]);
        config.check.noqa = true;
        assert!(count(config) > 0);
    }

    #[test]
    fn test_check_bytes_invalid_rule_returns_rules_error() {
        let config = config_with_select(&["does-not-exist-rule"]);
        let diags = check_bytes(PO_PT_BR.as_bytes(), Path::new("fr.po"), config);
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].rule, "rules-error");
        assert_eq!(diags[0].severity, Severity::Error);
    }
}
