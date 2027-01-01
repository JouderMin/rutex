//! Validation for TeX `\hyphenation` exception words.

/// Validates and normalizes one whitespace-delimited `\hyphenation` word.
///
/// The returned key is lower-case ASCII and the positions count letters before
/// each permitted break.
pub fn normalize_exception(word: &str) -> Result<(String, Vec<usize>), String> {
    if word.starts_with('-') || word.ends_with('-') {
        return Err("exception must start and end with a letter".to_owned());
    }
    let lower = word.to_ascii_lowercase();
    let mut key = String::new();
    let mut points = Vec::new();
    let mut after_hyphen = false;
    for byte in lower.bytes() {
        match byte {
            b'a'..=b'z' => {
                key.push(char::from(byte));
                after_hyphen = false;
            }
            b'-' if !key.is_empty() && !after_hyphen => {
                points.push(key.len());
                after_hyphen = true;
            }
            b'-' => return Err("misplaced hyphen".to_owned()),
            _ => return Err("only ASCII letters and hyphens are allowed".to_owned()),
        }
    }
    if key.is_empty() || after_hyphen {
        return Err("exception must start and end with a letter".to_owned());
    }
    Ok((key, points))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_and_normalizes_exception_spelling() {
        assert_eq!(
            normalize_exception("As-so-ciate"),
            Ok(("associate".to_owned(), vec![2, 4]))
        );
        assert!(normalize_exception("-word").is_err());
        assert!(normalize_exception("word-").is_err());
        assert!(normalize_exception("word--part").is_err());
        assert!(normalize_exception("word2").is_err());
    }
}
