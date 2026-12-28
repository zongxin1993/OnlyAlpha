//! 构建证据按原始字节核对。候选清单不能为自己提供批准摘要。
use std::collections::BTreeMap;

use super::{Error, Result, hash, is_digest};

pub(super) const LIMIT: usize = 16 * 1024;
pub(super) const NAME: &str = "builder.txt";
pub(super) const MAC_HANDOFF: &str = "ONLYALPHA_NATIVE_RUST_BUILD_HANDOFF_V3";
pub(super) const MAC_VERSION: u64 = 3;
pub(super) const ELF_HANDOFF: &str = "ONLYALPHA_NATIVE_RUST_BUILD_HANDOFF_V2";
const RUST_RELEASE: &str = "1.99.1";

/// 同一批 Rust 1.99.1 Alpine 的平台清单及对应 rustc -vV 原件摘要。
/// 镜像按平台 manifest 固定，不能用多平台索引或本地配置 ID 代替。
#[derive(Clone, Copy)]
pub(super) struct LinuxBuilder {
    pub target: &'static str,
    pub image: &'static str,
    pub compiler: &'static str,
    pub machine: u16,
}

pub(super) const ARM64: LinuxBuilder = LinuxBuilder {
    target: "aarch64-unknown-linux-musl",
    image: "docker.io/library/rust@sha256:0a555e8b51945db91fd7b8411b4272bb5b8bfa04261d31eaeb2ada564bc02632",
    compiler: "400bbffa76b9d6319991c5e4b0732abe292a45eaea24b5b9dbb9476bb9c54595",
    machine: 183,
};
pub(super) const AMD64: LinuxBuilder = LinuxBuilder {
    target: "x86_64-unknown-linux-musl",
    image: "public.ecr.aws/docker/library/rust@sha256:2c83bf1a38975801abfd05e92387242ab4d5f96fe05131e2a279f3009ad16393",
    compiler: "a512e0154ee1c879dfc28090610dc2f3f9de566e7907b5a6f7adb898cf1a5860",
    machine: 62,
};

pub(super) fn linux_builder(target: &str) -> Result<LinuxBuilder> {
    [ARM64, AMD64]
        .into_iter()
        .find(|builder| builder.target == target)
        .ok_or(Error::UnprovenBuild)
}

/// 历史 ARM GNU 记录沿用原镜像和机器类型，只能按原身份观察。
pub(super) fn archived_builder(target: &str) -> Result<LinuxBuilder> {
    match target {
        "aarch64-unknown-linux-gnu" => Ok(ARM64),
        _ => linux_builder(target),
    }
}

/// 两项都是从外部核准原件取得的值。清单中的 rustc_sha256 是程序文件摘要，
/// 不等于另行留存的 rustc -vV 输出摘要。
#[derive(Clone, Copy)]
pub(super) struct ApprovedBuilder<'a> {
    pub builder_sha256: &'a str,
    pub rustc_metadata_sha256: &'a str,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Format {
    Elf,
    Mac,
}

impl Format {
    pub(super) const HOST: Self = if cfg!(target_os = "macos") {
        Self::Mac
    } else {
        Self::Elf
    };

    pub(super) fn matches(
        self,
        version: Option<u64>,
        contract: Option<&str>,
        target: &str,
    ) -> bool {
        match self {
            Self::Mac => {
                version == Some(MAC_VERSION)
                    && contract == Some(MAC_HANDOFF)
                    && target == "aarch64-apple-darwin"
            }
            Self::Elf => {
                version == Some(2)
                    && contract == Some(ELF_HANDOFF)
                    && archived_builder(target).is_ok()
            }
        }
    }
}
const FIELDS: [&str; 26] = [
    "contract",
    "os_version",
    "os_build",
    "arch",
    "target",
    "clt_version",
    "sdk_version",
    "sdk_build",
    "sdk_sha256",
    "rust_sysroot_sha256",
    "cargo_version",
    "cargo_sha256",
    "rustc_version",
    "rustc_sha256",
    "clang_version",
    "clang_sha256",
    "ld_version",
    "ld_sha256",
    "ar_version",
    "ar_sha256",
    "strip_version",
    "strip_sha256",
    "codesign_version",
    "codesign_sha256",
    "wasm_tools_version",
    "wasm_tools_sha256",
];

pub(super) fn parse_fields<'a>(
    bytes: &'a [u8],
    separator: &str,
) -> Result<BTreeMap<&'a str, &'a str>> {
    let text = std::str::from_utf8(bytes).map_err(|_| Error::UnprovenBuild)?;
    let text = text.strip_suffix('\n').ok_or(Error::UnprovenBuild)?;
    let mut fields = BTreeMap::new();
    for line in text.split('\n') {
        let (key, value) = line.split_once(separator).ok_or(Error::UnprovenBuild)?;
        if key.is_empty() || value.is_empty() || fields.insert(key, value).is_some() {
            return Err(Error::UnprovenBuild);
        }
    }
    Ok(fields)
}

pub(super) fn verify_builder(
    bytes: &[u8],
    target: &str,
    closure_digest: &str,
    compiler: &[u8],
    approved: Option<ApprovedBuilder<'_>>,
) -> Result<String> {
    let approved = approved.ok_or(Error::UnprovenBuild)?;
    if bytes.len() > LIMIT || compiler.len() > LIMIT || target != "aarch64-apple-darwin" {
        return Err(Error::UnprovenBuild);
    }
    let fields = parse_fields(bytes, "=")?;
    if fields.len() != FIELDS.len() {
        return Err(Error::UnprovenBuild);
    }
    let mut remaining = bytes;
    for key in FIELDS {
        let value = fields.get(key).ok_or(Error::UnprovenBuild)?;
        if value.trim() != *value
            || value.chars().any(char::is_control)
            || value.contains('/')
            || value.contains('\u{feff}')
            || (key.ends_with("_sha256") && !is_digest(value))
        {
            return Err(Error::UnprovenBuild);
        }
        remaining = remaining
            .strip_prefix(format!("{key}={value}\n").as_bytes())
            .ok_or(Error::UnprovenBuild)?;
    }
    if !remaining.is_empty()
        || fields["contract"] != "ONLYALPHA_NATIVE_BUILDER_V1"
        || fields["arch"] != "arm64"
        || fields["target"] != target
        || fields["cargo_version"] != RUST_RELEASE
        || fields["rustc_version"] != RUST_RELEASE
        || fields["wasm_tools_version"] != "1.263.0"
        || hash(bytes) != closure_digest
        || approved.builder_sha256 != closure_digest
        || approved.rustc_metadata_sha256 != hash(compiler)
    {
        return Err(Error::UnprovenBuild);
    }
    compiler_identity(compiler, target, Format::Mac)
}

/// 仅编译时绑定隔离测试库的开发映像使用单槽。普通及诊断构建仍须同时交付两槽。
pub(super) fn approval_inventory(names: &[String]) -> Result<()> {
    let slots = super::SLOTS;
    if names.len() != slots.len() * 2
        || slots.iter().any(|slot| {
            ["json", "closure"]
                .iter()
                .any(|ext| !names.contains(&format!("handoff-{slot}.{ext}")))
        })
    {
        return Err(Error::UnprovenBuild);
    }
    Ok(())
}

/// 名称、实际交接和闭包的后处理须同时相符。
pub(super) fn approved_pair(
    slot: &str,
    loaded: &[u8],
    closure: Option<&[u8]>,
    approved_handoff: &[u8],
    approved_closure: &[u8],
) -> Result<()> {
    let post_link = match slot {
        "A" => "none",
        "B" => "strip--strip-all",
        _ => return Err(Error::UnprovenBuild),
    };
    if loaded != approved_handoff
        || closure.is_some_and(|bytes| bytes != approved_closure)
        || approved_closure.contains(&b'\r')
        || parse_fields(approved_closure, "=")?.get("post_link") != Some(&post_link)
    {
        return Err(Error::UnprovenBuild);
    }
    Ok(())
}

/// 同一批的两个工件只允许链接后的去符号处理不同。
pub(super) fn same_build(first: &[u8], second: &[u8]) -> Result<()> {
    let mut a = parse_fields(first, "=")?;
    let mut b = parse_fields(second, "=")?;
    if a.remove("post_link") != Some("none")
        || b.remove("post_link") != Some("strip--strip-all")
        || a != b
    {
        return Err(Error::UnprovenBuild);
    }
    Ok(())
}

/// 新工作另核当批闭包。只接受部署侧只读原件的摘要，不能由候选提供预期值。
/// 保留原 ELF 观察路径，历史版本可读不等于准许派发。
pub(super) fn current_elf(
    target: &str,
    image: &str,
    compiler: &[u8],
    closure: &[u8],
    approval: Option<&str>,
) -> Result<()> {
    let builder = linux_builder(target)?;
    let fields = parse_fields(closure, "=")?;
    if fields.get("image") != Some(&image)
        || fields.get("target") != Some(&target)
        || fields.get("rustc_metadata").copied() != Some(builder.compiler)
        || image != builder.image
        || compiler.len() > LIMIT
        || hash(compiler) != builder.compiler
        || closure.contains(&b'\r')
        || hash(closure) != approval.ok_or(Error::UnprovenBuild)?
    {
        return Err(Error::UnprovenBuild);
    }
    compiler_identity(compiler, target, Format::Elf)?;
    Ok(())
}

pub(super) fn compiler_identity(bytes: &[u8], target: &str, format: Format) -> Result<String> {
    let (first, rest) = std::str::from_utf8(bytes)
        .ok()
        .and_then(|text| text.split_once('\n'))
        .ok_or(Error::UnprovenBuild)?;
    let info = parse_fields(rest.as_bytes(), ": ")?;
    let commit = info.get("commit-hash").ok_or(Error::UnprovenBuild)?;
    let release = info.get("release").ok_or(Error::UnprovenBuild)?;
    if info.get("binary") != Some(&"rustc")
        || info.get("host") != Some(&target)
        || commit.len() != 40
        || !commit
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        || !first.starts_with(&format!("rustc {release} ({} ", &commit[..9]))
    {
        return Err(Error::UnprovenBuild);
    }
    if format == Format::Mac {
        let date = info.get("commit-date").ok_or(Error::UnprovenBuild)?;
        if info.len() != 6
            || *release != RUST_RELEASE
            || !info.contains_key("LLVM version")
            || first != format!("rustc {release} ({} {date})", &commit[..9])
        {
            return Err(Error::UnprovenBuild);
        }
    }
    let env = target.rsplit('-').next().ok_or(Error::UnprovenBuild)?;
    Ok(format!("rustc-{release}-{}-{env}", &commit[..9]))
}
