// SPDX-FileCopyrightText: 2026 Sébastien Helleu <flashcode@flashtux.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Load rules and execute the `rules` command.

use std::collections::HashSet;

use crate::{
    args,
    checker::{CheckFileResult, Checker},
    config::Config,
    diagnostic::{Diagnostic, Severity},
    po::{
        entry::{CommentKinds, Entry},
        message::Message,
    },
    rules::{
        accelerators, acronyms, apostrophes, blank, brackets, caps_start, changed, compendium,
        compilation, double_quotes, double_spaces, double_words, emails, encoding, escapes,
        force_trans, format_flag, formats, functions, fuzzy, header, html_tags, inconsistent,
        lang_path, long, markdown, max_length, multiple_capitals, newlines, no_trans, noqa,
        numbers, obsolete, options, paths, pipes, plural_forms, plurals, previous_msgid, punc,
        punc_space, reused_translation, short, spelling, tabs, todo_comments, unchanged,
        unicode_ctrl, unpluralised, untranslated, urls, variables, whitespace, wrapping,
    },
    table::render_table,
};

pub type Rule = Box<dyn RuleChecker + Send + Sync>;

/// Summary of an entry, kept for the rules comparing the entries of all the
/// checked files (see [`RuleChecker::uses_files`]): hashes instead of texts,
/// to keep the memory used low.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EntrySummary {
    /// Hash of the source (context, `msgid` and `msgid_plural`).
    pub source: u64,
    /// Hash of the translation (all the `msgstr`).
    pub translation: u64,
    /// Line number of the `msgid`, to find the entry again.
    pub line: u32,
}

const SPECIAL_RULES: [&str; 4] = ["all", "checks", "default", "spelling"];

#[derive(Default)]
#[allow(clippy::struct_excessive_bools)]
pub struct Rules {
    pub enabled: Vec<Rule>,
    pub fuzzy_rule: bool,
    pub noqa_rule: bool,
    pub obsolete_rule: bool,
    pub untranslated_rule: bool,
    pub spelling_ctxt_rule: bool,
    pub spelling_extracted_rule: bool,
    pub spelling_id_rule: bool,
    pub spelling_str_rule: bool,
    pub force_trans_rule: bool,
    pub no_trans_rule: bool,
    pub comments: CommentKinds,
    /// At least one enabled rule checks all the entries of the file at once
    /// (see [`RuleChecker::uses_entries`]).
    pub entries: bool,
    /// At least one enabled rule checks all the entries, including the ones
    /// filtered out for the other rules (see
    /// [`RuleChecker::checks_all_entries`]).
    pub all_entries: bool,
    /// At least one enabled rule compares the entries of all the checked
    /// files (see [`RuleChecker::uses_files`]).
    pub files: bool,
}

impl std::fmt::Display for Rule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.name(), self.description())
    }
}

impl Rules {
    pub fn new(rules: Vec<Rule>) -> Self {
        let fuzzy_rule = rules.iter().any(|r| r.name() == "fuzzy");
        let noqa_rule = rules.iter().any(|r| r.name() == "noqa");
        let obsolete_rule = rules.iter().any(|r| r.name() == "obsolete");
        let untranslated_rule = rules.iter().any(|r| r.name() == "untranslated");
        let spelling_ctxt_rule = rules.iter().any(|r| r.name() == "spelling-ctxt");
        let spelling_extracted_rule = rules.iter().any(|r| r.name() == "spelling-extracted");
        let spelling_id_rule = rules.iter().any(|r| r.name() == "spelling-id");
        let spelling_str_rule = rules.iter().any(|r| r.name() == "spelling-str");
        let force_trans_rule = rules.iter().any(|r| r.name() == "force-trans");
        let no_trans_rule = rules.iter().any(|r| r.name() == "no-trans");
        let comments = rules.iter().fold(CommentKinds::NONE, |kinds, r| {
            kinds.union(r.uses_comments())
        });
        let entries = rules.iter().any(|r| r.uses_entries());
        let all_entries = rules.iter().any(|r| r.checks_all_entries());
        let files = rules.iter().any(|r| r.uses_files());
        Self {
            enabled: rules,
            fuzzy_rule,
            noqa_rule,
            obsolete_rule,
            untranslated_rule,
            spelling_ctxt_rule,
            spelling_extracted_rule,
            spelling_id_rule,
            spelling_str_rule,
            force_trans_rule,
            no_trans_rule,
            comments,
            entries,
            all_entries,
            files,
        }
    }
}

/// Trait for rules to check PO files. Each rule can check files, entries, contexts and messages and report diagnostics.
///
/// The check methods have default implementations that do nothing, so a rule can implement only the methods it needs.
pub trait RuleChecker {
    /// Get the name of the rule, used to select it with command line parameters.
    fn name(&self) -> &'static str;

    /// Get a short description of what the rule checks.
    fn description(&self) -> &'static str;

    /// Whether the rule is enabled by default (when no `--select` parameter is provided).
    fn is_default(&self) -> bool;

    /// Whether the rule is a check (as opposed to a special rule like "fuzzy" or "noqa").
    fn is_check(&self) -> bool;

    /// Kinds of comments of entries used by the rule (translator comments, extracted
    /// comments and source references).
    ///
    /// Each kind of comment is parsed only if at least one enabled rule uses it.
    fn uses_comments(&self) -> CommentKinds {
        CommentKinds::NONE
    }

    /// Whether the rule checks all the entries of the file at once, with
    /// [`check_entries`](RuleChecker::check_entries).
    ///
    /// The entries are kept in memory only if at least one enabled rule uses
    /// them.
    fn uses_entries(&self) -> bool {
        false
    }

    /// Whether [`check_entry`](RuleChecker::check_entry) is called for all the
    /// entries, including the ones filtered out for the other rules
    /// (untranslated, fuzzy and obsolete entries, according to the options),
    /// e.g. for a rule checking the format of the file. The entries with a
    /// `noqa` flag for the rule are still skipped. For these filtered entries,
    /// only [`check_entry`](RuleChecker::check_entry) is called.
    fn checks_all_entries(&self) -> bool {
        false
    }

    /// Whether the rule compares the entries of all the checked files, with
    /// [`summarize_entry`](RuleChecker::summarize_entry) and
    /// [`check_files`](RuleChecker::check_files).
    ///
    /// Only a summary of each entry is kept in memory (hashes), not the
    /// entries, so that large trees of PO files can be compared.
    fn uses_files(&self) -> bool {
        false
    }

    /// Return the summary of an entry, kept for
    /// [`check_files`](RuleChecker::check_files), or `None` to ignore the
    /// entry, if [`uses_files`](RuleChecker::uses_files) returns `true`.
    ///
    /// The entries are the ones checked by the other check methods (filtered
    /// according to the fuzzy, obsolete and untranslated states), except the
    /// ones with a `noqa` flag for this rule. The header is not included.
    fn summarize_entry(&self, _entry: &Entry) -> Option<EntrySummary> {
        None
    }

    /// Compare the entries of all the checked files, called once after all
    /// the files are checked, if [`uses_files`](RuleChecker::uses_files)
    /// returns `true`, with the files where the rule is enabled.
    ///
    /// Return the diagnostics with the index of their file in `files`.
    fn check_files(&self, _files: &[&CheckFileResult]) -> Vec<(usize, Diagnostic)> {
        vec![]
    }

    /// Check a file for diagnostics.
    fn check_file(&self, _checker: &Checker) -> Vec<Diagnostic> {
        vec![]
    }

    /// Check all the entries of the file for diagnostics, called after all
    /// the other checks, if [`uses_entries`](RuleChecker::uses_entries)
    /// returns `true`.
    ///
    /// The entries are the ones checked by the other check methods (filtered
    /// according to the fuzzy, obsolete and untranslated states), except the
    /// ones with a `noqa` flag for this rule. The header is not included.
    fn check_entries(&self, _checker: &Checker, _entries: &[&Entry]) -> Vec<Diagnostic> {
        vec![]
    }

    /// Check the PO file header for diagnostics.
    fn check_header(
        &self,
        _checker: &Checker,
        _entry: &Entry,
        _msgstr: &Message,
    ) -> Vec<Diagnostic> {
        vec![]
    }

    /// Check an entry for diagnostics.
    fn check_entry(&self, _checker: &Checker, _entry: &Entry) -> Vec<Diagnostic> {
        vec![]
    }

    /// Check a context for diagnostics.
    fn check_ctxt(&self, _checker: &Checker, _entry: &Entry, _ctxt: &Message) -> Vec<Diagnostic> {
        vec![]
    }

    /// Check a message for diagnostics.
    fn check_msg(
        &self,
        _checker: &Checker,
        _entry: &Entry,
        _msgid: &Message,
        _msgstr: &Message,
    ) -> Vec<Diagnostic> {
        vec![]
    }

    /// Create a diagnostic for the rule with the given severity.
    ///
    /// Returns `None` if the configured `severity` filter excludes this severity, so rules can
    /// emit diagnostics of varying severities and the filter is applied at construction time.
    fn new_diag(
        &self,
        checker: &Checker,
        severity: Severity,
        message: impl Into<std::borrow::Cow<'static, str>>,
    ) -> Option<Diagnostic>
    where
        Self: Sized,
    {
        if !checker.is_severity_enabled(severity) {
            return None;
        }
        Some(Diagnostic::new(
            &checker.path,
            self.name(),
            severity,
            message,
        ))
    }

    /// Create a diagnostic for the rule in a checked file, for the rules
    /// comparing the entries of all the files (see [`Self::check_files`]).
    ///
    /// Returns `None` if the `severity` filter configured for the file excludes
    /// this severity, like [`Self::new_diag`].
    fn new_file_diag(
        &self,
        file: &CheckFileResult,
        severity: Severity,
        message: impl Into<std::borrow::Cow<'static, str>>,
    ) -> Option<Diagnostic>
    where
        Self: Sized,
    {
        if !file.config.check.severity_enabled(severity) {
            return None;
        }
        Some(Diagnostic::new(&file.path, self.name(), severity, message))
    }
}

/// Get all available rules.
pub fn get_all_rules() -> Vec<Rule> {
    vec![
        Box::new(accelerators::AcceleratorsRule {}),
        Box::new(acronyms::AcronymsRule {}),
        Box::new(apostrophes::ApostrophesRule {}),
        Box::new(blank::BlankRule {}),
        Box::new(brackets::BracketsRule {}),
        Box::new(caps_start::CapsStartRule {}),
        Box::new(changed::ChangedRule {}),
        Box::new(compendium::CompendiumRule {}),
        Box::new(compilation::CompilationRule {}),
        Box::new(double_quotes::DoubleQuotesRule {}),
        Box::new(double_spaces::DoubleSpacesRule {}),
        Box::new(double_words::DoubleWordsRule {}),
        Box::new(emails::EmailsRule {}),
        Box::new(encoding::EncodingRule {}),
        Box::new(escapes::EscapesRule {}),
        Box::new(force_trans::ForceTransRule {}),
        Box::new(format_flag::FormatFlagRule {}),
        Box::new(formats::FormatsRule {}),
        Box::new(functions::FunctionsRule {}),
        Box::new(fuzzy::FuzzyRule {}),
        Box::new(header::HeaderRule {}),
        Box::new(html_tags::HtmlTagsRule {}),
        Box::new(inconsistent::InconsistentRule {}),
        Box::new(lang_path::LangPathRule {}),
        Box::new(long::LongRule {}),
        Box::new(markdown::MarkdownRule {}),
        Box::new(max_length::MaxLengthRule {}),
        Box::new(multiple_capitals::MultipleCapitalsRule {}),
        Box::new(newlines::NewlinesRule {}),
        Box::new(no_trans::NoTransRule {}),
        Box::new(noqa::NoqaRule {}),
        Box::new(numbers::NumbersRule {}),
        Box::new(obsolete::ObsoleteRule {}),
        Box::new(options::OptionsRule {}),
        Box::new(paths::PathsRule {}),
        Box::new(pipes::PipesRule {}),
        Box::new(plural_forms::PluralFormsRule {}),
        Box::new(plurals::PluralsRule {}),
        Box::new(plurals::PluralsEmptyRule {}),
        Box::new(plurals::PluralsSameRule {}),
        Box::new(previous_msgid::PreviousMsgidRule {}),
        Box::new(punc::PuncStartRule {}),
        Box::new(punc::PuncEndRule {}),
        Box::new(punc::PuncRepeatedRule {}),
        Box::new(punc_space::PuncSpaceIdRule {}),
        Box::new(punc_space::PuncSpaceStrRule {}),
        Box::new(reused_translation::ReusedTranslationRule {}),
        Box::new(short::ShortRule {}),
        Box::new(spelling::SpellingCtxtRule {}),
        Box::new(spelling::SpellingExtractedRule {}),
        Box::new(spelling::SpellingIdRule {}),
        Box::new(spelling::SpellingStrRule {}),
        Box::new(tabs::TabsRule {}),
        Box::new(todo_comments::TodoCommentsRule {}),
        Box::new(unchanged::UnchangedRule {}),
        Box::new(unicode_ctrl::UnicodeCtrlRule {}),
        Box::new(unpluralised::UnpluralisedRule {}),
        Box::new(untranslated::UntranslatedRule {}),
        Box::new(urls::UrlsRule {}),
        Box::new(variables::VariablesRule {}),
        Box::new(whitespace::WhitespaceEndRule {}),
        Box::new(whitespace::WhitespaceLineEndRule {}),
        Box::new(whitespace::WhitespaceLineStartRule {}),
        Box::new(whitespace::WhitespaceStartRule {}),
        Box::new(wrapping::WrappingRule {}),
    ]
}

/// Get unknown rule names from a list of names compared to all available rules.
fn get_unknown_rules<'a>(
    names: &'a [String],
    all_rules_names: &HashSet<&'static str>,
) -> Vec<&'a str> {
    let selected_rules_names = names
        .iter()
        .map(std::convert::AsRef::as_ref)
        .collect::<HashSet<_>>();
    let mut unknown_rules_names: HashSet<&str> = selected_rules_names
        .difference(all_rules_names)
        .copied()
        .collect();
    // Some special rules like "all" and "checks" are always known, we just ignore them.
    for name in SPECIAL_RULES {
        unknown_rules_names.remove(name);
    }
    if unknown_rules_names.is_empty() {
        return vec![];
    }
    let mut unknown = unknown_rules_names.iter().copied().collect::<Vec<_>>();
    unknown.sort_unstable();
    unknown
}

/// Get the selected rules based on command line parameters `--select` and `--ignore`.
///
/// If `--select` is provided, only the specified rules are included.
/// If `--select` is not provided, all default rules are included.
/// Then, any rules specified in `--ignore` are removed from the selection.
pub fn get_selected_rules(config: &Config) -> Result<Rules, Box<dyn std::error::Error>> {
    let mut all_rules: Vec<Rule> = get_all_rules();
    let all_rules_names: HashSet<&'static str> = all_rules.iter().map(|r| r.name()).collect();
    let mut selected_rules: Vec<Rule> = Vec::new();

    let unknown_rules_names = get_unknown_rules(&config.check.select, &all_rules_names);
    if !unknown_rules_names.is_empty() {
        return Err(format!("unknown selected rules: {}", unknown_rules_names.join(", ")).into());
    }
    for name in &config.check.select {
        if name == "all" {
            selected_rules.extend(all_rules.extract_if(.., |_| true));
        } else if name == "checks" {
            selected_rules.extend(all_rules.extract_if(.., |rule| rule.is_check()));
        } else if name == "default" {
            selected_rules.extend(all_rules.extract_if(.., |rule| rule.is_default()));
        } else if name == "spelling" {
            selected_rules
                .extend(all_rules.extract_if(.., |rule| rule.name().starts_with("spelling-")));
        } else {
            selected_rules.extend(all_rules.extract_if(.., |rule| rule.name() == name));
        }
    }

    // Remove the ignored rules.
    let unknown_rules_names = get_unknown_rules(&config.check.ignore, &all_rules_names);
    if !unknown_rules_names.is_empty() {
        return Err(format!(
            "unknown rules to ignore: {}",
            unknown_rules_names.join(", ")
        )
        .into());
    }
    selected_rules.retain(|rule| !config.check.ignore.iter().any(|r| r == rule.name()));

    // Sort rules by name.
    selected_rules.sort_by(|a, b| a.name().cmp(b.name()));

    Ok(Rules::new(selected_rules))
}

/// Print all rules as a table, with default rules first.
fn print_rules_table(all_rules: &[Rule]) {
    let (default_rules, other_rules) = all_rules
        .iter()
        .partition::<Vec<&Rule>, _>(|r| r.is_default());
    let rows: Vec<Vec<String>> = default_rules
        .iter()
        .chain(other_rules.iter())
        .map(|r| {
            vec![
                r.name().to_string(),
                if r.is_default() { "yes" } else { "no" }.to_string(),
                if r.is_check() { "yes" } else { "no" }.to_string(),
                r.description().to_string(),
            ]
        })
        .collect();
    println!(
        "{} rules ({} default, {} non-default):\n\n{}",
        all_rules.len(),
        default_rules.len(),
        other_rules.len(),
        render_table(&["Name", "Default", "Check", "Description"], &rows),
    );
}

/// Print all special rules as a table.
fn print_special_rules_table(all_rules: &[Rule]) {
    let mut non_check_rules: Vec<&'static str> = Vec::new();
    let mut spelling_rules: Vec<&'static str> = Vec::new();
    let mut default_count = 0;
    for rule in all_rules {
        if !rule.is_check() {
            non_check_rules.push(rule.name());
        }
        if rule.name().starts_with("spelling-") {
            spelling_rules.push(rule.name());
        }
        if rule.is_default() {
            default_count += 1;
        }
    }
    let rows: Vec<Vec<String>> = vec![
        vec![
            "all".to_string(),
            all_rules.len().to_string(),
            "All available rules.".to_string(),
        ],
        vec![
            "checks".to_string(),
            (all_rules.len() - non_check_rules.len()).to_string(),
            format!(
                "All rules that actually check (all rules except: {}).",
                non_check_rules.join(", ")
            ),
        ],
        vec![
            "default".to_string(),
            default_count.to_string(),
            "Default rules (can be used to add extra rules, e.g. \"default,spelling,fuzzy\")."
                .to_string(),
        ],
        vec![
            "spelling".to_string(),
            spelling_rules.len().to_string(),
            format!("All spelling rules: {}.", spelling_rules.join(", ")),
        ],
    ];
    println!(
        "Special rules to enable multiple rules at once:\n\n{}",
        render_table(&["Name", "Rules", "Description"], &rows),
    );
}

/// Display rules used to check PO files.
pub fn run_rules(_args: &args::RulesArgs) -> i32 {
    let rules = get_all_rules();
    print_rules_table(&rules);
    println!();
    print_special_rules_table(&rules);
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnostic::Severity;

    fn rule_names(rules: &Rules) -> Vec<&str> {
        rules.enabled.iter().map(|r| r.name()).collect()
    }

    fn make_config(select: Vec<&str>, ignore: Vec<&str>, severity: Vec<Severity>) -> Config {
        let mut config = Config::default();
        config.check.select = select.into_iter().map(String::from).collect();
        config.check.ignore = ignore.into_iter().map(String::from).collect();
        config.check.severity = severity;
        config
    }

    fn all_rules_name_set() -> HashSet<&'static str> {
        get_all_rules().iter().map(|r| r.name()).collect()
    }

    #[test]
    fn test_get_all_rules() {
        let rules = get_all_rules();
        assert!(!rules.is_empty());
        let names: HashSet<&str> = rules.iter().map(|r| r.name()).collect();
        assert_eq!(names.len(), rules.len(), "rule names must be unique");
        assert!(
            rules.iter().any(|r| r.is_default()),
            "should have at least one default rule"
        );
        assert!(
            rules.iter().any(|r| !r.is_default()),
            "should have at least one non-default rule"
        );
        assert!(
            rules.iter().any(|r| r.is_check()),
            "should have at least one check rule"
        );
        assert!(
            rules.iter().any(|r| !r.is_check()),
            "should have at least one non-check rule"
        );
    }

    #[test]
    fn test_rules_new_empty() {
        let rules = Rules::new(vec![]);
        assert!(rules.enabled.is_empty());
        assert!(!rules.fuzzy_rule);
        assert!(!rules.obsolete_rule);
        assert!(!rules.untranslated_rule);
        assert!(!rules.spelling_ctxt_rule);
        assert!(!rules.spelling_id_rule);
        assert!(!rules.spelling_str_rule);
    }

    #[test]
    fn test_rules_new_fuzzy_flag() {
        let rules = Rules::new(vec![Box::new(fuzzy::FuzzyRule {})]);
        assert!(rules.fuzzy_rule);
        assert!(!rules.obsolete_rule);
        assert!(!rules.untranslated_rule);
    }

    #[test]
    fn test_rules_new_obsolete_flag() {
        let rules = Rules::new(vec![Box::new(obsolete::ObsoleteRule {})]);
        assert!(!rules.fuzzy_rule);
        assert!(rules.obsolete_rule);
        assert!(!rules.untranslated_rule);
    }

    #[test]
    fn test_rules_new_untranslated_flag() {
        let rules = Rules::new(vec![Box::new(untranslated::UntranslatedRule {})]);
        assert!(!rules.fuzzy_rule);
        assert!(!rules.obsolete_rule);
        assert!(rules.untranslated_rule);
    }

    #[test]
    fn test_rules_new_spelling_flags() {
        let rules = Rules::new(vec![
            Box::new(spelling::SpellingCtxtRule {}),
            Box::new(spelling::SpellingExtractedRule {}),
            Box::new(spelling::SpellingIdRule {}),
            Box::new(spelling::SpellingStrRule {}),
        ]);
        assert!(rules.spelling_ctxt_rule);
        assert!(rules.spelling_extracted_rule);
        assert!(rules.spelling_id_rule);
        assert!(rules.spelling_str_rule);
        assert!(!rules.fuzzy_rule);
    }

    #[test]
    fn test_rules_new_all_flags() {
        let rules = Rules::new(vec![
            Box::new(fuzzy::FuzzyRule {}),
            Box::new(obsolete::ObsoleteRule {}),
            Box::new(untranslated::UntranslatedRule {}),
            Box::new(spelling::SpellingCtxtRule {}),
            Box::new(spelling::SpellingIdRule {}),
            Box::new(spelling::SpellingStrRule {}),
        ]);
        assert!(rules.fuzzy_rule);
        assert!(rules.obsolete_rule);
        assert!(rules.untranslated_rule);
        assert!(rules.spelling_ctxt_rule);
        assert!(rules.spelling_id_rule);
        assert!(rules.spelling_str_rule);
        assert_eq!(rules.enabled.len(), 6);
    }

    #[test]
    fn test_rules_new_non_special_rule() {
        let rules = Rules::new(vec![Box::new(blank::BlankRule {})]);
        assert_eq!(rules.enabled.len(), 1);
        assert!(!rules.fuzzy_rule);
        assert!(!rules.obsolete_rule);
        assert!(!rules.untranslated_rule);
        assert!(!rules.spelling_ctxt_rule);
        assert!(!rules.spelling_id_rule);
        assert!(!rules.spelling_str_rule);
    }

    #[test]
    fn test_rule_display() {
        let rule: Rule = Box::new(blank::BlankRule {});
        let display = format!("{rule}");
        assert!(display.starts_with("blank: "));
        assert!(display.contains(rule.description()));
    }

    #[test]
    fn test_get_unknown_rules_empty_names() {
        let names: Vec<String> = vec![];
        let all_names = all_rules_name_set();
        let unknown = get_unknown_rules(&names, &all_names);
        assert!(unknown.is_empty());
    }

    #[test]
    fn test_get_unknown_rules_all_known() {
        let names = vec![String::from("blank"), String::from("fuzzy")];
        let all_names = all_rules_name_set();
        let unknown = get_unknown_rules(&names, &all_names);
        assert!(unknown.is_empty());
    }

    #[test]
    fn test_get_unknown_rules_one_unknown() {
        let names = vec![String::from("blank"), String::from("nonexistent")];
        let all_names = all_rules_name_set();
        let unknown = get_unknown_rules(&names, &all_names);
        assert_eq!(unknown, vec!["nonexistent"]);
    }

    #[test]
    fn test_get_unknown_rules_multiple_unknown() {
        let names = vec![
            String::from("blank"),
            String::from("zzz-unknown"),
            String::from("aaa-unknown"),
        ];
        let all_names = all_rules_name_set();
        let unknown = get_unknown_rules(&names, &all_names);
        // Results should be sorted.
        assert_eq!(unknown, vec!["aaa-unknown", "zzz-unknown"]);
    }

    #[test]
    fn test_get_unknown_rules_special_rules_ignored() {
        // Rules "all", "checks", "default", "spelling" are special and should NOT be reported as unknown.
        let names = vec![
            String::from("all"),
            String::from("checks"),
            String::from("default"),
            String::from("spelling"),
        ];
        let all_names = all_rules_name_set();
        let unknown = get_unknown_rules(&names, &all_names);
        assert!(unknown.is_empty());
    }

    #[test]
    fn test_get_unknown_rules_special_mixed_with_unknown() {
        let names = vec![String::from("all"), String::from("does-not-exist")];
        let all_names = all_rules_name_set();
        let unknown = get_unknown_rules(&names, &all_names);
        assert_eq!(unknown, vec!["does-not-exist"]);
    }

    #[test]
    fn test_get_selected_rules_default() {
        let config = make_config(vec!["default"], vec![], vec![]);
        let rules = get_selected_rules(&config).unwrap();
        let names = rule_names(&rules);
        let all = get_all_rules();
        // All default rules should be present.
        let expected_defaults: Vec<&str> = all
            .iter()
            .filter(|r| r.is_default())
            .map(|r| r.name())
            .collect();
        for name in &expected_defaults {
            assert!(names.contains(name), "missing default rule: {name}");
        }
        // Non-default rules should be absent.
        let non_defaults: Vec<&str> = all
            .iter()
            .filter(|r| !r.is_default())
            .map(|r| r.name())
            .collect();
        for name in &non_defaults {
            assert!(!names.contains(name), "unexpected non-default rule: {name}");
        }
    }

    #[test]
    fn test_get_selected_rules_all() {
        let config = make_config(vec!["all"], vec![], vec![]);
        let rules = get_selected_rules(&config).unwrap();
        let all = get_all_rules();
        assert_eq!(rules.enabled.len(), all.len());
    }

    #[test]
    fn test_get_selected_rules_checks() {
        let config = make_config(vec!["checks"], vec![], vec![]);
        let rules = get_selected_rules(&config).unwrap();
        let names = rule_names(&rules);
        let all = get_all_rules();
        // All check rules should be present.
        let expected_checks: Vec<&str> = all
            .iter()
            .filter(|r| r.is_check())
            .map(|r| r.name())
            .collect();
        for name in &expected_checks {
            assert!(names.contains(name), "missing check rule: {name}");
        }
        // Non-check rules should be absent.
        let non_checks: Vec<&str> = all
            .iter()
            .filter(|r| !r.is_check())
            .map(|r| r.name())
            .collect();
        for name in &non_checks {
            assert!(!names.contains(name), "unexpected non-check rule: {name}");
        }
    }

    #[test]
    fn test_get_selected_rules_spelling() {
        let config = make_config(vec!["spelling"], vec![], vec![]);
        let rules = get_selected_rules(&config).unwrap();
        let names = rule_names(&rules);
        assert!(names.contains(&"spelling-ctxt"));
        assert!(names.contains(&"spelling-extracted"));
        assert!(names.contains(&"spelling-id"));
        assert!(names.contains(&"spelling-str"));
        assert_eq!(rules.enabled.len(), 4);
    }

    #[test]
    fn test_get_selected_rules_single_rule() {
        let config = make_config(vec!["blank"], vec![], vec![]);
        let rules = get_selected_rules(&config).unwrap();
        let names = rule_names(&rules);
        assert_eq!(names, vec!["blank"]);
    }

    #[test]
    fn test_get_selected_rules_multiple_explicit() {
        let config = make_config(vec!["blank", "fuzzy", "tabs"], vec![], vec![]);
        let rules = get_selected_rules(&config).unwrap();
        let names = rule_names(&rules);
        assert_eq!(names, vec!["blank", "fuzzy", "tabs"]);
    }

    #[test]
    fn test_get_selected_rules_default_plus_spelling() {
        let config = make_config(vec!["default", "spelling"], vec![], vec![]);
        let rules = get_selected_rules(&config).unwrap();
        let names = rule_names(&rules);
        assert!(names.contains(&"spelling-ctxt"));
        assert!(names.contains(&"spelling-id"));
        assert!(names.contains(&"spelling-str"));
        // Default rules should also be present.
        assert!(names.contains(&"blank"));
    }

    #[test]
    fn test_get_selected_rules_sorted_by_name() {
        let config = make_config(vec!["all"], vec![], vec![]);
        let rules = get_selected_rules(&config).unwrap();
        let names = rule_names(&rules);
        let mut sorted = names.clone();
        sorted.sort_unstable();
        assert_eq!(names, sorted, "rules should be sorted by name");
    }

    #[test]
    fn test_get_selected_rules_ignore() {
        let config = make_config(vec!["default"], vec!["blank", "tabs"], vec![]);
        let rules = get_selected_rules(&config).unwrap();
        let names = rule_names(&rules);
        assert!(!names.contains(&"blank"));
        assert!(!names.contains(&"tabs"));
    }

    #[test]
    fn test_get_selected_rules_ignore_all_selected() {
        let config = make_config(vec!["blank"], vec!["blank"], vec![]);
        let rules = get_selected_rules(&config).unwrap();
        assert!(rules.enabled.is_empty());
    }

    #[test]
    fn test_get_selected_rules_severity_does_not_filter_rules() {
        // Severity is now a per-diagnostic concern. The configured filter must not drop rules.
        let config = make_config(vec!["all"], vec![], vec![Severity::Error]);
        let rules = get_selected_rules(&config).unwrap();
        let all = get_all_rules();
        assert_eq!(rules.enabled.len(), all.len());
    }

    #[test]
    fn test_new_diag_respects_severity_filter() {
        // With a non-empty severity filter, `new_diag` returns `None` for severities not in the set.
        let mut checker = Checker::new(b"");
        checker.config.check.severity = vec![Severity::Error];
        let rule = blank::BlankRule {};
        assert!(rule.new_diag(&checker, Severity::Error, "boom").is_some());
        assert!(rule.new_diag(&checker, Severity::Warning, "boom").is_none());
        assert!(rule.new_diag(&checker, Severity::Info, "boom").is_none());
    }

    #[test]
    fn test_new_diag_empty_filter_allows_all() {
        // Empty filter means no filtering: every severity is allowed.
        let checker = Checker::new(b"");
        let rule = blank::BlankRule {};
        assert!(rule.new_diag(&checker, Severity::Error, "boom").is_some());
        assert!(rule.new_diag(&checker, Severity::Warning, "boom").is_some());
        assert!(rule.new_diag(&checker, Severity::Info, "boom").is_some());
    }

    #[test]
    fn test_get_selected_rules_unknown_select_error() {
        let config = make_config(vec!["nonexistent-rule"], vec![], vec![]);
        let result = get_selected_rules(&config);
        match result {
            Err(err) => {
                let err = err.to_string();
                assert!(
                    err.contains("unknown selected rules"),
                    "error should mention unknown selected rules, got: {err}"
                );
                assert!(err.contains("nonexistent-rule"));
            }
            Ok(_) => panic!("expected error for unknown selected rule"),
        }
    }

    #[test]
    fn test_get_selected_rules_unknown_ignore_error() {
        let config = make_config(vec!["default"], vec!["nonexistent-rule"], vec![]);
        let result = get_selected_rules(&config);
        match result {
            Err(err) => {
                let err = err.to_string();
                assert!(
                    err.contains("unknown rules to ignore"),
                    "error should mention unknown rules to ignore, got: {err}"
                );
                assert!(err.contains("nonexistent-rule"));
            }
            Ok(_) => panic!("expected error for unknown ignored rule"),
        }
    }

    #[test]
    fn test_get_selected_rules_flags_set_correctly() {
        let config = make_config(vec!["all"], vec![], vec![]);
        let rules = get_selected_rules(&config).unwrap();
        assert!(rules.fuzzy_rule);
        assert!(rules.obsolete_rule);
        assert!(rules.untranslated_rule);
        assert!(rules.spelling_ctxt_rule);
        assert!(rules.spelling_id_rule);
        assert!(rules.spelling_str_rule);
    }

    #[test]
    fn test_get_selected_rules_default_flags() {
        let config = make_config(vec!["default"], vec![], vec![]);
        let rules = get_selected_rules(&config).unwrap();
        // Rules "fuzzy", "obsolete", "untranslated" are not default rules.
        assert!(!rules.fuzzy_rule);
        assert!(!rules.obsolete_rule);
        assert!(!rules.untranslated_rule);
        // Spelling rules are not default either.
        assert!(!rules.spelling_ctxt_rule);
        assert!(!rules.spelling_id_rule);
        assert!(!rules.spelling_str_rule);
    }

    #[test]
    fn test_run_rules_returns_zero() {
        let args = args::RulesArgs;
        let exit_code = run_rules(&args);
        assert_eq!(exit_code, 0);
    }
}
