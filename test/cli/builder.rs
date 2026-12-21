//! 合成原件只验证格式与绑定。独立批准值始终由调用者另外提供。
use onlyalpha::runtime_generation::Error;
use onlyalpha_wasm_host::{is_valid_sha256_hex as is_digest, sha256_hex as hash};
type Result<T> = std::result::Result<T, Error>;

#[path = "../../src/runtime_generation/build_evidence/manifest.rs"]
mod manifest;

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

#[test]
fn mac_handoff_and_archived_elf_cannot_substitute_for_each_other() {
    use manifest::{ELF_HANDOFF, Format, MAC_HANDOFF};
    let linux = "aarch64-unknown-linux-musl";
    #[cfg(target_os = "macos")]
    assert_eq!(Format::HOST, Format::Mac);
    #[cfg(target_os = "linux")]
    assert_eq!(Format::HOST, Format::Elf);
    for (version, contract, target) in [
        (3, MAC_HANDOFF, TARGET),
        (2, ELF_HANDOFF, linux),
        (3, MAC_HANDOFF, linux),
        (2, ELF_HANDOFF, TARGET),
        (2, MAC_HANDOFF, TARGET),
        (3, ELF_HANDOFF, linux),
        (1, "ONLYALPHA_NATIVE_RUST_BUILD_HANDOFF_V1", TARGET),
    ] {
        let mac = Format::Mac.matches(Some(version), Some(contract), target);
        let archive = Format::Elf.matches(Some(version), Some(contract), target);
        assert_eq!(mac, (version, contract, target) == (3, MAC_HANDOFF, TARGET));
        assert_eq!(
            archive,
            (version, contract, target) == (2, ELF_HANDOFF, linux)
        );
    }
}

#[cfg(target_os = "linux")]
const LINUX_RUSTC: &[u8] = b"rustc 1.99.1 (58cf8f9c3 2026-10-13)\n\
    binary: rustc\ncommit-hash: 58cf8f9c35b355199727627d07ae34a4e2846d67\n\
    commit-date: 2026-10-13\nhost: aarch64-unknown-linux-musl\nrelease: 1.99.1\nLLVM version: 23.1.1\n";

#[cfg(target_os = "linux")]
fn linux_fields() -> String {
    format!(
        "image={}\ntarget={}\nrustc_metadata={}\n",
        manifest::LINUX_IMAGE,
        manifest::LINUX_TARGET,
        hash(LINUX_RUSTC)
    )
}

#[cfg(target_os = "linux")]
#[test]
fn linux_builder_refuses_wrong_image_target_and_noncanonical_fields() {
    use manifest::{LINUX_IMAGE, LINUX_TARGET, current_elf};
    let original = linux_fields();
    let valid = |raw: &str, target: &str, image: &str| {
        let digest = hash(raw.as_bytes());
        current_elf(target, image, LINUX_RUSTC, raw.as_bytes(), Some(&digest))
    };
    assert_eq!(valid(&original, LINUX_TARGET, LINUX_IMAGE), Ok(()));
    for alternate in [
        TARGET,
        "aarch64-unknown-linux-gnu",
        "x86_64-unknown-linux-musl",
    ] {
        let changed = original.replace(LINUX_TARGET, alternate);
        assert_eq!(
            valid(&changed, alternate, LINUX_IMAGE),
            Err(Error::UnprovenBuild)
        );
        assert_eq!(
            valid(&changed, LINUX_TARGET, LINUX_IMAGE),
            Err(Error::UnprovenBuild)
        );
    }
    for altered in [
        original.replace(LINUX_IMAGE, "rust:latest"),
        original.replace("\n", "\r\n"),
        original.trim_end().to_owned(),
        original.lines().skip(1).map(|s| format!("{s}\n")).collect(),
        format!("{original}image={LINUX_IMAGE}\n"),
    ] {
        assert_eq!(
            valid(&altered, LINUX_TARGET, LINUX_IMAGE),
            Err(Error::UnprovenBuild)
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn linux_builder_requires_independent_closure_and_compiler_originals() {
    use manifest::{LINUX_IMAGE, LINUX_TARGET, current_elf};
    let original = linux_fields();
    let approved = hash(original.as_bytes());
    let check = |bytes: &[u8], compiler: &[u8], approval: Option<&str>| {
        current_elf(LINUX_TARGET, LINUX_IMAGE, compiler, bytes, approval)
    };
    let raw = original.as_bytes();
    let invalid = Err(Error::UnprovenBuild);
    let files = [
        "handoff-A.json",
        "handoff-B.closure",
        "handoff-B.json",
        "handoff-A.closure",
    ]
    .map(String::from);
    assert_eq!(manifest::approval_inventory(&files), Ok(()));
    for missing in 0..files.len() {
        let mut partial = files.to_vec();
        partial.remove(missing);
        assert_eq!(manifest::approval_inventory(&partial), invalid);
        partial.push("other.json".to_owned());
        assert_eq!(manifest::approval_inventory(&partial), invalid);
    }
    let mut extra = files.to_vec();
    extra.push("handoff-C.json".to_owned());
    assert_eq!(manifest::approval_inventory(&extra), invalid);
    for (label, post_link) in [("A", "none"), ("B", "strip--strip-all")] {
        let candidate = format!("{original}post_link={post_link}\n");
        let approved = candidate.as_bytes();
        let check_pair = |slot: &str, handoff: &[u8], bytes: &[u8]| {
            manifest::approved_pair(slot, b"loaded\n", Some(approved), handoff, bytes)
        };
        assert_eq!(check_pair(label, b"loaded\n", approved), Ok(()));
        assert_eq!(
            manifest::approved_pair(label, b"loaded\n", None, b"other\n", approved),
            invalid
        );
        for wrong in ["A", "B", "C"].into_iter().filter(|slot| *slot != label) {
            assert_eq!(check_pair(wrong, b"loaded\n", approved), invalid);
        }
        assert_eq!(check_pair(label, b"loaded", approved), invalid);
        assert_eq!(check_pair(label, b"other\n", approved), invalid);
        assert_eq!(check_pair(label, b"loaded\n", raw), invalid);
        let diagnostic = format!("{candidate}diagnostic_scope=other\n");
        assert_eq!(
            check_pair(label, b"loaded\n", diagnostic.as_bytes()),
            invalid
        );
    }
    let a = format!("{original}post_link=none\n");
    let b = format!("{original}post_link=strip--strip-all\n");
    assert_eq!(manifest::same_build(a.as_bytes(), b.as_bytes()), Ok(()));
    for other in [
        a,
        format!("{b}diagnostic_scope=other\n"),
        format!("{b}extra=1\n"),
    ] {
        assert_eq!(
            manifest::same_build(
                format!("{original}post_link=none\n").as_bytes(),
                other.as_bytes()
            ),
            invalid
        );
    }
    assert_eq!(check(raw, LINUX_RUSTC, None), invalid);
    assert_eq!(check(raw, LINUX_RUSTC, Some(&approved)), Ok(()));
    let changed = format!("{original}diagnostic_scope=other\n");
    assert_eq!(
        check(changed.as_bytes(), LINUX_RUSTC, Some(&approved)),
        invalid
    );
    let mut compiler = LINUX_RUSTC.to_vec();
    compiler.pop();
    for other in [COMPILER.as_bytes(), compiler.as_slice(), b""] {
        let altered = original.replace(&hash(LINUX_RUSTC), &hash(other));
        assert_eq!(
            check(altered.as_bytes(), other, Some(&hash(altered.as_bytes()))),
            invalid
        );
    }
}

#[test]
fn canonical_builder_rejects_incomplete_or_noncanonical_bytes() {
    assert_eq!(manifest::NAME, "builder.txt");
    assert_eq!(manifest::MAC_VERSION, 3);
    assert_eq!(
        manifest::MAC_HANDOFF,
        "ONLYALPHA_NATIVE_RUST_BUILD_HANDOFF_V3"
    );
    let original = candidate();
    let check = |bytes: &[u8]| {
        let digest = hash(bytes);
        check_builder(bytes, TARGET, &digest, Some(&digest))
    };
    assert_eq!(check(original.as_bytes()), Ok(()));
    let invalid = Err(Error::UnprovenBuild);
    let lines: Vec<_> = original.split_inclusive('\n').collect();
    assert_eq!(lines.len(), 26);
    for index in 0..lines.len() {
        let mut omitted = lines.clone();
        omitted.remove(index);
        assert_eq!(check(omitted.concat().as_bytes()), invalid);
        let mut duplicate = lines.clone();
        duplicate.insert(index, lines[index]);
        assert_eq!(check(duplicate.concat().as_bytes()), invalid);
        let mut swapped = lines.clone();
        swapped.swap(index, (index + 1) % lines.len());
        assert_eq!(check(swapped.concat().as_bytes()), invalid);
    }
    for bad in [
        original.trim_end().to_owned(),
        format!("{original}\n"),
        format!("\u{feff}{original}"),
        format!("{original}extra=1\n"),
        original.replace('\n', "\r\n"),
        original.replace("BUILDER_V1", "BUILDER_V2"),
        original.replace("arm64", "x86_64"),
        original.replace(TARGET, "aarch64-unknown-linux-musl"),
        original.replace("1.99.1", "1.99.0"),
        original.replace("cargo_version=1.99.1", "cargo_version=1.99.0"),
        original.replace("rustc_version=1.99.1", "rustc_version=1.99.0"),
        original.replace("1.263.0", "1.262.0"),
        original.replace("25G83", "25\0G83"),
        original.replace("25G83", "25\u{85}G83"),
        original.replace("25G83", " 25G83"),
        original.replace("25G83", "25G83 "),
        original.replace("25G83", ""),
        original.replace("25G83", "/Users/example"),
        original.replace(&"a".repeat(64), &"A".repeat(64)),
        original.replace(&"a".repeat(64), &"a".repeat(63)),
    ] {
        assert_eq!(check(bad.as_bytes()), invalid);
    }
    let mut bytes = original.as_bytes().to_vec();
    bytes[0] = 255;
    assert_eq!(check(&bytes), invalid);
    for length in [16383, 16384, 16385] {
        let data = original.replacen("25G83", &"x".repeat(length - original.len() + 5), 1);
        assert_eq!(data.len(), length);
        assert_eq!(
            check(data.as_bytes()),
            if length <= 16384 { Ok(()) } else { invalid }
        );
    }
}

#[test]
fn builder_requires_separate_approval_and_matching_closure() {
    let original = candidate();
    let bytes = original.as_bytes();
    let approved = hash(bytes);
    let changed = original.replacen("25G83", "25G84", 1);
    let recomputed = hash(changed.as_bytes());
    let invalid = Err(Error::UnprovenBuild);
    assert_eq!(check_builder(bytes, TARGET, &approved, None), invalid);
    assert_eq!(
        check_builder(bytes, TARGET, &recomputed, Some(&approved)),
        invalid
    );
    assert_eq!(
        check_builder(changed.as_bytes(), TARGET, &approved, Some(&approved)),
        invalid
    );
    assert_eq!(
        check_builder(changed.as_bytes(), TARGET, &recomputed, Some(&approved)),
        invalid
    );
    assert_eq!(
        check_builder(bytes, "other", &approved, Some(&approved)),
        invalid
    );
    assert_eq!(
        check_builder(bytes, TARGET, &approved, Some(&approved)),
        Ok(())
    );
}

#[test]
fn mac_compiler_output_requires_its_own_original_and_matching_target() {
    let original = candidate();
    let bytes = original.as_bytes();
    let digest = hash(bytes);
    let metadata = hash(COMPILER.as_bytes());
    let check = |compiler: &str, expected: &str| {
        let baseline = manifest::ApprovedBuilder {
            builder_sha256: &digest,
            rustc_metadata_sha256: expected,
        };
        manifest::verify_builder(bytes, TARGET, &digest, compiler.as_bytes(), Some(baseline))
    };
    assert_eq!(
        check(COMPILER, &metadata).unwrap(),
        "rustc-1.99.1-aaaaaaaaa-darwin"
    );
    let invalid = Err(Error::UnprovenBuild);
    assert_eq!(check(COMPILER, &"a".repeat(64)), invalid);
    assert_eq!(
        check(&COMPILER.replace("23.1.1", "23.1.2"), &metadata),
        invalid
    );
    for altered in [
        COMPILER.replace(TARGET, "aarch64-unknown-linux-musl"),
        COMPILER.replace("1.99.1", "1.99.0"),
        COMPILER.replace("binary: rustc", "binary: cargo"),
        COMPILER.replacen("aaaaaaaaa", "bbbbbbbbb", 1),
        COMPILER.replacen("2026-10-13", "2026-10-14", 1),
        COMPILER.replace("LLVM version: 23.1.1\n", ""),
        format!("{COMPILER}extra: x\n"),
        format!("{COMPILER}host: {TARGET}\n"),
        COMPILER.trim_end().to_owned(),
    ] {
        assert_eq!(check(&altered, &hash(altered.as_bytes())), invalid);
    }
}
