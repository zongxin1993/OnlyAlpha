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
