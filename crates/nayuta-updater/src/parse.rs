//! Pure parsers and verification helpers for versions, GitHub Releases, Atom feeds, and SHA-256.

use std::fs::File;
use std::io::Read;
use std::path::Path;

use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::model::{
    ReleaseAsset, ReleaseInfo, Result, UpdateError, LINUX_CHECKSUM_ASSET, LINUX_TARBALL_ASSET,
    WINDOWS_CHECKSUM_ASSET, WINDOWS_INSTALLER_ASSET, WINDOWS_ZIP_ASSET,
};

/// Parses a tag or version string (stripping an optional leading `v`/`V`) into SemVer.
pub fn normalize_version(raw: &str) -> Option<Version> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    if trimmed.is_empty() {
        return None;
    }
    Version::parse(trimmed).ok()
}

/// Returns `true` when `candidate` is strictly newer than `current` according to SemVer.
pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    match (normalize_version(current), normalize_version(candidate)) {
        (Some(cur), Some(cand)) => cand > cur,
        _ => false,
    }
}

#[derive(Debug, Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    body: Option<String>,
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

/// Parses the JSON array returned by `/repos/{owner}/{repo}/releases` and picks the highest SemVer.
pub fn parse_github_releases_json(
    json: &str,
    include_prereleases: bool,
) -> Result<Option<ReleaseInfo>> {
    let releases: Vec<GithubRelease> =
        serde_json::from_str(json).map_err(|e| UpdateError::Parse(e.to_string()))?;

    let candidates = releases
        .into_iter()
        .filter(|rel| !rel.draft)
        .filter(|rel| include_prereleases || !rel.prerelease)
        .filter_map(|rel| {
            let ver = normalize_version(&rel.tag_name)?;
            let version = ver.to_string();
            let title = rel
                .name
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| rel.tag_name.clone());
            let info = ReleaseInfo {
                tag_name: rel.tag_name,
                version,
                title,
                body: rel.body.unwrap_or_default(),
                html_url: rel.html_url,
                prerelease: rel.prerelease,
                published_at: rel.published_at.unwrap_or_default(),
                assets: rel
                    .assets
                    .into_iter()
                    .map(|a| ReleaseAsset {
                        name: a.name,
                        download_url: a.browser_download_url,
                        size: a.size,
                    })
                    .collect(),
            };
            Some((ver, info))
        });

    Ok(pick_highest_release(candidates))
}

/// Parses GitHub's `releases.atom` feed as a rate-limit-free fallback.
///
/// Since the Atom feed does not distinguish pre-releases explicitly, tags containing `-` (such as
/// `v0.1.6-pre`) are treated as pre-releases.
pub fn parse_releases_atom_feed(
    xml: &str,
    repo: &str,
    github_base: &str,
    include_prereleases: bool,
) -> Result<Option<ReleaseInfo>> {
    let base = github_base.trim_end_matches('/');
    let mut candidates = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<entry>") {
        let after_start = &rest[start + "<entry>".len()..];
        let Some(end) = after_start.find("</entry>") else {
            break;
        };
        let entry = &after_start[..end];
        rest = &after_start[end + "</entry>".len()..];

        let Some(tag) = extract_tag_from_atom_entry(entry) else {
            continue;
        };
        let prerelease = tag.contains('-');
        if !include_prereleases && prerelease {
            continue;
        }
        let Some(ver) = normalize_version(&tag) else {
            continue;
        };
        let version = ver.to_string();
        let title = extract_xml_tag(entry, "title").unwrap_or_else(|| tag.clone());
        let published_at = extract_xml_tag(entry, "updated").unwrap_or_default();
        let html_url = format!("{base}/{repo}/releases/tag/{tag}");
        let dl_prefix = format!("{base}/{repo}/releases/download/{tag}");
        let deb_name = format!("nayuta_{version}_amd64.deb");

        let assets = [
            LINUX_TARBALL_ASSET,
            deb_name.as_str(),
            LINUX_CHECKSUM_ASSET,
            WINDOWS_INSTALLER_ASSET,
            WINDOWS_ZIP_ASSET,
            WINDOWS_CHECKSUM_ASSET,
        ]
        .into_iter()
        .map(|name| ReleaseAsset {
            name: name.to_string(),
            download_url: format!("{dl_prefix}/{name}"),
            size: 0,
        })
        .collect();

        candidates.push((
            ver,
            ReleaseInfo {
                tag_name: tag,
                version,
                title,
                body: String::new(),
                html_url,
                prerelease,
                published_at,
                assets,
            },
        ));
    }
    Ok(pick_highest_release(candidates))
}

fn pick_highest_release(
    items: impl IntoIterator<Item = (Version, ReleaseInfo)>,
) -> Option<ReleaseInfo> {
    items
        .into_iter()
        .max_by(|(a, _), (b, _)| a.cmp(b))
        .map(|(_, info)| info)
}

fn extract_tag_from_atom_entry(entry: &str) -> Option<String> {
    let marker = "releases/tag/";
    let idx = entry.find(marker)?;
    let tail = &entry[idx + marker.len()..];
    let end = tail
        .find(['"', '<', '\'', '&', '\n', '\r', ' '])
        .unwrap_or(tail.len());
    let tag = tail[..end].trim();
    if tag.is_empty() {
        None
    } else {
        Some(tag.to_string())
    }
}

fn extract_xml_tag(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)?;
    Some(xml[start..start + end].trim().to_string())
}

/// Extracts the expected lowercase SHA-256 hex digest for `target_filename` from a `SHA256SUMS`
/// manifest (`<hash>  <filename>` or `<hash> *<filename>`).
pub fn parse_sha256sums(text: &str, target_filename: &str) -> Option<String> {
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let hash = parts.next()?.trim();
        let rest = parts.next()?.trim().trim_start_matches('*');
        let basename = rest.rsplit(['/', '\\']).next().unwrap_or(rest);
        if basename != target_filename && rest != target_filename {
            continue;
        }
        if hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

/// Computes the SHA-256 digest of `path` and verifies it matches `expected_hex`.
pub fn verify_sha256_file(path: &Path, expected_hex: &str) -> Result<()> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0_u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let actual = hex::encode(hasher.finalize());
    let expected = expected_hex.trim().to_ascii_lowercase();
    if actual != expected {
        return Err(UpdateError::ChecksumMismatch {
            file: path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("asset")
                .to_string(),
            expected,
            actual,
        });
    }
    Ok(())
}

/// Validates that `url` uses HTTPS (unless matching an explicit test `allowed_insecure_base`).
pub(crate) fn validate_download_url(url: &str, allowed_insecure_base: Option<&str>) -> Result<()> {
    if url.starts_with("https://") {
        return Ok(());
    }
    if let Some(base) = allowed_insecure_base {
        if !base.is_empty() && url.starts_with(base) {
            return Ok(());
        }
    }
    Err(UpdateError::UnsafeUrl(url.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_handles_tags_and_prereleases() {
        assert!(is_newer_version("0.1.0", "v0.1.6-pre"));
        assert!(is_newer_version("v0.1.6-pre", "v0.1.7-pre"));
        assert!(is_newer_version("0.1.6-pre", "v0.1.6"));
        assert!(is_newer_version("0.0.0-dev", "v0.1.6-pre"));
        assert!(!is_newer_version("0.1.6-pre", "v0.1.6-pre"));
        assert!(!is_newer_version("0.1.7", "v0.1.6-pre"));
        assert!(!is_newer_version("invalid", "v0.1.6-pre"));
    }

    #[test]
    fn parses_github_releases_json_respecting_drafts_and_prereleases() {
        let json = r#"[
          {
            "tag_name": "v0.1.7-pre",
            "name": "v0.1.7-pre",
            "body": "notes 1.7",
            "html_url": "https://github.com/o/r/releases/tag/v0.1.7-pre",
            "draft": false,
            "prerelease": true,
            "published_at": "2026-12-06T00:00:00Z",
            "assets": [
              {"name": "nayuta-linux-x64.tar.gz", "browser_download_url": "https://github.com/o/r/releases/download/v0.1.7-pre/nayuta-linux-x64.tar.gz", "size": 123}
            ]
          },
          {
            "tag_name": "v0.2.0",
            "name": "v0.2.0",
            "body": "draft",
            "html_url": "https://github.com/o/r/releases/tag/v0.2.0",
            "draft": true,
            "prerelease": false,
            "published_at": "2026-12-06T01:00:00Z",
            "assets": []
          },
          {
            "tag_name": "v0.1.5",
            "name": "v0.1.5",
            "body": "stable",
            "html_url": "https://github.com/o/r/releases/tag/v0.1.5",
            "draft": false,
            "prerelease": false,
            "published_at": "2026-12-01T00:00:00Z",
            "assets": []
          }
        ]"#;

        let with_pre = parse_github_releases_json(json, true).unwrap().unwrap();
        assert_eq!(with_pre.tag_name, "v0.1.7-pre");
        assert_eq!(with_pre.version, "0.1.7-pre");
        assert_eq!(with_pre.assets.len(), 1);

        let stable_only = parse_github_releases_json(json, false).unwrap().unwrap();
        assert_eq!(stable_only.tag_name, "v0.1.5");
        assert!(!stable_only.prerelease);
    }

    #[test]
    fn parses_atom_feed_fallback() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
        <feed xmlns="http://www.w3.org/2005/Atom">
          <entry>
            <id>tag:github.com,2008:Repository/1/v0.1.6-pre</id>
            <updated>2026-12-05T10:00:00Z</updated>
            <link rel="alternate" type="text/html" href="https://github.com/mineral232323/nayuta-desktop/releases/tag/v0.1.6-pre"/>
            <title>v0.1.6-pre</title>
          </entry>
          <entry>
            <id>tag:github.com,2008:Repository/1/v0.1.5</id>
            <updated>2026-12-01T10:00:00Z</updated>
            <link rel="alternate" type="text/html" href="https://github.com/mineral232323/nayuta-desktop/releases/tag/v0.1.5"/>
            <title>v0.1.5</title>
          </entry>
        </feed>"#;

        let pre = parse_releases_atom_feed(
            xml,
            "mineral232323/nayuta-desktop",
            "https://github.com",
            true,
        )
        .unwrap()
        .unwrap();
        assert_eq!(pre.tag_name, "v0.1.6-pre");
        assert!(pre.prerelease);
        assert!(pre
            .assets
            .iter()
            .any(|a| a.name == "nayuta-linux-x64.tar.gz"
                && a.download_url == "https://github.com/mineral232323/nayuta-desktop/releases/download/v0.1.6-pre/nayuta-linux-x64.tar.gz"));

        let stable = parse_releases_atom_feed(
            xml,
            "mineral232323/nayuta-desktop",
            "https://github.com",
            false,
        )
        .unwrap()
        .unwrap();
        assert_eq!(stable.tag_name, "v0.1.5");
        assert!(!stable.prerelease);
    }

    #[test]
    fn parses_and_verifies_sha256sums() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("nayuta-linux-x64.tar.gz");
        std::fs::write(&file, b"hello nayuta").unwrap();

        let expected = hex::encode(Sha256::digest(b"hello nayuta"));
        let manifest = format!(
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef  other.deb\n\
             {expected}  dist/nayuta-linux-x64.tar.gz\n"
        );
        let parsed = parse_sha256sums(&manifest, "nayuta-linux-x64.tar.gz").unwrap();
        assert_eq!(parsed, expected);
        assert!(verify_sha256_file(&file, &parsed).is_ok());

        let wrong = "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff";
        assert!(matches!(
            verify_sha256_file(&file, wrong),
            Err(UpdateError::ChecksumMismatch { .. })
        ));
    }
}
