<!--
SPDX-FileCopyrightText: 2026 Sébastien Helleu <flashcode@flashtux.org>

SPDX-License-Identifier: GPL-3.0-or-later
-->

# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/2.0.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- Add non-default rule "inconsistent" to check for sources translated differently in the checked files (same file or other files of the same language).

### Fixed

- Fix problems counted as fixed by `--fix` when the fixed file can not be written, and their fix reported as not available.
- Fix files checked several times when found through several paths (e.g. `po` and `po/fr.po`, or a relative and an absolute path), in commands `check` and `stats`.
- Fix apostrophes after a decomposed letter (with a combining mark, like `e` + U+0301) ignored by the rule "apostrophes".
- Fix quotes next to halfwidth katakana/Hangul and CJK ideographs of the extension planes reported as apostrophes by the rule "apostrophes".

## [0.5.0] - 2026-11-19

### Added

- Add non-default rule "apostrophes" to check for straight (`'`) and typographic (`’`) apostrophes mixed in the translations of a file.
- Add non-default rule "previous-msgid" to check for previous strings (`#| msgid "…"`) on entries not fuzzy.
- Add non-default rule "format-flag" to check for entries with format strings but without a format flag (e.g. `c-format`).
- Add non-default rule "wrapping" to check that messages are wrapped like GNU msgcat would do.
- Add non-default rule "unpluralised" to check for sources with a count and a plural word without plural forms (e.g. `%d files`).
- Add non-default rule "reused-translation" to check for translations used for different source strings.
- Add default rule "multiple-capitals" to check for words starting with misplaced capital letters in the translation, like `HEllo`.

### Changed

- **Breaking:** report unknown rules given with `--select` or `--ignore` only once instead of once per file, and exit with code 2 instead of 1.

### Fixed

- Check format strings of entries with a possible format flag (e.g. `possible-c-format`) and ignore impossible format flags (e.g. `impossible-c-format`), like GNU gettext.
- Encode the translations rewritten by `--fix` with the charset of the file instead of UTF-8, and skip the fix if a char can not be encoded.
- Ignore negated format flags (e.g. `no-python-format`) to get the format of an entry: with `#, c-format, no-python-format`, the format strings were not checked.
- Do not rewrite with `--fix` a translation with invalid escape sequences (e.g. `\q`), which turned them into a literal backslash.
- Raise a page width (`--width`) smaller than 20 to 20, like GNU msgcat.
- Decode octal (`\033`) and hexadecimal (`\x1b`) escape sequences in strings with the charset of the file, like GNU gettext, so that `--fix` does not turn them into a literal backslash.
- Fix wrapping of messages rewritten by `--fix`, now identical to GNU msgcat: line breaking rules and character widths of GNU libunistring, no line break inside format string directives.
- Fix messages rewritten by `--fix` with `--width 0` or in entries with flag `no-wrap`: split them after newlines, without wrapping.
- Fix parsing of escape sequences `\a`, `\b`, `\f` and `\v`.

## [0.4.0] - 2026-11-01

### Added

- Add metadata for `cargo binstall`, to install the prebuilt Linux binaries of the GitHub releases.
- Add default rule "max-length" to check that translation does not exceed the maximum length set by the flag `max-length:N` (Weblate flag).
- Add non-default rule "caps-start" to check for inconsistent capitalization of the first letter between source and translation.
- Add default rule "plural-forms" to check that the plural expression in header is valid and matches the language.
- Add non-default rule "plurals-same" to check for identical plural forms in translation while the source forms differ.

### Changed

- **Breaking:** rename rule "spelling-translators" to "spelling-extracted".

### Fixed

- Fix option `--noqa`: check entries marked as "noqa" (with or without rules), including the header.

## [0.3.0] - 2026-10-10

### Added

- Add non-default rule "spelling-translators" to check spelling in indications for translators (extracted comments).
- Add default rule "todo-comments" to check for TODO, FIXME and XXX markers left in translator comments.
- Add support for format string "lua-format" in rule "formats".
- Add support for format string "object-pascal-format" in rule "formats".
- Add default rule "punc-repeated" to check for extra repeated punctuation in the translation (e.g. `!!`, `??`, `,,`).
- Add support for format string "csharp-format" in rule "formats".

### Fixed

- Match patterns of config key `exclude` relative to the project root (directory of the config file), whatever the current directory.

## [0.2.0] - 2026-09-26

### Added

- Add support for format string "ruby-format" in rule "formats".
- Add support for format string "qt-format" in rule "formats".
- Add support for format string "perl-brace-format" in rule "formats".
- Add support for format string "perl-format" in rule "formats".
- Add support for format string "sh-format" in rule "formats".
- Add support for format string "javascript-format" in rule "formats".
- Add support for format string "php-format" in rule "formats".
- Add non-default rule "markdown" to check for missing, extra or different Markdown syntax in the translation (code spans, link destinations and emphasis markers).
- Add default rule "compendium" to check for unresolved `msgcat` conflict markers (`#-#-#-#-#`) left in the translation or the header.
- Add default rule "lang-path" to check that the language in the PO file header matches the language announced by the file path.
- Report the unchanged POT template values of the PO file header (`PACKAGE VERSION`, `YEAR-MO-DA HO:MI+ZONE`, `FULL NAME <EMAIL@ADDRESS>`, `LANGUAGE <LL@li.org>`, `charset=CHARSET`, `ENCODING`) with rule "header".
- Add non-default rule "options" to check for missing, extra or different command-line options in the translation.
- Add option `--variable-styles` and config key `variable_styles` to select the variable syntaxes checked by the rule "variables".
- Add default rule "variables" to check for missing, extra or different variables in the translation (placeholders of templating syntaxes that carry no `*-format` flag, e.g. `${VAR}`, `%VAR%`, `@VAR@` or `{{var}}`).
- Add non-default rule "numbers" to check for missing, extra or different numbers in the translation.
- Add default rule "plurals-empty" to check for an empty plural form in an entry where another plural form is translated.

### Changed

- **Breaking:** make rule "double-quotes" non-default, as it reports too many false positives in many projects.
- **Breaking:** make rule "brackets" non-default, as it reports too many false positives in many projects.
- Load each spelling dictionary only once per run instead of once per file, and check each distinct word only once per file: the spelling rules are up to 4 times faster and use less memory.

## [0.1.1] - 2026-09-01

### Added

- Publish static Linux binaries for `x86_64` and `aarch64`, built against musl libc, on each release.

## [0.1.0] - 2026-08-09

### Added

- Add option `--exclude` and config key `exclude` to exclude files matching glob patterns.
- Add option `--langs` and config key `langs` to check only files in these languages (other files are ignored).
- Add auto-fix for rule "double-spaces" when the source has no double spaces.
- Add auto-fix for rule "html-tags" when the translation has different tags at the same positions.
- Add option `--unsafe-fixes` and config key `unsafe_fixes` to also apply unsafe auto-fixes with `--fix`.

### Changed

- **Breaking:** rename option `--lang-id` to `--spelling-lang-id` and config key `lang_id` to `spelling_lang_id`.
- **Breaking:** rename option `--langs` to `--spelling-langs` and config key `langs` to `spelling_langs`.
- Apply only safe auto-fixes with `--fix` by default; unsafe fixes now require `--unsafe-fixes`.

### Fixed

- Do not report inconsistent leading whitespace in rules "whitespace-start" and "whitespace-line-start" when a French translation starts with the space required before `:`, `;`, `!`, `?` or `»`.

## [0.0.12] - 2026-06-28

### Added

- Add command "lsp" to run a language server (LSP) over stdin/stdout, reporting diagnostics in real time for editor integration.
- Add a Zed editor extension providing PO syntax highlighting and real-time diagnostics via `poexam lsp`.
- Add default rule "whitespace-line-start" to check for inconsistent leading whitespace at the start of each line.
- Add default rule "whitespace-line-end" to check for inconsistent trailing whitespace at the end of each line.

### Fixed

- Do not treat surrounding quotes as part of an email in rule "emails".

## [0.0.11] - 2026-06-07

### Added

- Add option `--fix` to rewrite files in place, applying auto-fixable diagnostics.
- Add option `--width` to set the page width used by `--fix` when wrapping msgstr blocks (default: 79, 0 disables wrapping).
- Add default rule "accelerators" to check that keyboard accelerators are preserved in the translation, with option `--accelerator` and config key `accelerator` to set the marker character (default: `&`).
- Add non-default rule "acronyms" to check that source acronyms are preserved in the translation.
- Add non-default rule "force-trans" with option `--force-trans-file` and config key `force_trans_file`.
- Add non-default rule "no-trans" with option `--no-trans-file` and config key `no_trans_file`.
- Add non-default rule "functions" to check for missing, extra or different function names.

### Changed

- Treat surrounding whitespace as part of the leading/trailing punctuation run in rules "punc-start" and "punc-end".
- Ignore whitespace when comparing leading/trailing punctuation in rules "punc-start" and "punc-end".
- Recognize script-specific punctuation in rules "punc-start" and "punc-end": Japanese/Chinese ideographic comma `、`, Devanagari danda and double danda, Khmer "khan", Myanmar section, Armenian full stop.

## [0.0.10] - 2026-05-13

### Added

- Add support for format string "java-format".
- Add default rule "header".
- Add default rule "unicode-ctrl".
- Add non-default rule "html-tags".
- Add SARIF v2.1.0 output with `--output sarif`.
- Add description of rules in output of `poexam rules`.
- Add options `short_factor` and `long_factor` to configure the length-ratio factor in rules "short" and "long" (default: 8, min: 2).

### Changed

- Display `poexam rules` output as tables.
- Report severity per diagnostic instead of per rule: remove Severity column from `poexam rules` output, filter diagnostics with `--severity`.
- Use severity "error" instead of "info" in rule "encoding".
- Use severity "warning" instead of "info" in rule "emails".
- Use severity "warning" instead of "info" in rule "paths".
- Use severity "warning" instead of "info" in rule "urls".
- Remove special-case condition for single-character strings in rules "short" and "long".

### Fixed

- Allow `+` in local part of an email.
- Allow emails and URLs inside angle brackets.
- Use only URLs with at least one dot inside in rule "urls".

## [0.0.9] - 2026-04-15

### Added

- Add default rules "emails", "punc-space-id" and "punc-space-str".
- Add non-default rules "compilation", "double-words", "noqa", "paths" and "urls".
- Add option `--punc-ignore-ellipsis` for rules "punc-start" and "punc-end".
- Add option `--path-msgfmt` for rule "compilation".

### Changed

- Report ellipsis differences by default in rules "punc-start" and "punc-end".
- Do not display empty translation in diagnostics produced by the "untranslated" rule.

### Fixed

- Add double quotes U+201C (left double quotation mark), U+201F (double high-reversed-9 quotation mark) and U+FF02 (fullwidth quotation mark) in rule "double-quotes".

## [0.0.8] - 2026-03-25

### Added

- Add option `--langs` to check spelling only for these languages.

### Fixed

- Display a specific message with `--rule-stats` when no errors are found.

## [0.0.7] - 2026-03-12

### Added

- Add support for configuration file "poexam.toml", add options `--config` and `--no-config`.
- Add support for format strings "python-format" and "python-brace-format".
- Add default rules "long" and "short".
- Add non-default rule "changed".

### Changed

- Rename rule "c-formats" to "formats".
- Ignore words containing digits and all-uppercase words of at least two characters in spelling rules.
- Add French "guillemets" in rule "double-quotes".

### Fixed

- Always exit with code 0 with `--output misspelled`.
- Consider apostrophe as part of word if found inside a word.
- Parse "noqa" in simple comments (lines starting with "# noqa").
- Fix error on unknown rules when using `--severity`.
- Remove leading "./" from file paths.

## [0.0.6] - 2026-02-09

### Added

- Add option `--rule-stats` to display rule statistics.
- Add pre-commit hook.
- Add special rule "default" to allow adding extra rules.
- Add output `misspelled` in `check` command to display only all misspelled words.
- Add option `--path-words` to specify a path to a directory containing files with list of words to add per language.

### Changed

- Rename parameter `--file-status` to `--file-stats`.

### Fixed

- Fix selection of rules when special rules are used.
- Use severity "Warning" when a dictionary is not found for a language.

## [0.0.5] - 2026-02-08

### Fixed

- Fix highlight of misspelled words.

## [0.0.4] - 2026-02-08

### Fixed

- Add special rule "spelling" in output of `poexam rules`.

## [0.0.3] - 2026-02-08

### Added

- Add non-default rules "spelling-ctxt", "spelling-id" and "spelling-str".
- Add special rule "spelling" to select all spelling rules.
- Add special rule "checks" to select all rules except fuzzy, obsolete and untranslated.

### Changed

- Use multiple threads to search PO files in directories.

### Fixed

- Fix detection of C formats in strings.
- Fix panic in case of invalid format.
- Skip C format strings in count of words and characters.
- Fix message when no files are checked.
- Sort file status by path (option `--file-status`).

## [0.0.2] - 2026-02-04

### Changed

- Change line number color to cyan in diagnostic output.

### Fixed

- Remove color from JSON output.
- Add field "highlights" (list of (start, end) positions in string).
- Add support for full-width, Arabic, Greek and Persian punctuation.
- Sort errors by filename to have a predictable order.

## [0.0.1] - 2026-02-02

### Added

- Publish initial release. 🎉
- Check PO files with 19 built-in rules.
- Display statistics: progress, count of messages, words, characters.

[Unreleased]: https://github.com/poexam/poexam/compare/v0.5.0...HEAD
[0.5.0]: https://github.com/poexam/poexam/compare/v0.4.0...v0.5.0
[0.4.0]: https://github.com/poexam/poexam/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/poexam/poexam/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/poexam/poexam/compare/v0.1.1...v0.2.0
[0.1.1]: https://github.com/poexam/poexam/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/poexam/poexam/compare/v0.0.12...v0.1.0
[0.0.12]: https://github.com/poexam/poexam/compare/v0.0.11...v0.0.12
[0.0.11]: https://github.com/poexam/poexam/compare/v0.0.10...v0.0.11
[0.0.10]: https://github.com/poexam/poexam/compare/v0.0.9...v0.0.10
[0.0.9]: https://github.com/poexam/poexam/compare/v0.0.8...v0.0.9
[0.0.8]: https://github.com/poexam/poexam/compare/v0.0.7...v0.0.8
[0.0.7]: https://github.com/poexam/poexam/compare/v0.0.6...v0.0.7
[0.0.6]: https://github.com/poexam/poexam/compare/v0.0.5...v0.0.6
[0.0.5]: https://github.com/poexam/poexam/compare/v0.0.4...v0.0.5
[0.0.4]: https://github.com/poexam/poexam/compare/v0.0.3...v0.0.4
[0.0.3]: https://github.com/poexam/poexam/compare/v0.0.2...v0.0.3
[0.0.2]: https://github.com/poexam/poexam/compare/v0.0.1...v0.0.2
[0.0.1]: https://github.com/poexam/poexam/releases/tag/v0.0.1
