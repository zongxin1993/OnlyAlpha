//! 合成原件只验证格式与绑定。独立批准值始终由调用者另外提供。
use onlyalpha::runtime_generation::Error;
use onlyalpha_wasm_host::{is_valid_sha256_hex as is_digest, sha256_hex as hash};
type Result<T> = std::result::Result<T, Error>;

#[path = "../../../src/runtime_generation/build_evidence/manifest.rs"]
mod manifest;

// 此处模拟普通部署，单映像只允许在明确绑定开发库的构建中使用。
const SLOTS: &[&str] = &["A", "B"];
const TARGET: &str = "aarch64-apple-darwin";
const COMPILER: &str = "rustc 1.99.1 (aaaaaaaaa 2026-10-13)\n\
    binary: rustc\ncommit-hash: aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n\
    commit-date: 2026-10-13\nhost: aarch64-apple-darwin\nrelease: 1.99.1\nLLVM version: 23.1.1\n";

fn check_builder(bytes: &[u8], target: &str, closure: &str, approved: Option<&str>) -> Result<()> {
    let metadata = hash(COMPILER.as_bytes());
    let baseline = approved.map(|builder_sha256| manifest::ApprovedBuilder {
        builder_sha256,
        rustc_metadata_sha256: &metadata,
    });
    manifest::verify_builder(bytes, target, closure, COMPILER.as_bytes(), baseline).map(|_| ())
}

fn candidate() -> String {
    let digest = "a".repeat(64);
    let mut text = format!(
        "contract=ONLYALPHA_NATIVE_BUILDER_V1\nos_version=26.6.2\nos_build=25G83\narch=arm64\n\
         target={TARGET}\nclt_version=16.4\nsdk_version=15.5\nsdk_build=24F74\n\
         sdk_sha256={digest}\nrust_sysroot_sha256={digest}\n"
    );
    for (name, version) in [
        ("cargo", "1.99.1"),
        ("rustc", "1.99.1"),
        ("clang", "17"),
        ("ld", "16.4"),
        ("ar", "16.4"),
        ("strip", "16.4"),
        ("codesign", "25G83"),
        ("wasm_tools", "1.263.0"),
    ] {
        text.push_str(&format!(
            "{name}_version={version}\n{name}_sha256={digest}\n"
        ));
    }
    text
}

include!("../../issue/test_builder_handoff.rs");

// 只验证交接记录的原始字节，无需在目标系统启动进程。
const ARM64_RUSTC: &[u8] = b"rustc 1.99.1 (58cf8f9c3 2026-10-13)\n\
    binary: rustc\ncommit-hash: 58cf8f9c35b355199727627d07ae34a4e2846d67\n\
    commit-date: 2026-10-13\nhost: aarch64-unknown-linux-musl\nrelease: 1.99.1\nLLVM version: 23.1.1\n";

const AMD64_RUSTC: &[u8] = b"rustc 1.99.1 (58cf8f9c3 2026-10-13)\n\
    binary: rustc\ncommit-hash: 58cf8f9c35b355199727627d07ae34a4e2846d67\n\
    commit-date: 2026-10-13\nhost: x86_64-unknown-linux-musl\nrelease: 1.99.1\nLLVM version: 23.1.1\n";

fn linux_fields(builder: manifest::LinuxBuilder, compiler: &[u8]) -> String {
    format!(
        "image={}\ntarget={}\nrustc_metadata={}\n",
        builder.image,
        builder.target,
        hash(compiler)
    )
}

include!("../../issue/test_builder_linux_target.rs");

include!("../../issue/test_builder_linux_closure.rs");

include!("../../issue/test_builder_canonical_bytes.rs");

include!("../../issue/test_builder_approval.rs");

include!("../../issue/test_builder_mac_target.rs");
