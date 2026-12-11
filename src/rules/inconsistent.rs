// SPDX-FileCopyrightText: 2026 Sébastien Helleu <flashcode@flashtux.org>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! Implementation of the `inconsistent` rule: check for sources translated
//! differently in the checked files.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsStr;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;

use rayon::prelude::*;

use crate::checker::CheckFileResult;
use crate::diagnostic::{Diagnostic, Severity};
use crate::po::entry::Entry;
use crate::po::parser::Parser;
use crate::rules::rule::{EntrySummary, RuleChecker};

pub struct InconsistentRule;

/// Return `true` if the `&` at index `i` starts an HTML entity (e.g. `&amp;`
/// or `&#38;`).
fn is_entity(chars: &[char], i: usize) -> bool {
    let start = i + 1 + usize::from(chars.get(i + 1) == Some(&'#'));
    let len = chars[start.min(chars.len())..]
        .iter()
        .take_while(|c| c.is_ascii_alphanumeric())
        .count();
    len > 0 && chars.get(start + len) == Some(&';')
}

/// Return `true` if the char at index `i` is a keyboard accelerator: `_` or
/// `&` followed by a letter or a digit, except `&` starting an HTML entity.
///
/// A `_` inside a word is an accelerator (e.g. `Sa_ve`), even in an
/// identifier (e.g. `user_name`): both are written the same way, and
/// accelerators inside words are much more frequent.
fn is_accelerator(chars: &[char], i: usize) -> bool {
    chars.get(i + 1).is_some_and(|c| c.is_alphanumeric())
        && match chars[i] {
            '&' => !is_entity(chars, i),
            '_' => true,
            _ => false,
        }
}

/// Return the string without the keyboard accelerators: `_` or `&` followed
/// by a letter or a digit (e.g. `_Save`, `Sa_ve` and `&Save` give `Save`),
/// and the accelerators added in parentheses in some languages, with the
/// spaces before (e.g. `キャンセル(_C)` gives `キャンセル`).
///
/// A doubled marker (`&&` or `__`) is an escaped literal, kept as is, as well
/// as HTML entities (e.g. `&amp;`).
fn without_accelerators(s: &str) -> Cow<'_, str> {
    if !s.contains(['_', '&']) {
        return Cow::Borrowed(s);
    }
    let chars: Vec<char> = s.chars().collect();
    let mut result = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '('
            && chars.get(i + 3) == Some(&')')
            && matches!(chars[i + 1], '_' | '&')
            && chars[i + 2].is_alphanumeric()
        {
            // Remove the spaces before (e.g. `Fichier (&F)` gives `Fichier`),
            // or after at the start (e.g. `(_P) Motif` gives `Motif`).
            let trimmed = result.trim_end().len();
            result.truncate(trimmed);
            i += 4;
            if result.is_empty() {
                while chars.get(i).is_some_and(|c| c.is_whitespace()) {
                    i += 1;
                }
            }
            continue;
        }
        if matches!(c, '_' | '&') && chars.get(i + 1) == Some(&c) {
            result.push(c);
            result.push(c);
            i += 2;
            continue;
        }
        if !is_accelerator(&chars, i) {
            result.push(c);
        }
        i += 1;
    }
    Cow::Owned(result)
}

/// Return the language code of a language tag (e.g. `sr` for `sr_RS@latin`).
fn language_code(tag: &str) -> &str {
    &tag[..tag.find(['_', '@']).unwrap_or(tag.len())]
}

/// Return the language of a file (`Language` in the header), with the
/// variant of the file path if the header has none (e.g. `sr@latin` for
/// `po/sr@latin.po` or `po/sr@latin/app.po` with the header `Language: sr`,
/// often copied from the other file), or `None` if the language is unknown:
/// such a file can not be compared with the others.
fn file_language(file: &CheckFileResult) -> Option<String> {
    let language = file.language.as_str();
    if language.is_empty() {
        return None;
    }
    if language.contains('@') {
        return Some(language.to_string());
    }
    // Locale in the path: directory before `LC_MESSAGES`, or file name, or
    // directory of the file (e.g. `po/sr@latin/app.po`).
    let parent = file.path.parent();
    let locales = if parent
        .and_then(Path::file_name)
        .is_some_and(|name| name.eq_ignore_ascii_case("LC_MESSAGES"))
    {
        [
            parent.and_then(Path::parent).and_then(Path::file_name),
            None,
        ]
    } else {
        [file.path.file_stem(), parent.and_then(Path::file_name)]
    };
    locales
        .into_iter()
        .flatten()
        .filter_map(OsStr::to_str)
        .find_map(|locale| {
            let (_, variant) = locale.split_once('@')?;
            (language_code(locale) == language_code(language))
                .then(|| format!("{language}@{variant}"))
        })
        .or_else(|| Some(language.to_string()))
}

/// Return `true` if the string has a word: at least 2 letters, not just
/// after a `%` (e.g. the `ld` of the format string `%ld` is not a word).
fn has_word(s: &str) -> bool {
    let mut previous = ' ';
    let mut run = 0;
    for c in s.chars() {
        if c.is_alphabetic() {
            if run == 0 && previous == '%' {
                run = usize::MAX;
            } else if run != usize::MAX {
                run += 1;
                if run >= 2 {
                    return true;
                }
            }
        } else {
            run = 0;
        }
        previous = c;
    }
    false
}

/// Source of an entry (context, `msgid` and `msgid_plural`), without the
/// keyboard accelerators.
type Source<'a> = (Option<Cow<'a, str>>, Cow<'a, str>, Option<Cow<'a, str>>);

/// Return the source of an entry, or `None` if the entry has no `msgid` or
/// if the `msgid` has no word (e.g. `%s: %s`): there is nothing to
/// translate consistently.
fn source(entry: &Entry) -> Option<Source<'_>> {
    let msgid = entry.msgid.as_ref()?;
    if !has_word(&msgid.value) {
        return None;
    }
    Some((
        entry
            .msgctxt
            .as_ref()
            .map(|m| without_accelerators(&m.value)),
        without_accelerators(&msgid.value),
        entry
            .msgid_plural
            .as_ref()
            .map(|m| without_accelerators(&m.value)),
    ))
}

/// Return the translation of an entry (all the `msgstr`), without the
/// keyboard accelerators, or `None` if the entry is not fully translated.
fn translation(entry: &Entry) -> Option<Vec<Cow<'_, str>>> {
    entry
        .msgstr
        .values()
        .map(|m| (!m.value.is_empty()).then(|| without_accelerators(&m.value)))
        .collect()
}

/// Return the hash of a value.
fn hash<T: Hash>(value: &T) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

/// Translation of a source, with the number of entries using it.
#[derive(Clone, Copy)]
struct Variant {
    /// Hash of the translation.
    translation: u64,
    /// Number of entries using this translation.
    count: u32,
    /// First entry using this translation: index of the file and line of the
    /// `msgid`.
    file: u32,
    line: u32,
}

/// Translations of a source translated differently: the first one, then the
/// others.
struct Variants {
    first: Variant,
    others: Vec<Variant>,
}

impl Variants {
    /// Return all the translations.
    fn iter(&self) -> impl Iterator<Item = &Variant> {
        std::iter::once(&self.first).chain(self.others.iter())
    }

    /// Count an entry using the translation.
    fn add(&mut self, translation: u64, file: u32, line: u32) {
        if self.first.translation == translation {
            self.first.count = self.first.count.saturating_add(1);
        } else if let Some(variant) = self
            .others
            .iter_mut()
            .find(|v| v.translation == translation)
        {
            variant.count = variant.count.saturating_add(1);
        } else {
            self.others.push(Variant {
                translation,
                count: 1,
                file,
                line,
            });
        }
    }
}

/// Entry using a translation different from the one used the most for its
/// source.
struct Report {
    /// Index of the file and line of the `msgid` of the entry.
    file: usize,
    line: u32,
    /// Index of the file, line of the `msgid` and number of entries of the
    /// translation used the most (or of another one in case of tie).
    other_file: usize,
    other_line: u32,
    other_count: u32,
}

/// Return the index of the language of each file (`None` if the file has no
/// language or no entry checked by the rule).
fn languages(files: &[&CheckFileResult], rule: &str) -> Vec<Option<u32>> {
    let mut indexes: HashMap<String, u32> = HashMap::new();
    files
        .iter()
        .map(|file| {
            file.summaries.get(rule)?;
            let language = file_language(file)?;
            let next = u32::try_from(indexes.len()).ok()?;
            Some(*indexes.entry(language).or_insert(next))
        })
        .collect()
}

/// Return the sources translated differently in the files, by index of
/// language and hash of the source.
///
/// Only the first translation of each source is kept here (most sources have
/// a single one), to keep the memory used low.
fn conflicts(
    files: &[&CheckFileResult],
    languages: &[Option<u32>],
    rule: &str,
) -> HashSet<(u32, u64)> {
    let mut first: HashMap<(u32, u64), u64> = HashMap::new();
    let mut conflicts = HashSet::new();
    for (idx, file) in files.iter().enumerate() {
        let (Some(language), Some(entries)) = (languages[idx], file.summaries.get(rule)) else {
            continue;
        };
        for entry in entries {
            let translation = *first
                .entry((language, entry.source))
                .or_insert(entry.translation);
            if translation != entry.translation {
                conflicts.insert((language, entry.source));
            }
        }
    }
    conflicts
}

/// Return the translations of the sources translated differently in the
/// files, by index of language and hash of the source.
fn variants(
    files: &[&CheckFileResult],
    languages: &[Option<u32>],
    rule: &str,
) -> HashMap<(u32, u64), Variants> {
    let conflicts = conflicts(files, languages, rule);
    let mut sources: HashMap<(u32, u64), Variants> = HashMap::new();
    if conflicts.is_empty() {
        return sources;
    }
    for (idx, file) in files.iter().enumerate() {
        let (Some(language), Some(entries), Ok(file_idx)) =
            (languages[idx], file.summaries.get(rule), u32::try_from(idx))
        else {
            continue;
        };
        for entry in entries {
            let key = (language, entry.source);
            if !conflicts.contains(&key) {
                continue;
            }
            sources
                .entry(key)
                .and_modify(|v| v.add(entry.translation, file_idx, entry.line))
                .or_insert(Variants {
                    first: Variant {
                        translation: entry.translation,
                        count: 1,
                        file: file_idx,
                        line: entry.line,
                    },
                    others: vec![],
                });
        }
    }
    sources
}

/// Return the entries to report: the ones using a translation different from
/// the one used the most for their source (all of them in case of tie).
fn reports(files: &[&CheckFileResult], rule: &str) -> Vec<Report> {
    let languages = languages(files, rule);
    let sources = variants(files, &languages, rule);
    if sources.is_empty() {
        return vec![];
    }
    let mut reports = vec![];
    for (idx, file) in files.iter().enumerate() {
        let (Some(language), Some(entries)) = (languages[idx], file.summaries.get(rule)) else {
            continue;
        };
        for entry in entries {
            let Some(variants) = sources.get(&(language, entry.source)) else {
                continue;
            };
            let max = variants.iter().map(|v| v.count).max().unwrap_or(0);
            let winners = variants.iter().filter(|v| v.count == max).count();
            let own = variants
                .iter()
                .find(|v| v.translation == entry.translation)
                .map_or(0, |v| v.count);
            if own == max && winners == 1 {
                continue;
            }
            // The other translation used the most (the first one in case of tie).
            let Some(other) = variants
                .iter()
                .filter(|v| v.translation != entry.translation)
                .fold(None, |best: Option<&Variant>, v| match best {
                    Some(b) if b.count >= v.count => Some(b),
                    _ => Some(v),
                })
            else {
                continue;
            };
            reports.push(Report {
                file: idx,
                line: entry.line,
                other_file: other.file as usize,
                other_line: other.line,
                other_count: other.count,
            });
        }
    }
    reports
}

/// Read and parse the files, and return the entries at the given lines of
/// `msgid`, by file index and line.
fn read_entries(
    files: &[&CheckFileResult],
    lines: BTreeMap<usize, BTreeSet<u32>>,
) -> HashMap<(usize, u32), Entry> {
    lines
        .into_par_iter()
        .flat_map_iter(|(idx, lines)| {
            let entries: Vec<((usize, u32), Entry)> = std::fs::read(&files[idx].path)
                .map(|data| {
                    Parser::new(&data)
                        .filter_map(|entry| {
                            let line = u32::try_from(entry.msgid.as_ref()?.line_number).ok()?;
                            lines.contains(&line).then_some(((idx, line), entry))
                        })
                        .collect()
                })
                .unwrap_or_default();
            entries
        })
        .collect()
}

impl RuleChecker for InconsistentRule {
    fn name(&self) -> &'static str {
        "inconsistent"
    }

    fn description(&self) -> &'static str {
        "Check for sources translated differently in the checked files."
    }

    fn is_default(&self) -> bool {
        false
    }

    fn is_check(&self) -> bool {
        true
    }

    fn uses_files(&self) -> bool {
        true
    }

    fn summarize_entry(&self, entry: &Entry) -> Option<EntrySummary> {
        if entry.fuzzy || entry.obsolete {
            return None;
        }
        let line = u32::try_from(entry.msgid.as_ref()?.line_number).ok()?;
        Some(EntrySummary {
            source: hash(&source(entry)?),
            translation: hash(&translation(entry)?),
            line,
        })
    }

    /// Check for sources translated differently in the checked files (all the
    /// files given on the command line, or found in the directories), in the
    /// same file or in different files of the same language (`Language` in
    /// the header).
    ///
    /// The sources are compared with their context and plural form, without
    /// the keyboard accelerators (`_Save` and `&Save` are the same source as
    /// `Save`), as well as the translations. Sources without words (e.g.
    /// `%s: %s`) are ignored.
    ///
    /// The translation used the most for a source is the expected one: the
    /// entries using another translation are reported, all of them in case of
    /// tie.
    ///
    /// Only a summary of each entry is kept in memory (hashes), and the files
    /// with entries to report are read again to display them, so that large
    /// trees of PO files can be checked.
    ///
    /// Wrong entries (in `po/fr.po` and `po-plugins/fr.po`):
    /// ```text
    /// msgid "out of memory"
    /// msgstr "mémoire saturée"
    ///
    /// msgid "out of memory"
    /// msgstr "mémoire épuisée"
    /// ```
    ///
    /// Correct entries:
    /// ```text
    /// msgid "out of memory"
    /// msgstr "mémoire épuisée"
    ///
    /// msgid "out of memory"
    /// msgstr "mémoire épuisée"
    /// ```
    ///
    /// Diagnostics reported:
    /// - [`info`](Severity::Info): `translated differently elsewhere: '…' (# times, e.g. file:line)`
    fn check_files(&self, files: &[&CheckFileResult]) -> Vec<(usize, Diagnostic)> {
        let reports = reports(files, self.name());
        if reports.is_empty() {
            return vec![];
        }
        let mut lines: BTreeMap<usize, BTreeSet<u32>> = BTreeMap::new();
        for report in &reports {
            lines.entry(report.file).or_default().insert(report.line);
            lines
                .entry(report.other_file)
                .or_default()
                .insert(report.other_line);
        }
        let entries = read_entries(files, lines);
        let mut diags = vec![];
        for report in reports {
            let file = files[report.file];
            let (Some(entry), Some(other)) = (
                entries.get(&(report.file, report.line)),
                entries.get(&(report.other_file, report.other_line)),
            ) else {
                continue;
            };
            // The texts are compared again: the files may have changed, and
            // two different texts may have the same hash.
            let (Some(translation), Some(other_translation)) =
                (translation(entry), translation(other))
            else {
                continue;
            };
            if source(entry) != source(other) || translation == other_translation {
                continue;
            }
            // Display the first plural form translated differently (the first
            // one if only the number of forms differ).
            let form = translation
                .iter()
                .zip(&other_translation)
                .position(|(text, other_text)| text != other_text)
                .unwrap_or(0);
            let msgid = if form > 0 {
                entry.msgid_plural.as_ref()
            } else {
                entry.msgid.as_ref()
            };
            let (Some(msgid), Some(msgstr), Some(other_msgstr)) = (
                msgid,
                entry.msgstr.values().nth(form),
                other.msgstr.values().nth(form),
            ) else {
                continue;
            };
            let Some(diag) = self.new_file_diag(
                file,
                Severity::Info,
                format!(
                    "translated differently elsewhere: '{}' ({} {}, e.g. {}:{})",
                    other_msgstr.value,
                    report.other_count,
                    if report.other_count > 1 {
                        "times"
                    } else {
                        "time"
                    },
                    files[report.other_file].path.display(),
                    report.other_line,
                ),
            ) else {
                continue;
            };
            diags.push((report.file, diag.with_msgs(msgid, msgstr)));
        }
        diags
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write;
    use std::path::Path;

    use super::*;
    use crate::checker::Checker;
    use crate::rules::rule::Rules;

    /// Check the files (name and content), as the command `check` does, and
    /// return the diagnostics (file name and message).
    fn check_files(files: &[(&str, &str)]) -> Vec<(String, String)> {
        let dir = tempfile::TempDir::with_prefix("poexam-inconsistent-").expect("temp dir");
        let mut results = vec![];
        for (name, content) in files {
            let path = dir.path().join(name);
            std::fs::write(&path, content).expect("write file");
            let rules = Rules::new(vec![Box::new(InconsistentRule {})]);
            let mut checker = Checker::new(content.as_bytes()).with_path(&path);
            checker.do_all_checks(&rules);
            results.push(CheckFileResult {
                path,
                language: checker.language().to_string(),
                rules,
                summaries: std::mem::take(&mut checker.summaries),
                ..Default::default()
            });
        }
        let files: Vec<&CheckFileResult> = results.iter().collect();
        let mut diags: Vec<(String, String)> = InconsistentRule {}
            .check_files(&files)
            .into_iter()
            .map(|(idx, diag)| {
                let name = Path::new(&files[idx].path)
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                let message = diag.message.replace(
                    &format!("{}{}", dir.path().display(), std::path::MAIN_SEPARATOR),
                    "",
                );
                (name, message)
            })
            .collect();
        diags.sort();
        diags
    }

    /// Return a PO file in the language with the entries (msgid, msgstr).
    fn po(language: &str, entries: &[(&str, &str)]) -> String {
        let mut content = format!("msgid \"\"\nmsgstr \"Language: {language}\\n\"\n");
        for (msgid, msgstr) in entries {
            let _ = write!(content, "\nmsgid \"{msgid}\"\nmsgstr \"{msgstr}\"\n");
        }
        content
    }

    #[test]
    fn test_has_word() {
        assert!(has_word("Quit"));
        assert!(has_word("%s: %(name)s"));
        assert!(!has_word("%s: %ld %d"));
        assert!(!has_word("a: b"));
        assert!(!has_word(""));
    }

    #[test]
    fn test_without_accelerators() {
        assert_eq!(without_accelerators("Save"), "Save");
        assert_eq!(without_accelerators("_Save &as"), "Save as");
        assert_eq!(without_accelerators("a_ b & c &&"), "a_ b & c &&");
        assert_eq!(without_accelerators("キャンセル(_C)"), "キャンセル");
        assert_eq!(without_accelerators("Fichier (&F) (x)"), "Fichier (x)");
        assert_eq!(without_accelerators("Hauteur (_H) :"), "Hauteur :");
        assert_eq!(without_accelerators("(_P) Motif"), "Motif");
        assert_eq!(without_accelerators("Sa_ve E&xit"), "Save Exit");
        // Escaped markers, HTML entities and identifiers are kept.
        assert_eq!(without_accelerators("A&&B __init__"), "A&&B __init__");
        assert_eq!(without_accelerators("A &amp; &#38;B"), "A &amp; &#38;B");
    }

    #[test]
    fn test_file_language() {
        let file = |path: &str, language: &str| CheckFileResult {
            path: path.into(),
            language: language.to_string(),
            ..Default::default()
        };
        assert_eq!(file_language(&file("po/fr.po", "")), None);
        assert_eq!(
            file_language(&file("po/fr.po", "fr")).as_deref(),
            Some("fr")
        );
        assert_eq!(
            file_language(&file("po/sr@latin.po", "sr")).as_deref(),
            Some("sr@latin")
        );
        assert_eq!(
            file_language(&file("de@hebrew/LC_MESSAGES/app.po", "de")).as_deref(),
            Some("de@hebrew")
        );
        assert_eq!(
            file_language(&file("po/sr@latin/app.po", "sr")).as_deref(),
            Some("sr@latin")
        );
        assert_eq!(
            file_language(&file("po/sr/app.po", "sr")).as_deref(),
            Some("sr")
        );
        assert_eq!(
            file_language(&file("po/sr@latin.po", "fr")).as_deref(),
            Some("fr")
        );
        assert_eq!(
            file_language(&file("po/sr.po", "sr@latin")).as_deref(),
            Some("sr@latin")
        );
    }

    #[test]
    fn test_no_error() {
        let fr1 = po(
            "fr",
            &[("Open file", "Ouvrir le fichier"), ("Quit", "Quitter")],
        );
        let fr2 = po(
            "fr",
            &[("Open file", "Ouvrir le fichier"), ("Exit", "Sortir")],
        );
        // Different language.
        let de = po("de", &[("Quit", "Beenden")]);
        assert!(check_files(&[("a.po", &fr1), ("b.po", &fr2), ("c.po", &de)]).is_empty());
        // Source without words.
        let fr3 = po("fr", &[("%s: %s", "%s : %s")]);
        let fr4 = po("fr", &[("%s: %s", "%s: %s")]);
        assert!(check_files(&[("d.po", &fr3), ("e.po", &fr4)]).is_empty());
    }

    #[test]
    fn test_majority() {
        let a = po("fr", &[("Out of memory", "Mémoire épuisée")]);
        let b = po("fr", &[("Out of memory", "Mémoire épuisée")]);
        let c = po(
            "fr",
            &[("Quit", "Quitter"), ("Out of memory", "Mémoire saturée")],
        );
        let diags = check_files(&[("a.po", &a), ("b.po", &b), ("c.po", &c)]);
        assert_eq!(
            diags,
            vec![(
                "c.po".to_string(),
                "translated differently elsewhere: 'Mémoire épuisée' (2 times, e.g. a.po:4)"
                    .to_string()
            )]
        );
    }

    #[test]
    fn test_tie() {
        let a = po("fr", &[("Out of memory", "Mémoire épuisée")]);
        let b = po("fr", &[("Out of memory", "Mémoire saturée")]);
        let diags = check_files(&[("a.po", &a), ("b.po", &b)]);
        assert_eq!(
            diags,
            vec![
                (
                    "a.po".to_string(),
                    "translated differently elsewhere: 'Mémoire saturée' (1 time, e.g. b.po:4)"
                        .to_string()
                ),
                (
                    "b.po".to_string(),
                    "translated differently elsewhere: 'Mémoire épuisée' (1 time, e.g. a.po:4)"
                        .to_string()
                ),
            ]
        );
    }

    #[test]
    fn test_same_file_accelerators() {
        // The same source without accelerators, in the same file.
        let a = po(
            "fr",
            &[
                ("_Save", "_Enregistrer"),
                ("Save", "Sauvegarder"),
                ("&Save", "&Enregistrer"),
            ],
        );
        let diags = check_files(&[("a.po", &a)]);
        assert_eq!(
            diags,
            vec![(
                "a.po".to_string(),
                "translated differently elsewhere: '_Enregistrer' (2 times, e.g. a.po:4)"
                    .to_string()
            )]
        );
    }

    #[test]
    fn test_context_and_plurals() {
        let a = "msgid \"\"\nmsgstr \"Language: fr\\n\"\n\n\
                 msgctxt \"verb\"\nmsgid \"Open\"\nmsgstr \"Ouvrir\"\n\n\
                 msgid \"%d file\"\nmsgid_plural \"%d files\"\n\
                 msgstr[0] \"%d fichier\"\nmsgstr[1] \"%d fichiers\"\n";
        let b = "msgid \"\"\nmsgstr \"Language: fr\\n\"\n\n\
                 msgctxt \"adjective\"\nmsgid \"Open\"\nmsgstr \"Ouvert\"\n\n\
                 msgid \"%d file\"\nmsgid_plural \"%d files\"\n\
                 msgstr[0] \"%d fichier\"\nmsgstr[1] \"%d fichier(s)\"\n";
        let diags = check_files(&[("a.po", a), ("b.po", b)]);
        assert_eq!(diags.len(), 2);
        // The first plural form translated differently is displayed.
        assert_eq!(
            diags[0].1,
            "translated differently elsewhere: '%d fichier(s)' (1 time, e.g. b.po:8)"
        );
    }

    #[test]
    fn test_skipped_entries() {
        let a = po("fr", &[("Out of memory", "Mémoire épuisée")]);
        let b = "msgid \"\"\nmsgstr \"Language: fr\\n\"\n\n\
                 #, fuzzy\nmsgid \"Out of memory\"\nmsgstr \"Mémoire saturée\"\n\n\
                 #, noqa:inconsistent\nmsgid \"Out of memory\"\nmsgstr \"Plus de mémoire\"\n\n\
                 msgid \"Out of memory\"\nmsgstr \"\"\n";
        assert!(check_files(&[("a.po", &a), ("b.po", b)]).is_empty());
    }
}
