// 发行前用 A、B 各自的安装原件核对能力，不能以同一映像重复执行。
#[test]
fn storage_generation_verifies_worker_capabilities() {
    let root = PathBuf::from(required("ONLYALPHA_SEMANTIC_STORE_ROOT")).join("runtime");
    let mut images = Vec::new();
    for (artifact, environment) in [
        ("A", "ONLYALPHA_STORAGE_TEST_RUNTIME_GENERATION"),
        ("B", "ONLYALPHA_STORAGE_TEST_RUNTIME_GENERATION_B"),
    ] {
        let actual = descriptor(&binary(artifact));
        assert_worker_capabilities(&actual);
        let image = &actual["loaded_image"];
        let sha = image["artifact_sha256"].as_str().unwrap();
        let generation = actual["runtime_generation_fingerprint"].as_str().unwrap();
        assert_eq!(generation, required(environment));
        let artifact_id = &actual["artifact_manifest_fingerprint"];
        let proof_id = actual["installed_proof_fingerprint"].as_str().unwrap();
        let manifest = retained(
            &root
                .join("artifacts")
                .join(&sha[..2])
                .join(sha)
                .join("manifest.json"),
            "manifest_fingerprint",
        );
        assert_eq!(manifest["schema_version"], 2);
        assert_eq!(manifest["role"], "BACKEND_RUNTIME");
        assert_eq!(manifest["artifact_sha256"], sha);
        assert_eq!(&manifest["manifest_fingerprint"], artifact_id);
        assert_eq!(
            manifest["execution_capabilities"],
            image["execution_capabilities"]
        );
        let original = retained(
            &root
                .join("runtime-generations")
                .join(format!("{generation}.json")),
            "runtime_generation_fingerprint",
        );
        assert_eq!(original["runtime_generation_fingerprint"], generation);
        assert_eq!(original["artifact_sha256s"], json!([sha]));
        assert_eq!(
            original["artifact_manifest_fingerprints"],
            json!([artifact_id])
        );
        assert_eq!(
            original["catalog_generation_fingerprint"],
            actual["catalog"]["catalog_generation_fingerprint"]
        );
        let proof = retained(
            &root
                .join("runtime-generation-installed-proof")
                .join(generation)
                .join(format!("{proof_id}.json")),
            "installed_proof_fingerprint",
        );
        assert_eq!(actual, proof);
        images.push(sha.to_owned());
    }
    assert_ne!(images[0], images[1]);
}
