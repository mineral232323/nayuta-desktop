//! `dict/english.tsv` — katakana loanword (hiragana reading) → English surface map.

use std::collections::HashMap;
use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::error::{EngineError, Result};

/// Reading → English surface lexicon.
pub struct EnglishLexicon {
    map: HashMap<String, String>,
    source: PathBuf,
}

impl fmt::Debug for EnglishLexicon {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EnglishLexicon")
            .field("source", &self.source)
            .field("entries", &self.map.len())
            .finish()
    }
}

impl EnglishLexicon {
    /// Loads `english.tsv`, falling back to `english.tsv.gz` when only the compressed asset exists.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let given = path.as_ref().to_path_buf();
        let (path, bytes) = if given.exists() {
            let bytes = std::fs::read(&given).map_err(|e| EngineError::io(&given, e))?;
            (given, bytes)
        } else {
            let gz = given.with_extension("tsv.gz");
            if gz.exists() {
                let raw = std::fs::read(&gz).map_err(|e| EngineError::io(&gz, e))?;
                (gz, gunzip(&raw)?)
            } else {
                return Err(EngineError::AssetMissing(given));
            }
        };
        Self::from_bytes(&bytes, path)
    }

    /// Parses TSV bytes (optionally gzip-compressed).
    pub fn from_bytes(bytes: &[u8], source: PathBuf) -> Result<Self> {
        let bytes = if bytes.starts_with(&[0x1f, 0x8b]) {
            gunzip(bytes)?
        } else {
            bytes.to_vec()
        };
        let text = String::from_utf8_lossy(&bytes);
        let mut map: HashMap<String, String> = HashMap::with_capacity(1 << 15);
        // The first line is always a header and is skipped unconditionally.
        for line in text.split('\n').skip(1) {
            let line = line.strip_suffix('\r').unwrap_or(line);
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some(tab) = line.find('\t') else {
                continue;
            };
            if tab == 0 {
                continue;
            }
            map.insert(line[..tab].to_string(), line[tab + 1..].to_string());
        }
        Ok(EnglishLexicon { map, source })
    }

    /// Number of entries.
    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// Whether the lexicon is empty.
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Where this lexicon was loaded from.
    pub fn source(&self) -> &Path {
        &self.source
    }

    /// English candidate for `reading`, if registered.
    pub fn lookup(&self, reading: &str) -> Option<&str> {
        self.map.get(reading).map(String::as_str)
    }

    /// Iterates over all English surfaces in the lexicon.
    pub fn values(&self) -> impl Iterator<Item = &str> {
        self.map.values().map(String::as_str)
    }
}

fn gunzip(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut decoder = flate2::read::GzDecoder::new(bytes);
    decoder
        .read_to_end(&mut out)
        .map_err(|e| EngineError::other(format!("gzip decode failed: {e}")))?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_header_and_comments() {
        let tsv = "reading\tsurface\nあんどろいど\tAndroid\n# comment\n\nうぃんどうず\tWindows\n";
        let lex = EnglishLexicon::from_bytes(tsv.as_bytes(), PathBuf::from("<test>")).unwrap();
        assert_eq!(lex.len(), 2);
        assert_eq!(lex.lookup("あんどろいど"), Some("Android"));
        assert_eq!(lex.lookup("うぃんどうず"), Some("Windows"));
        assert_eq!(lex.lookup("# comment"), None);
        assert_eq!(lex.lookup("missing"), None);
    }

    #[test]
    fn header_is_always_skipped() {
        // Even without a header the first line is dropped, matching the Android loader.
        let tsv = "あんどろいど\tAndroid\nかめら\tCamera\n";
        let lex = EnglishLexicon::from_bytes(tsv.as_bytes(), PathBuf::from("<test>")).unwrap();
        assert_eq!(lex.len(), 1);
        assert_eq!(lex.lookup("かめら"), Some("Camera"));
    }

    #[test]
    fn handles_gzip_assets() {
        use flate2::write::GzEncoder;
        use flate2::Compression;
        use std::io::Write;

        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all("reading\tsurface\nあんどろいど\tAndroid\n".as_bytes()).unwrap();
        let gz = encoder.finish().unwrap();
        let lex = EnglishLexicon::from_bytes(&gz, PathBuf::from("<test.gz>")).unwrap();
        assert_eq!(lex.lookup("あんどろいど"), Some("Android"));
    }
}
