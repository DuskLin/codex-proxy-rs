//! Dusk 发行身份。构建元数据保留宿主的稳定版插件兼容范围

use semver::Version;

pub(super) const REPOSITORY: &str = "DuskLin/codex-proxy-rs";

pub(super) fn revision(version: &Version) -> Option<u64> {
    let raw = version.build.as_str().strip_prefix("dusk.")?;
    if !version.pre.is_empty() || raw.starts_with('0') || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse().ok()
}

pub(super) fn tag(version: &Version) -> Option<String> {
    let number = revision(version)?;
    Some(format!(
        "dusk-v{}.{}.{}.{number}",
        version.major, version.minor, version.patch
    ))
}

pub(super) fn from_tag(value: &str) -> Option<Version> {
    let (base, number) = value.strip_prefix("dusk-v")?.rsplit_once('.')?;
    let version = Version::parse(&format!("{base}+dusk.{number}")).ok()?;
    (tag(&version)?.as_str() == value).then_some(version)
}
