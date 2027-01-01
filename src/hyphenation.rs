//! Knuth-Liang pattern hyphenation.
//!
//! The engine starts with no pattern dictionary. Formats install patterns with
//! \patterns and exceptions with \hyphenation; tests load a checked-in copy
//! of Plain TeX's English table explicitly.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

use rustc_hash::FxHashMap;

#[derive(Debug, Clone, Default)]
struct TrieNode {
    children: [u32; 27],
    weights: Option<Box<[u8]>>,
}

#[derive(Debug, Clone)]
pub(crate) struct HyphenationPatterns {
    trie: Arc<Vec<TrieNode>>,
    generation: u64,
}

impl HyphenationPatterns {
    fn empty() -> Self {
        Self {
            trie: Arc::new(vec![TrieNode::default()]),
            generation: next_generation(),
        }
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }
}

fn next_generation() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Pattern and exception state used while building paragraphs.
#[derive(Debug, Clone, Default)]
pub(crate) struct Hyphenator {
    dictionaries: HashMap<i32, Dictionary>,
}

#[derive(Debug, Clone)]
struct Dictionary {
    patterns: HyphenationPatterns,
    exceptions: Arc<HashMap<String, Vec<usize>>>,
}

impl Dictionary {
    fn new() -> Self {
        Self {
            patterns: HyphenationPatterns::empty(),
            exceptions: Arc::new(HashMap::new()),
        }
    }
}

impl Hyphenator {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Adds patterns to the active dictionary.
    #[cfg(test)]
    pub(crate) fn add_patterns<I, S>(&mut self, patterns: I) -> Result<(), String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.add_patterns_for_language(0, patterns)
    }

    /// Adds patterns to one language dictionary.
    pub(crate) fn add_patterns_for_language<I, S>(
        &mut self,
        language: i32,
        patterns: I,
    ) -> Result<(), String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let dictionary = self
            .dictionaries
            .entry(language)
            .or_insert_with(Dictionary::new);
        let trie = Arc::make_mut(&mut dictionary.patterns.trie);
        for pattern in patterns {
            insert_pattern(trie, pattern.as_ref())?;
        }
        dictionary.patterns.generation = next_generation();
        Ok(())
    }

    /// Installs a lower-case exception. Positions are counts of letters
    /// before each permissible break; an empty list forbids all breaks.
    #[cfg(test)]
    pub(crate) fn set_exception(&mut self, word: String, points: Vec<usize>) {
        self.set_exception_for_language(0, word, points);
    }

    /// Installs an exception in one language dictionary.
    pub(crate) fn set_exception_for_language(
        &mut self,
        language: i32,
        word: String,
        points: Vec<usize>,
    ) {
        let dictionary = self
            .dictionaries
            .entry(language)
            .or_insert_with(Dictionary::new);
        Arc::make_mut(&mut dictionary.exceptions).insert(word, points);
    }

    /// Returns a cheap snapshot of one language dictionary.
    pub(crate) fn snapshot_for_language(
        &self,
        language: i32,
    ) -> (HyphenationPatterns, Arc<HashMap<String, Vec<usize>>>) {
        self.dictionaries.get(&language).map_or_else(
            || (HyphenationPatterns::empty(), Arc::new(HashMap::new())),
            |dictionary| {
                (
                    dictionary.patterns.clone(),
                    Arc::clone(&dictionary.exceptions),
                )
            },
        )
    }

    /// Returns byte offsets after which a run of font codes may be broken.
    #[cfg(test)]
    pub(crate) fn break_positions(
        &self,
        codes: &[u8],
        left_min: usize,
        right_min: usize,
    ) -> Vec<usize> {
        let (patterns, exceptions) = self.snapshot_for_language(0);
        break_positions_with_dictionary(codes, left_min, right_min, &patterns, &exceptions)
    }

    #[cfg(test)]
    pub(crate) fn hyphenate(&self, word: &[u8], left_min: usize, right_min: usize) -> Vec<usize> {
        self.break_positions(word, left_min, right_min)
    }

    #[cfg(test)]
    pub(crate) fn plain_test_fixture() -> Self {
        const PLAIN_HYPHEN: &str = include_str!("../tests/fixtures/hyphen.tex");
        let source = strip_comments(PLAIN_HYPHEN);
        let patterns = section(&source, "\\patterns")
            .expect("Plain test fixture has \\patterns")
            .split_ascii_whitespace();
        let mut hyphenator = Hyphenator::new();
        hyphenator
            .add_patterns(patterns)
            .expect("Plain test patterns are valid");
        for word in section(&source, "\\hyphenation")
            .expect("Plain test fixture has \\hyphenation")
            .split_ascii_whitespace()
        {
            let (key, points) = rutex_macros::hyphenation::normalize_exception(word)
                .expect("Plain test exceptions are valid");
            hyphenator.set_exception(key, points);
        }
        hyphenator
    }
}

pub(crate) fn break_positions_with_dictionary(
    codes: &[u8],
    left_min: usize,
    right_min: usize,
    patterns: &HyphenationPatterns,
    exceptions: &HashMap<String, Vec<usize>>,
) -> Vec<usize> {
    let mut positions = Vec::new();
    let mut start = 0;
    while start < codes.len() {
        if !codes[start].is_ascii_alphabetic() {
            start += 1;
            continue;
        }
        let mut end = start + 1;
        while end < codes.len() && codes[end].is_ascii_alphabetic() {
            end += 1;
        }
        let word = &codes[start..end];
        let mut stack = [0_u8; 64];
        let owned;
        let lower = if word.len() <= stack.len() {
            for (slot, &byte) in stack.iter_mut().zip(word) {
                *slot = byte.to_ascii_lowercase();
            }
            &stack[..word.len()]
        } else {
            owned = word.iter().map(u8::to_ascii_lowercase).collect::<Vec<_>>();
            &owned
        };
        let key = std::str::from_utf8(lower).expect("hyphenation keys are ASCII");
        let mut push = |point: usize| {
            if point >= left_min && word.len().saturating_sub(point) >= right_min {
                positions.push(start + point);
            }
        };
        if let Some(points) = exceptions.get(key) {
            for &point in points {
                push(point);
            }
        } else {
            for &point in
                dictionary_points(pattern_trie(patterns), patterns.generation, lower).iter()
            {
                push(point);
            }
        }
        start = end;
    }
    positions
}

fn pattern_trie(patterns: &HyphenationPatterns) -> &[TrieNode] {
    patterns.trie.as_slice()
}

fn dictionary_points(trie: &[TrieNode], generation: u64, lower: &[u8]) -> Arc<[usize]> {
    type PatternCache = FxHashMap<(u64, Box<[u8]>), Arc<[usize]>>;
    static CACHE: OnceLock<RwLock<PatternCache>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| RwLock::new(FxHashMap::default()));
    let key = (generation, lower.to_vec().into_boxed_slice());
    if let Some(points) = cache.read().expect("hyphenation cache lock").get(&key) {
        return Arc::clone(points);
    }
    let points: Arc<[usize]> = Arc::from(pattern_points(trie, lower));
    cache
        .write()
        .expect("hyphenation cache lock")
        .insert(key, Arc::clone(&points));
    points
}

fn letter_index(byte: u8) -> Option<usize> {
    match byte {
        b'.' => Some(0),
        b'a'..=b'z' => Some(usize::from(byte - b'a') + 1),
        _ => None,
    }
}

fn insert_pattern(trie: &mut Vec<TrieNode>, pattern: &str) -> Result<(), String> {
    if pattern.is_empty() {
        return Err("empty hyphenation pattern".to_owned());
    }
    let mut node = 0usize;
    let mut weights = Vec::new();
    let mut pending_digit = None;
    for byte in pattern.bytes() {
        if byte.is_ascii_digit() {
            if pending_digit.is_some() {
                return Err(format!("pattern {pattern:?} has consecutive digits"));
            }
            pending_digit = Some(byte - b'0');
            continue;
        }
        weights.push(pending_digit.take().unwrap_or(0));
        let index = letter_index(byte.to_ascii_lowercase())
            .ok_or_else(|| format!("invalid hyphenation pattern {pattern:?}"))?;
        let child = trie[node].children[index];
        node = if child == 0 {
            trie.push(TrieNode::default());
            let new_node = (trie.len() - 1) as u32;
            trie[node].children[index] = new_node;
            new_node as usize
        } else {
            child as usize
        };
    }
    weights.push(pending_digit.unwrap_or(0));
    trie[node].weights = Some(weights.into_boxed_slice());
    Ok(())
}

fn pattern_points(trie: &[TrieNode], word: &[u8]) -> Vec<usize> {
    let mut letters = Vec::with_capacity(word.len() + 2);
    letters.push(b'.');
    letters.extend_from_slice(word);
    letters.push(b'.');
    let mut scores = vec![0u8; letters.len() + 1];

    for start in 0..letters.len() {
        let mut node = 0usize;
        for &byte in &letters[start..] {
            let Some(index) = letter_index(byte) else {
                break;
            };
            let child = trie[node].children[index];
            if child == 0 {
                break;
            }
            node = child as usize;
            if let Some(weights) = &trie[node].weights {
                let target = &mut scores[start..start + weights.len()];
                for (score, &weight) in target.iter_mut().zip(weights.iter()) {
                    *score = (*score).max(weight);
                }
            }
        }
    }

    (1..word.len())
        .filter(|&point| scores[point + 1] % 2 == 1)
        .collect()
}

#[cfg(test)]
fn strip_comments(source: &str) -> String {
    let mut cleaned = String::with_capacity(source.len());
    for line in source.lines() {
        let code = line.split_once('%').map_or(line, |(before, _)| before);
        cleaned.push_str(code);
        cleaned.push('\n');
    }
    cleaned
}

#[cfg(test)]
fn section<'a>(source: &'a str, command: &str) -> Option<&'a str> {
    let command_start = source.find(command)?;
    let after_command = &source[command_start + command.len()..];
    let open = after_command.find('{')?;
    let body = &after_command[open + 1..];
    let close = body.find('}')?;
    Some(&body[..close])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn points(word: &str, left: usize, right: usize) -> Vec<usize> {
        Hyphenator::plain_test_fixture().hyphenate(word.as_bytes(), left, right)
    }

    fn markup(word: &str, left: usize, right: usize) -> String {
        let points = points(word, left, right);
        let mut output = String::new();
        for (index, byte) in word.bytes().enumerate() {
            if points.contains(&index) {
                output.push('-');
            }
            output.push(char::from(byte));
        }
        output
    }

    #[test]
    fn new_hyphenator_has_no_preset_dictionary() {
        assert!(
            Hyphenator::new()
                .break_positions(b"hyphenation", 2, 3)
                .is_empty()
        );
    }

    #[test]
    fn patterns_are_installed_explicitly() {
        let mut hyphenator = Hyphenator::new();
        hyphenator.add_patterns(["a1b"]).unwrap();
        assert_eq!(hyphenator.break_positions(b"abcd", 1, 1), [1]);

        let mut replacement = Hyphenator::new();
        replacement.add_patterns(["c1d"]).unwrap();
        assert!(replacement.break_positions(b"abcd", 1, 1).contains(&3));
    }

    #[test]
    fn matches_plain_tex_english_hyphenation_points() {
        for (word, expected) in [
            ("office", "of-fice"),
            ("photograph", "pho-to-graph"),
            ("hyphenation", "hy-phen-ation"),
            ("computer", "com-puter"),
            ("different", "dif-fer-ent"),
            ("difficult", "dif-fi-cult"),
            ("international", "in-ter-na-tional"),
            ("extraordinary", "ex-traor-di-nary"),
            ("associate", "as-so-ciate"),
            ("present", "present"),
            ("first", "first"),
        ] {
            assert_eq!(markup(word, 2, 3), expected, "{word}");
        }
    }

    #[test]
    fn honors_minimum_lengths_case_insensitivity_and_exceptions() {
        let hyphenator = Hyphenator::plain_test_fixture();
        assert_eq!(hyphenator.hyphenate(b"hyphenation", 6, 4), [6]);

        let mut hyphenator = Hyphenator::plain_test_fixture();
        hyphenator.set_exception("computer".to_owned(), vec![3]);
        hyphenator.set_exception("project".to_owned(), Vec::new());
        assert_eq!(hyphenator.hyphenate(b"computer", 2, 3), [3]);
        assert!(hyphenator.hyphenate(b"project", 2, 3).is_empty());
    }

    #[test]
    fn custom_exceptions_replace_dictionary_points() {
        let mut hyphenator = Hyphenator::plain_test_fixture();
        assert!(hyphenator.hyphenate(b"hyphenation", 2, 3).contains(&6));

        hyphenator.set_exception("hyphenation".to_owned(), vec![3]);
        assert_eq!(hyphenator.hyphenate(b"hyphenation", 2, 3), [3]);

        hyphenator.set_exception("hyphenation".to_owned(), Vec::new());
        assert!(hyphenator.hyphenate(b"hyphenation", 2, 3).is_empty());
    }

    #[test]
    fn finds_breaks_inside_mixed_character_runs() {
        let positions =
            Hyphenator::plain_test_fixture().break_positions(b"a (hyphenation), office!", 2, 3);
        assert_eq!(positions, [5, 9, 19]);
    }
}
