#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn research_operator_checks_both_pipes_before_credentials() {
    use std::process::Stdio;
    for (input, output) in [(false, true), (true, false), (true, true)] {
        let endpoint = |pipe| if pipe { Stdio::piped() } else { Stdio::null() };
        let response = Command::new(env!("CARGO_BIN_EXE_OnlyAlpha"))
            .env_clear()
            .args(["research", "operator"])
            .stdin(endpoint(input))
            .stdout(endpoint(output))
            .output()
            .unwrap();
        let (status, error) = if input && output {
            (1, "Research operator 配置或授权无效。")
        } else {
            (
                2,
                "Research operator 需要受支持的本机平台和继承的标准输入输出管道。",
            )
        };
        assert_eq!(response.status.code(), Some(status));
        assert!(response.stdout.is_empty());
        assert_eq!(
            String::from_utf8(response.stderr).unwrap().trim_end(),
            error
        );
    }
}
