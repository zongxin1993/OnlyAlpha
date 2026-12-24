#[cfg(target_os = "linux")]
#[test]
fn linux_builder_requires_independent_closure_and_compiler_originals() {
    use manifest::{ARM64, current_elf};
    let original = linux_fields(ARM64, ARM64_RUSTC);
    let approved = hash(original.as_bytes());
    let check = |bytes: &[u8], compiler: &[u8], approval: Option<&str>| {
        current_elf(ARM64.target, ARM64.image, compiler, bytes, approval)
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
    assert_eq!(check(raw, ARM64_RUSTC, None), invalid);
    assert_eq!(check(raw, ARM64_RUSTC, Some(&approved)), Ok(()));
    let changed = format!("{original}diagnostic_scope=other\n");
    assert_eq!(
        check(changed.as_bytes(), ARM64_RUSTC, Some(&approved)),
        invalid
    );
    let mut compiler = ARM64_RUSTC.to_vec();
    compiler.pop();
    for other in [COMPILER.as_bytes(), compiler.as_slice(), b""] {
        let altered = original.replace(&hash(ARM64_RUSTC), &hash(other));
        assert_eq!(
            check(altered.as_bytes(), other, Some(&hash(altered.as_bytes()))),
            invalid
        );
    }
}
