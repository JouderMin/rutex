use std::collections::HashMap;

use super::FontError;

#[derive(Debug, Clone)]
pub(crate) struct Type1Font {
    font_name: String,
    glyphs: [bool; 256],
    #[allow(dead_code)] // Tests map glyph codes back to names.
    encoding: HashMap<u8, String>,
}

impl Type1Font {
    pub(crate) fn parse(bytes: &[u8]) -> Result<Self, FontError> {
        if bytes.len() < 6 || bytes[0] != 0x80 {
            return Err(FontError::new("missing PFB segment marker"));
        }

        let mut offset = 0;
        let mut header = Vec::new();
        let mut binary = Vec::new();
        let mut trailer = Vec::new();
        let mut saw_binary = false;
        let mut saw_eof = false;
        while offset < bytes.len() {
            if bytes.len() - offset < 2 || bytes[offset] != 0x80 {
                return Err(FontError::new("invalid PFB segment header"));
            }
            let segment_type = bytes[offset + 1];
            if segment_type == 3 {
                if bytes.len() - offset != 2 {
                    return Err(FontError::new(
                        "PFB EOF segment must contain only its marker",
                    ));
                }
                offset = bytes.len();
                saw_eof = true;
                break;
            }
            if bytes.len() - offset < 6 {
                return Err(FontError::new("invalid PFB segment header"));
            }
            let length = u32::from_le_bytes([
                bytes[offset + 2],
                bytes[offset + 3],
                bytes[offset + 4],
                bytes[offset + 5],
            ]) as usize;
            offset += 6;
            let end = offset
                .checked_add(length)
                .ok_or_else(|| FontError::new("PFB segment length overflows"))?;
            let data = bytes
                .get(offset..end)
                .ok_or_else(|| FontError::new("PFB segment extends past end of file"))?;
            offset = end;
            match segment_type {
                1 if saw_binary => trailer.extend_from_slice(data),
                1 => header.extend_from_slice(data),
                2 => {
                    saw_binary = true;
                    binary.extend_from_slice(data);
                }
                3 => unreachable!("EOF marker is handled before reading a length"),
                other => {
                    return Err(FontError::new(format!("unknown PFB segment type {other}")));
                }
            }
        }
        if !saw_binary || binary.is_empty() || !saw_eof || offset != bytes.len() {
            return Err(FontError::new(
                "PFB must contain header, binary data, trailer, and EOF segments",
            ));
        }
        let header_text = String::from_utf8_lossy(&header);
        let valid_header = header_text.lines().next().is_some_and(|line| {
            line.starts_with("%!PS-AdobeFont") || line.starts_with("%!FontType1-")
        });
        if !valid_header {
            return Err(FontError::new("PFB header is not a Type 1 font program"));
        }
        let font_name = parse_font_name(&header_text)?;
        let _ = parse_bbox(&header_text)?;
        let _ = parse_real_after(&header_text, "/ItalicAngle");
        let mut encoding = parse_encoding(&header_text);
        if encoding.is_empty() && header_text.contains("/Encoding StandardEncoding") {
            encoding = standard_encoding();
        }
        if encoding.is_empty() {
            return Err(FontError::new("PFB header has no built-in encoding"));
        }
        let mut glyphs = [false; 256];
        for &code in encoding.keys() {
            glyphs[usize::from(code)] = true;
        }

        Ok(Self {
            font_name,
            glyphs,
            encoding,
        })
    }

    pub(crate) fn font_name(&self) -> &str {
        &self.font_name
    }

    pub(crate) fn has_glyph(&self, code: u8) -> bool {
        self.glyphs[usize::from(code)]
    }

    #[cfg(test)]
    pub(crate) fn encoding_entries(&self) -> Vec<(u8, &str)> {
        let mut entries: Vec<_> = self
            .encoding
            .iter()
            .map(|(code, name)| (*code, name.as_str()))
            .collect();
        entries.sort_by_key(|(code, _)| *code);
        entries
    }
}

fn parse_font_name(header: &str) -> Result<String, FontError> {
    let position = header
        .find("/FontName")
        .ok_or_else(|| FontError::new("PFB header is missing /FontName"))?;
    let rest = header[position + "/FontName".len()..].trim_start();
    let rest = rest.strip_prefix('/').unwrap_or(rest);
    let name: String = rest
        .chars()
        .take_while(|character| !character.is_whitespace())
        .collect();
    if name.is_empty() {
        return Err(FontError::new("PFB /FontName is empty"));
    }
    Ok(name)
}

fn parse_bbox(header: &str) -> Result<[i32; 4], FontError> {
    let position = header
        .find("/FontBBox")
        .ok_or_else(|| FontError::new("PFB header is missing /FontBBox"))?;
    let rest = header[position + "/FontBBox".len()..].trim_start();
    let rest = rest
        .strip_prefix('{')
        .ok_or_else(|| FontError::new("PFB /FontBBox is malformed"))?;
    let end = rest
        .find('}')
        .ok_or_else(|| FontError::new("PFB /FontBBox is unterminated"))?;
    let numbers: Vec<i32> = rest[..end]
        .split_whitespace()
        .map(|part| {
            part.parse::<i32>()
                .map_err(|_| FontError::new("PFB /FontBBox contains a non-integer"))
        })
        .collect::<Result<_, _>>()?;
    numbers
        .try_into()
        .map_err(|_| FontError::new("PFB /FontBBox must contain four numbers"))
}

fn parse_real_after(header: &str, key: &str) -> Option<f64> {
    let position = header.find(key)?;
    let rest = header[position + key.len()..].trim_start();
    let token = rest.split_whitespace().next()?;
    token.parse().ok()
}

fn parse_encoding(header: &str) -> HashMap<u8, String> {
    let mut encoding = HashMap::new();
    for line in header.lines() {
        let mut parts = line.split_whitespace();
        if parts.next() != Some("dup") {
            continue;
        }
        let Some(code) = parts.next().and_then(|value| value.parse::<u16>().ok()) else {
            continue;
        };
        let Some(name) = parts.next().and_then(|value| value.strip_prefix('/')) else {
            continue;
        };
        if parts.next() == Some("put") && code <= 255 {
            encoding.insert(code as u8, name.to_owned());
        }
    }
    encoding
}

fn standard_encoding() -> HashMap<u8, String> {
    let mut encoding = HashMap::new();
    let mut add = |code: u8, name: &str| {
        encoding.insert(code, name.to_owned());
    };
    for code in b'A'..=b'Z' {
        add(code, &char::from(code).to_string());
    }
    for code in b'a'..=b'z' {
        add(code, &char::from(code).to_string());
    }
    for (code, name) in [
        (32, "space"),
        (33, "exclam"),
        (34, "quotedbl"),
        (35, "numbersign"),
        (36, "dollar"),
        (37, "percent"),
        (38, "ampersand"),
        (39, "quoteright"),
        (40, "parenleft"),
        (41, "parenright"),
        (42, "asterisk"),
        (43, "plus"),
        (44, "comma"),
        (45, "hyphen"),
        (46, "period"),
        (47, "slash"),
        (48, "zero"),
        (49, "one"),
        (50, "two"),
        (51, "three"),
        (52, "four"),
        (53, "five"),
        (54, "six"),
        (55, "seven"),
        (56, "eight"),
        (57, "nine"),
        (58, "colon"),
        (59, "semicolon"),
        (60, "less"),
        (61, "equal"),
        (62, "greater"),
        (63, "question"),
        (64, "at"),
        (91, "bracketleft"),
        (92, "backslash"),
        (93, "bracketright"),
        (94, "asciicircum"),
        (95, "underscore"),
        (96, "quoteleft"),
        (123, "braceleft"),
        (124, "bar"),
        (125, "braceright"),
        (126, "asciitilde"),
        (161, "exclamdown"),
        (162, "cent"),
        (163, "sterling"),
        (164, "fraction"),
        (165, "yen"),
        (166, "florin"),
        (167, "section"),
        (168, "currency"),
        (169, "quotesingle"),
        (170, "quotedblleft"),
        (171, "guillemotleft"),
        (172, "guilsinglleft"),
        (173, "guilsinglright"),
        (174, "fi"),
        (175, "fl"),
        (177, "endash"),
        (178, "dagger"),
        (179, "daggerdbl"),
        (180, "periodcentered"),
        (182, "paragraph"),
        (183, "bullet"),
        (184, "quotesinglbase"),
        (185, "quotedblbase"),
        (186, "quotedblright"),
        (187, "guillemotright"),
        (188, "ellipsis"),
        (189, "perthousand"),
        (191, "questiondown"),
        (193, "grave"),
        (194, "acute"),
        (195, "circumflex"),
        (196, "tilde"),
        (197, "macron"),
        (198, "breve"),
        (199, "dotaccent"),
        (200, "dieresis"),
        (202, "ring"),
        (203, "cedilla"),
        (205, "hungarumlaut"),
        (206, "ogonek"),
        (207, "caron"),
        (208, "emdash"),
        (225, "AE"),
        (227, "ordfeminine"),
        (232, "Lslash"),
        (233, "Oslash"),
        (234, "OE"),
        (235, "ordmasculine"),
        (241, "ae"),
        (245, "dotlessi"),
        (248, "lslash"),
        (249, "oslash"),
        (250, "oe"),
        (251, "germandbls"),
    ] {
        add(code, name);
    }
    encoding
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pfb(segments: &[(u8, &[u8])]) -> Vec<u8> {
        let mut output = Vec::new();
        for (kind, data) in segments {
            output.push(0x80);
            output.push(*kind);
            if *kind == 3 {
                continue;
            }
            output.extend_from_slice(&(data.len() as u32).to_le_bytes());
            output.extend_from_slice(data);
        }
        output
    }

    #[test]
    fn parses_segments_and_key_metadata() {
        let clear = b"%!PS-AdobeFont-1.0\n/FontName /TEST def\n/FontBBox {0 -10 500 700} def\n/ItalicAngle -12 def\n/Encoding 256 array\ndup 65 /A put\ndup 66 /B put\n";
        let bytes = pfb(&[(1, clear), (2, b"binary"), (1, b"trailer"), (3, b"")]);

        let font = Type1Font::parse(&bytes).unwrap();

        assert_eq!(font.font_name(), "TEST");
        assert!(font.encoding_entries().contains(&(65, "A")));
    }

    #[test]
    fn parses_fonttype1_header_with_standard_encoding() {
        let clear = b"%!FontType1-1.0: TEST 0.3\n/FontName /TEST def\n/FontBBox {0 -10 500 700} def\n/Encoding StandardEncoding def\n";
        let bytes = pfb(&[(1, clear), (2, b"binary"), (1, b"trailer"), (3, b"")]);

        let font = Type1Font::parse(&bytes).unwrap();

        assert_eq!(font.font_name(), "TEST");
        assert!(font.has_glyph(b'A'));
        assert!(font.has_glyph(b'0'));
        assert!(font.encoding_entries().contains(&(65, "A")));
        assert!(font.encoding_entries().contains(&(39, "quoteright")));
    }

    #[test]
    fn rejects_truncated_or_empty_pfb() {
        assert!(Type1Font::parse(b"not a pfb").is_err());
        assert!(Type1Font::parse(&pfb(&[(1, b"%!PS-AdobeFont")])).is_err());
    }
}
