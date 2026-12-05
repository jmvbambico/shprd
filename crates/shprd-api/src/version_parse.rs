//! Turns a release tag or `git describe` output into the version shprd reports.
//!
//! Pure on purpose: `build.rs` includes this file by path and the library
//! tests it, so the build and the tests share one parse.

/// The version of a build with neither a tag nor `SHPRD_VERSION`.
pub const DEV_VERSION: &str = "0.0.0-dev";

/// The version for `git describe --tags --long --always` output, or
/// [`DEV_VERSION`] when there is none.
///
/// - `v0.1.0-alpha.2-0-gabc1234` (on the tag) gives `0.1.0-alpha.2`.
/// - `v0.1.0-alpha.2-5-gabc1234` gives `0.1.0-alpha.2+5.gabc1234`.
/// - a bare short sha or an empty string (no tag) gives [`DEV_VERSION`].
pub fn from_describe(describe: &str) -> String {
    let describe = describe.trim();
    let mut parts = describe.rsplitn(3, '-');
    let (Some(sha), Some(count), Some(tag)) = (parts.next(), parts.next(), parts.next()) else {
        return from_tag(describe).unwrap_or_else(|| DEV_VERSION.to_string());
    };
    let (Some(tag), Some(sha_hex), Ok(count)) =
        (from_tag(tag), sha.strip_prefix('g'), count.parse::<u32>())
    else {
        return DEV_VERSION.to_string();
    };
    if sha_hex.is_empty() || !sha_hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return DEV_VERSION.to_string();
    }
    if count == 0 {
        tag
    } else {
        format!("{tag}+{count}.g{sha_hex}")
    }
}

/// `v0.1.0` or `0.1.0-alpha.2` as `0.1.0` / `0.1.0-alpha.2`; `None` when it is
/// not a version (it must start with a digit once the `v` is gone).
pub fn from_tag(tag: &str) -> Option<String> {
    let version = tag.trim().strip_prefix('v').unwrap_or(tag.trim());
    version
        .starts_with(|c: char| c.is_ascii_digit())
        .then(|| version.to_string())
}

/// The version to embed: `SHPRD_VERSION` when set and not blank (a leading `v`
/// is dropped), else the parse of `describe`.
pub fn resolve(env: Option<&str>, describe: Option<&str>) -> String {
    if let Some(value) = env.map(str::trim).filter(|v| !v.is_empty()) {
        return value.strip_prefix('v').unwrap_or(value).to_string();
    }
    describe.map_or_else(|| DEV_VERSION.to_string(), from_describe)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_build_on_a_tag_reports_the_tag() {
        assert_eq!(from_describe("v0.1.0-alpha.2-0-gabc1234"), "0.1.0-alpha.2");
        assert_eq!(from_describe("v0.1.0-0-gabc1234"), "0.1.0");
        assert_eq!(from_describe("v0.1.0"), "0.1.0");
    }

    #[test]
    fn a_build_after_a_tag_reports_commits_and_sha() {
        assert_eq!(
            from_describe("v0.1.0-alpha.2-5-gabc1234\n"),
            "0.1.0-alpha.2+5.gabc1234"
        );
    }

    #[test]
    fn no_tag_is_the_dev_version() {
        assert_eq!(from_describe(""), DEV_VERSION);
        assert_eq!(from_describe("abc1234"), DEV_VERSION);
        assert_eq!(from_describe("nonsense-x-y"), DEV_VERSION);
    }

    #[test]
    fn the_env_wins_and_drops_the_v() {
        assert_eq!(resolve(Some("v1.2.3"), Some("v0.1.0-0-gabc")), "1.2.3");
        assert_eq!(resolve(Some(" "), Some("v0.1.0-0-gabc")), "0.1.0");
        assert_eq!(resolve(None, None), DEV_VERSION);
    }
}
