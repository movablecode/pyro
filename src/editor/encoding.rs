//! ed-08: file encoding + line-ending detection, conversion, and save-time
//! re-encoding. Pure (no editor state): the Buffer stores decoded text and a
//! target `Encoding`, and `save` writes `encode(text, encoding)` so a file is
//! never silently rewritten in a different encoding than it was read as.
//!
//! Encodings: UTF-8, UTF-8 with BOM, UTF-16LE/BE (BOM written on save), and
//! EUC-KR. EUC-KR uses a generated KS X 1001 lookup asset (dense u16 LE table,
//! byte pair 0xA2A1..0xFEFE -> Unicode BMP or 0=unmapped); the mapping is a
//! bijection, so valid EUC-KR files round-trip byte-for-byte. Unencodable
//! characters become b'?' (documented, same approach as encoding_rs).

use std::sync::OnceLock;

/// KS X 1001 / EUC-KR two-byte table: index = (lead - 0xA2) * 94 + (trail - 0xA1),
/// value = Unicode scalar (all EUC-KR chars are BMP), 0 = unmapped.
/// Generated from the canonical codec; 93 leads x 94 trails of u16 LE.
static EUC_KR_U16: &[u8] = include_bytes!("../../assets/euc_kr.bin");

const UTF8_BOM: &[u8] = &[0xEF, 0xBB, 0xBF];
const UTF16_LE_BOM: [u8; 2] = [0xFF, 0xFE];
const UTF16_BE_BOM: [u8; 2] = [0xFE, 0xFF];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Encoding {
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
    EucKr,
    /// Binary/unknown bytes: decoded lossily, saved back as raw UTF-8 bytes.
    Unknown,
}

impl Encoding {
    pub fn label(self) -> &'static str {
        match self {
            Encoding::Utf8 => "UTF-8",
            Encoding::Utf8Bom => "UTF-8 BOM",
            Encoding::Utf16Le => "UTF-16LE",
            Encoding::Utf16Be => "UTF-16BE",
            Encoding::EucKr => "EUC-KR",
            Encoding::Unknown => "BINARY",
        }
    }

    /// Click-to-convert cycle order (status-bar click cycles through targets).
    pub fn next_in_cycle(self) -> Encoding {
        match self {
            Encoding::Utf8 => Encoding::Utf8Bom,
            Encoding::Utf8Bom => Encoding::Utf16Le,
            Encoding::Utf16Le => Encoding::Utf16Be,
            Encoding::Utf16Be => Encoding::EucKr,
            Encoding::EucKr | Encoding::Unknown => Encoding::Utf8,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LineEnding {
    Lf,
    CrLf,
}

impl LineEnding {
    // h-02b: label/detect used by cfg(test) proofs only (encoding round-trips).
    #[cfg(test)]
    pub fn label(self) -> &'static str {
        match self {
            LineEnding::Lf => "LF",
            LineEnding::CrLf => "CRLF",
        }
    }

    /// Decide by the first newline in the text; files without newlines default to LF.
    #[cfg(test)]
    pub fn detect(text: &str) -> LineEnding {
        match text.find('\n') {
            Some(0) => LineEnding::Lf,
            Some(i) => {
                if text.as_bytes()[i - 1] == b'\r' {
                    LineEnding::CrLf
                } else {
                    LineEnding::Lf
                }
            }
            None => LineEnding::Lf,
        }
    }

    /// Normalize every newline to this ending (lone \r is treated as a newline).
    pub fn convert(self, text: &str) -> String {
        let lf = text.replace("\r\n", "\n").replace('\r', "\n");
        match self {
            LineEnding::Lf => lf,
            LineEnding::CrLf => lf.replace('\n', "\r\n"),
        }
    }
}

fn euc_kr_lookup(lead: u8, trail: u8) -> u16 {
    if !(0xA2..=0xFE).contains(&lead) || !(0xA1..=0xFE).contains(&trail) {
        return 0;
    }
    let idx = ((lead as usize - 0xA2) * 94 + (trail as usize - 0xA1)) * 2;
    if idx + 1 >= EUC_KR_U16.len() {
        return 0;
    }
    u16::from_le_bytes([EUC_KR_U16[idx], EUC_KR_U16[idx + 1]])
}

/// Unicode -> EUC-KR byte pair, sorted by codepoint for binary search.
fn euc_kr_reverse() -> &'static Vec<(u16, [u8; 2])> {
    static REV: OnceLock<Vec<(u16, [u8; 2])>> = OnceLock::new();
    REV.get_or_init(|| {
        let mut v = Vec::with_capacity(8192);
        for lead in 0xA2u16..0xFF {
            for trail in 0xA1u16..0xFF {
                let cp = euc_kr_lookup(lead as u8, trail as u8);
                if cp != 0 {
                    v.push((cp, [lead as u8, trail as u8]));
                }
            }
        }
        v.sort_unstable_by_key(|(cp, _)| *cp);
        v.dedup_by_key(|(cp, _)| *cp); // table is bijective; defensive
        v
    })
}

/// True when every byte is ASCII or a *mapped* EUC-KR pair.
fn looks_like_euc_kr(bytes: &[u8]) -> bool {
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b < 0x80 {
            i += 1;
        } else if i + 1 < bytes.len() && euc_kr_lookup(b, bytes[i + 1]) != 0 {
            i += 2;
        } else {
            return false;
        }
    }
    // Pure-ASCII is indistinguishable: let detect() call it UTF-8 first.
    bytes.iter().any(|b| *b >= 0x80)
}

/// Detect from raw file bytes: BOMs win, then strict UTF-8, then EUC-KR-shaped
/// bytes, else Unknown (binary).
pub fn detect(bytes: &[u8]) -> Encoding {
    if bytes.starts_with(&UTF16_BE_BOM) {
        return Encoding::Utf16Be;
    }
    // Guard the LE BOM against UTF-32LE (FF FE 00 00), which is unsupported.
    if bytes.starts_with(&UTF16_LE_BOM) {
        if bytes.starts_with(&[0xFF, 0xFE, 0x00, 0x00]) {
            return Encoding::Unknown; // UTF-32 not supported -> treat as binary
        }
        return Encoding::Utf16Le;
    }
    if bytes.starts_with(UTF8_BOM) {
        return Encoding::Utf8Bom;
    }
    if std::str::from_utf8(bytes).is_ok() {
        return Encoding::Utf8;
    }
    if looks_like_euc_kr(bytes) {
        return Encoding::EucKr;
    }
    Encoding::Unknown
}

fn decode_utf16(bytes: &[u8], le: bool) -> String {
    let mut units = Vec::with_capacity(bytes.len() / 2);
    // h-02c2: const-N as_chunks: a trailing odd byte (a truncated UTF-16
    // stream) is the remainder and is dropped, exactly as chunks_exact did.
    for c in bytes.as_chunks::<2>().0 {
        units.push(if le {
            u16::from_le_bytes(*c)
        } else {
            u16::from_be_bytes(*c)
        });
    }
    String::from_utf16_lossy(&units)
}

pub fn decode(bytes: &[u8], enc: Encoding) -> String {
    match enc {
        Encoding::Utf8 => String::from_utf8_lossy(bytes).into_owned(),
        Encoding::Utf8Bom => String::from_utf8_lossy(bytes.strip_prefix(UTF8_BOM).unwrap_or(bytes)).into_owned(),
        Encoding::Utf16Le => {
            let body = bytes.strip_prefix(&UTF16_LE_BOM).unwrap_or(bytes);
            decode_utf16(body, true)
        }
        Encoding::Utf16Be => {
            let body = bytes.strip_prefix(&UTF16_BE_BOM).unwrap_or(bytes);
            decode_utf16(body, false)
        }
        Encoding::Unknown => String::from_utf8_lossy(bytes).into_owned(),
        Encoding::EucKr => {
            let mut out = String::with_capacity(bytes.len());
            let mut i = 0;
            while i < bytes.len() {
                let b = bytes[i];
                if b < 0x80 {
                    out.push(b as char);
                    i += 1;
                } else if i + 1 < bytes.len() {
                    match euc_kr_lookup(b, bytes[i + 1]) {
                        0 => out.push('\u{FFFD}'),
                        cp => match char::from_u32(cp as u32) {
                            Some(c) => out.push(c),
                            None => out.push('\u{FFFD}'),
                        },
                    }
                    i += 2;
                } else {
                    out.push('\u{FFFD}');
                    i += 1;
                }
            }
            out
        }
    }
}

pub fn encode(text: &str, enc: Encoding) -> Vec<u8> {
    match enc {
        Encoding::Utf8 | Encoding::Unknown => text.as_bytes().to_vec(),
        Encoding::Utf8Bom => {
            let mut v = Vec::with_capacity(UTF8_BOM.len() + text.len());
            v.extend_from_slice(UTF8_BOM);
            v.extend_from_slice(text.as_bytes());
            v
        }
        Encoding::Utf16Le => {
            let mut v = Vec::with_capacity(2 + text.len() * 3);
            v.extend_from_slice(&UTF16_LE_BOM);
            for u in text.encode_utf16() {
                v.extend_from_slice(&u.to_le_bytes());
            }
            v
        }
        Encoding::Utf16Be => {
            let mut v = Vec::with_capacity(2 + text.len() * 3);
            v.extend_from_slice(&UTF16_BE_BOM);
            for u in text.encode_utf16() {
                v.extend_from_slice(&u.to_be_bytes());
            }
            v
        }
        Encoding::EucKr => {
            let rev = euc_kr_reverse();
            let mut v = Vec::with_capacity(text.len());
            for ch in text.chars() {
                if ch.is_ascii() {
                    v.push(ch as u8);
                } else {
                    match rev.binary_search_by_key(&(ch as u16), |(cp, _)| *cp) {
                        Ok(i) => v.extend_from_slice(&rev[i].1),
                        Err(_) => v.push(b'?'), // unmappable
                    }
                }
            }
            v
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // "한국어 시험 Pyro" encoded as EUC-KR (fixture bytes, not codec-generated).
    const EUC_KR_FIXTURE: &[u8] =
        &[0xC7, 0xD1, 0xB1, 0xB9, 0xBE, 0xEE, 0x20, 0xBD, 0xC3, 0xC7, 0xE8, 0x20, 0x50, 0x79, 0x72, 0x6F];
    const EUC_KR_TEXT: &str = "한국어 시험 Pyro";

    #[test]
    fn test_detect_boms_and_plain() {
        assert_eq!(detect(b"hello\n"), Encoding::Utf8);
        assert_eq!(detect(&[0xEF, 0xBB, 0xBF, b'h', 0]), Encoding::Utf8Bom);
        assert_eq!(detect(&[0xFF, 0xFE, b'h', 0]), Encoding::Utf16Le);
        assert_eq!(detect(&[0xFE, 0xFF, 0, b'h']), Encoding::Utf16Be);
        assert_eq!(detect(&[0xFF, 0xFE, 0x00, 0x00, 1, 0, 0, 0]), Encoding::Unknown);
        assert_eq!(detect(EUC_KR_FIXTURE), Encoding::EucKr);
        // Invalid UTF-8 that is not EUC-KR-shaped (NULs + unpaired 0xFF lead).
        assert_eq!(detect(&[0x00, 0xFF, 0x80, 0x41]), Encoding::Unknown);
    }

    #[test]
    fn test_utf8_bom_round_trip_strips_bom_from_text() {
        let bytes = [UTF8_BOM, "한글\n".as_bytes()].concat();
        let enc = detect(&bytes);
        assert_eq!(enc, Encoding::Utf8Bom);
        let text = decode(&bytes, enc);
        assert!(!text.starts_with('\u{FEFF}'), "BOM must not leak into the buffer text");
        assert_eq!(text, "한글\n");
        assert_eq!(encode(&text, enc), bytes); // save keeps the BOM
    }

    #[test]
    fn test_utf16le_detect_decode_encode() {
        let text = "Pyro 한글\n";
        let mut bytes = vec![0xFF, 0xFE];
        for u in text.encode_utf16() {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        assert_eq!(detect(&bytes), Encoding::Utf16Le);
        assert_eq!(&decode(&bytes, Encoding::Utf16Le), text);
        assert_eq!(encode(text, Encoding::Utf16Le), bytes);
    }

    #[test]
    fn test_utf16be_detect_decode_encode_and_emoji() {
        let text = "한글😀\n"; // surrogate pair must survive
        let mut bytes = vec![0xFE, 0xFF];
        for u in text.encode_utf16() {
            bytes.extend_from_slice(&u.to_be_bytes());
        }
        assert_eq!(detect(&bytes), Encoding::Utf16Be);
        assert_eq!(&decode(&bytes, Encoding::Utf16Be), text);
        assert_eq!(encode(text, Encoding::Utf16Be), bytes);
        // Odd-length body decodes lossily without panicking.
        assert_eq!(decode(&[0xFE, 0xFF, 0xD5, 0x5C, 0x00], Encoding::Utf16Be), "한");
    }

    #[test]
    fn test_euc_kr_fixture_round_trip() {
        assert_eq!(decode(EUC_KR_FIXTURE, Encoding::EucKr), EUC_KR_TEXT);
        assert_eq!(encode(EUC_KR_TEXT, Encoding::EucKr), EUC_KR_FIXTURE);
        // Byte-exact save for every *mapped* pair: decode -> encode is the identity.
        let all: Vec<u8> = (0xA2u16..0xFF)
            .flat_map(|l| (0xA1u16..0xFF).map(move |t| (l as u8, t as u8)))
            .filter(|(l, t)| euc_kr_lookup(*l, *t) != 0)
            .flat_map(|(l, t)| vec![l, t])
            .collect();
        let text = decode(&all, Encoding::EucKr);
        assert_eq!(encode(&text, Encoding::EucKr), all);
    }

    #[test]
    fn test_euc_kr_unmappable_is_question_mark() {
        // U+D55C 한 is EUC-KR 0xC7D1; ASCII passes through.
        assert_eq!(encode("X한Y", Encoding::EucKr), vec![b'X', 0xC7, 0xD1, b'Y']);
        // Cyrillic/Greek ARE in KS X 1001's symbol zones (mappable); combining
        // marks and astral emoji are not -> '?' (never a silent UTF-8 write).
        assert_eq!(encode("\u{0301}", Encoding::EucKr), b"?");
        assert_eq!(encode("абв", Encoding::EucKr), vec![0xAC, 0xD1, 0xAC, 0xD2, 0xAC, 0xD3]);
        assert_eq!(encode("😀", Encoding::EucKr), b"?");
    }

    #[test]
    fn test_euc_kr_invalid_bytes_decode_to_replacement() {
        // Unmapped pair (0xA2E8 is a hole in KS X 1001) and a trailing odd high byte.
        assert_eq!(decode(&[0xA2, 0xE8, b'a'], Encoding::EucKr), "\u{FFFD}a");
        assert_eq!(decode(&[b'a', 0xC7], Encoding::EucKr), "a\u{FFFD}");
        // Full-width A (0xA3 0xC1) is mapped: U+FF21.
        assert_eq!(decode(&[0xA3, 0xC1], Encoding::EucKr), "\u{FF21}");
        // 0xA2A1 is a mapped symbol (U+21D2), not a hole.
        assert_eq!(decode(&[0xA2, 0xA1], Encoding::EucKr), "\u{21D2}");
    }

    #[test]
    fn test_line_ending_detect_and_convert() {
        assert_eq!(LineEnding::detect("a\r\nb\n"), LineEnding::CrLf); // first newline decides
        assert_eq!(LineEnding::detect("a\nb\r\n"), LineEnding::Lf);
        assert_eq!(LineEnding::detect("no newline"), LineEnding::Lf);
        assert_eq!(LineEnding::CrLf.convert("a\r\nb\nc\r\n"), "a\r\nb\r\nc\r\n");
        assert_eq!(LineEnding::Lf.convert("a\r\nb\r\n"), "a\nb\n");
        assert_eq!(LineEnding::CrLf.convert("a\rb"), "a\r\nb"); // lone CR counts
        assert_eq!(LineEnding::Lf.label(), "LF");
        assert_eq!(LineEnding::CrLf.label(), "CRLF");
    }

    #[test]
    fn test_encoding_labels_and_cycle() {
        assert_eq!(Encoding::Utf8.label(), "UTF-8");
        assert_eq!(Encoding::Utf8Bom.label(), "UTF-8 BOM");
        assert_eq!(Encoding::EucKr.label(), "EUC-KR");
        assert_eq!(Encoding::Unknown.label(), "BINARY");
        let mut e = Encoding::Utf8;
        let mut seen = vec![];
        for _ in 0..5 {
            e = e.next_in_cycle();
            seen.push(e);
        }
        assert_eq!(
            seen,
            vec![Encoding::Utf8Bom, Encoding::Utf16Le, Encoding::Utf16Be, Encoding::EucKr, Encoding::Utf8]
        );
        assert_eq!(Encoding::Unknown.next_in_cycle(), Encoding::Utf8);
    }
}
